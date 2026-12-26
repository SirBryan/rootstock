//! Branches, calls, returns, exceptions, hints and barriers, and the system registers programs use most.
//!
//! **Calls** push the ARM return address and then call, so the pair on the return stack is that address
//! and the host's. **A return** compares the ARM address it goes to with the one in the pair: if they
//! are the same, the host's `ret` goes to the right place, and the CPU has predicted it.

use core::mem::offset_of;

use a64::{Auth, BarrierOp, BranchOp, ExcOp, HintOp, Inst, Reg, SysOp, SysReg};
use state::{Cpu, Private, Shown, Vcpu};
use unit::{Ctx, Stub};

use crate::asm::{Alu, Cc, Mem, RAX, RCX, RDX, RSP, Rm, Width};
use crate::emit::{Away, Done, Emitter, Test, Uncovered};
use crate::system::DC_ZVA;

impl Emitter<'_> {
    /// The instructions of this module.
    pub(crate) fn branch(&mut self, inst: &Inst) -> Done {
        match *inst {
            Inst::B { off } => {
                let to = self.target(off);
                self.go_if(Test::Always, to);
            }
            Inst::Bl { off } => {
                let to = self.target(off);
                self.call(Away::Word(to));
            }
            Inst::BCond { cond, off, .. } => {
                let test = self.test(cond);
                let to = self.target(off);
                self.go_if(test, to);
            }
            Inst::Cbz { sf, nz, rt, off } => {
                let w = if sf { Width::B64 } else { Width::B32 };
                match self.operand(rt, RAX) {
                    Rm::Reg(t) => self.asm.test(w, t, t),
                    slot @ Rm::Mem(_) => self.asm.alu_imm(w, Alu::Cmp, slot, 0),
                }
                let to = self.target(off);
                self.go_if(Test::One(if nz { Cc::Ne } else { Cc::E }), to);
            }
            Inst::Tbz { nz, rt, bit, off } => {
                let t = self.operand(rt, RAX);
                // Bits 32 to 63 have no constant of 32 bits; a byte register does for the lowest 7.
                let set = if bit < 7 {
                    self.asm.test_imm(Width::B8, t, 1 << bit);
                    Cc::Ne
                } else if bit < 32 {
                    self.asm.test_imm(Width::B32, t, 1 << bit);
                    Cc::Ne
                } else {
                    self.asm.bit(Width::B64, t, bit);
                    Cc::B
                };
                let to = self.target(off);
                self.go_if(Test::One(if nz { set } else { set.not() }), to);
            }
            // Checking a signed pointer gives the pointer: section 5 of docs/interfaces.md.
            Inst::BranchReg {
                op,
                rn,
                auth: Auth::No | Auth::With { .. },
            } => match op {
                BranchOp::Br => self.branch_to(rn),
                BranchOp::Blr => {
                    self.copy(Width::B64, RAX, rn);
                    self.call(Away::Address(RAX));
                }
                BranchOp::Ret => {
                    let to = self.read(rn, RAX);
                    self.asm.alu(Width::B64, Alu::Cmp, to, Mem::at(RSP, 8));
                    let other = self.asm.jump_if(Cc::Ne);
                    self.asm.ret();
                    self.leave(other, Away::Address(to), false);
                }
            },
            Inst::Exc {
                op: ExcOp::Svc,
                imm,
            } => {
                self.guest_address(RAX, i64::from(self.word()) * 4 + 4);
                self.asm.mov_imm(RDX, imm.into());
                self.stub(Stub::Svc);
            }
            Inst::Exc { op, .. } => self.stub(match op {
                ExcOp::Hvc => Stub::Hvc,
                ExcOp::Brk => Stub::Brk,
                _ => return Err(Uncovered),
            }),
            Inst::Eret { .. } => self.stub(Stub::Eret),
            Inst::Hint { op, .. } => match op {
                HintOp::Yield => self.stub(Stub::Yield),
                HintOp::Wfe => self.stub(Stub::Wfe),
                HintOp::Wfi => self.stub(Stub::Wfi),
                HintOp::Sev | HintOp::Sevl => self.stub(Stub::Sev),
                // The others may be taken for NOP, those without a name included.
                _ => {}
            },
            // Signing a pointer gives the pointer too.
            Inst::Pac { .. } => {}
            Inst::Barrier { op, option } => match op {
                // x86 keeps the order of loads, and of stores: only a store before a load needs help.
                BarrierOp::Dmb if matches!(option & 3, 1 | 2) => {}
                BarrierOp::Dmb => self.asm.barrier(),
                BarrierOp::Dsb | BarrierOp::DsbNxs if self.ctx.has(Ctx::EL1) => {
                    self.finish_or_go_on()
                }
                BarrierOp::Dsb | BarrierOp::DsbNxs => self.stub(Stub::DsbIsh),
                // Nothing is left to do: a write of a register that changes how code runs leaves the unit,
                // and so does a DSB that has waited for dropped code, on every vCPU that may be in it. A
                // read of the counter keeps its place by itself.
                BarrierOp::Isb | BarrierOp::Sb => {}
                BarrierOp::Clrex => {
                    let address = Mem::state(offset_of!(Cpu, excl_addr));
                    self.asm.store_imm(Width::B64, address, -1);
                }
            },
            Inst::Mrs { rt, reg } => return self.read_system(rt, reg),
            Inst::Msr { reg, rt } => return self.write_system(reg, rt),
            Inst::Sys { op, rt } => {
                let stub = maintenance(op).ok_or(Uncovered)?;
                self.copy(Width::B64, RAX, rt);
                self.stub(stub);
            }
            _ => return Err(Uncovered),
        }
        Ok(())
    }

    /// `DSB` at EL1, where nearly all have only the order of memory to see to: a TLBI or an IC that waits for
    /// one, from whichever level, is the host's.
    fn finish_or_go_on(&mut self) {
        self.asm.barrier();
        let unfinished = offset_of!(Vcpu, private) + offset_of!(Private, unfinished);
        self.asm.mov(Width::B64, RCX, Mem::state(unfinished));
        let none = self.asm.skip_if_rcx_zero();
        let jump = self.asm.jump();
        self.leave(jump, Away::For(Stub::DsbIsh), false);
        self.asm.land(none);
    }

    /// The word that a branch by `off` bytes goes to.
    fn target(&self, off: i32) -> i64 {
        i64::from(self.word()) + i64::from(off / 4)
    }

    /// `to` is `rax` if it is in a register.
    fn call(&mut self, to: Away) {
        self.guest_address(RDX, (i64::from(self.word()) + 1) * 4);
        // First, as it may find the stack full, and then all of this starts again.
        self.asm.push(RDX);
        self.write(Reg::LR, RDX);
        let call = self.asm.call();
        self.leave(call, to, true);
        self.come_back();
    }

    fn read_system(&mut self, rt: Reg, register: SysReg) -> Done {
        let field = match register {
            SysReg::NZCV => {
                if !self.have_saved() {
                    return Ok(());
                }
                self.asm
                    .mov(Width::B32, RCX, Mem::state(offset_of!(Cpu, flags)));
                self.saved_to_arm();
                self.write(rt, RAX);
                return Ok(());
            }
            SysReg::FPCR => {
                let to = self.dest(rt, RAX);
                self.asm
                    .mov(Width::B32, to, Mem::state(offset_of!(Cpu, fpcr)));
                self.write(rt, to);
                return Ok(());
            }
            SysReg::TPIDR_EL0 => offset_of!(Cpu, tpidr_el0),
            SysReg::TPIDRRO_EL0 => offset_of!(Vcpu, shown) + offset_of!(Shown, tpidrro_el0),
            _ => {
                self.stub(Stub::SysRead);
                self.write(rt, RAX);
                return Ok(());
            }
        };
        let to = self.dest(rt, RAX);
        self.asm.mov(Width::B64, to, Mem::state(field));
        self.write(rt, to);
        Ok(())
    }

    fn write_system(&mut self, register: SysReg, rt: Reg) -> Done {
        match register {
            SysReg::NZCV => {
                self.copy(Width::B32, RCX, rt);
                self.arm_to_saved();
                self.asm
                    .store(Width::B32, Mem::state(offset_of!(Cpu, flags)), RAX);
                self.flags_are_saved();
            }
            SysReg::TPIDR_EL0 => {
                let from = self.read(rt, RAX);
                self.asm
                    .store(Width::B64, Mem::state(offset_of!(Cpu, tpidr_el0)), from);
            }
            _ => {
                self.copy(Width::B64, RAX, rt);
                self.stub(Stub::SysWrite);
            }
        }
        Ok(())
    }

    /// `eax` = NZCV as ARM has it, from the saved form in `ecx`: N and Z are in bits 15 and 14, the
    /// inverse of C in bit 8, V in bit 0.
    fn saved_to_arm(&mut self) {
        use crate::asm::Shift::Shl;
        self.asm.mov(Width::B32, RAX, RCX);
        self.asm.alu_imm(Width::B32, Alu::And, RAX, 0xc000);
        self.asm.shift(Width::B32, Shl, RAX, 16);
        self.asm.mov(Width::B32, RDX, RCX);
        self.asm.not(Width::B32, RDX);
        self.asm.alu_imm(Width::B32, Alu::And, RDX, 1 << 8);
        self.asm.shift(Width::B32, Shl, RDX, 21);
        self.asm.alu(Width::B32, Alu::Or, RAX, RDX);
        self.asm.alu_imm(Width::B32, Alu::And, RCX, 1);
        self.asm.shift(Width::B32, Shl, RCX, 28);
        self.asm.alu(Width::B32, Alu::Or, RAX, RCX);
    }

    /// The other way.
    fn arm_to_saved(&mut self) {
        use crate::asm::Shift::Shr;
        self.asm.mov(Width::B32, RAX, RCX);
        self.asm.shift(Width::B32, Shr, RAX, 16);
        self.asm.alu_imm(Width::B32, Alu::And, RAX, 0xc000);
        self.asm.mov(Width::B32, RDX, RCX);
        self.asm.not(Width::B32, RDX);
        self.asm.shift(Width::B32, Shr, RDX, 21);
        self.asm.alu_imm(Width::B32, Alu::And, RDX, 1 << 8);
        self.asm.alu(Width::B32, Alu::Or, RAX, RDX);
        self.asm.shift(Width::B32, Shr, RCX, 28);
        self.asm.alu_imm(Width::B32, Alu::And, RCX, 1);
        self.asm.alu(Width::B32, Alu::Or, RAX, RCX);
    }
}

/// Who does it, for the instructions for caches, address translation and TLBs. `None` for DC ZVA, which
/// is a store, and for what has no name.
fn maintenance(op: SysOp) -> Option<Stub> {
    op.name()?;
    match (op.crn(), op.crm()) {
        _ if op == DC_ZVA => None,
        (7, 1 | 5) => Some(Stub::Ic),
        (7, 8 | 9) => Some(Stub::At),
        (7, 4 | 6 | 10..=14) => Some(Stub::Dc),
        (8 | 9, _) => Some(Stub::Tlbi),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use state::{Features, Plan};
    use unit::{Ctx, Reloc, Unit};

    use super::*;
    use crate::{Request, translate};

    /// The first stub that the unit of one word calls.
    fn first_stub(ctx: Ctx, word: u32) -> Option<Stub> {
        let mut unit = Unit::default();
        let request = Request {
            words: &[word],
            entry: 0,
            ctx,
            tagged: &[],
            plan: &Plan::new(Features::default()),
            limit: 1,
        };
        translate(&request, &mut |_, _| false, &mut unit);
        unit.relocs.iter().find_map(|reloc| match reloc {
            Reloc::Stub { id, .. } => Some(*id),
            _ => None,
        })
    }

    #[test]
    fn maintenance_goes_to_the_stub_of_its_kind() {
        for (word, stub) in [
            (0xd50b_7523, Stub::Ic),   // ic ivau, x3
            (0xd508_751f, Stub::Ic),   // ic iallu
            (0xd508_7803, Stub::At),   // at s1e1r, x3
            (0xd508_831f, Stub::Tlbi), // tlbi vmalle1is
            (0xd508_8323, Stub::Tlbi), // tlbi vae1is, x3
        ] {
            assert_eq!(first_stub(Ctx::EL1, word), Some(stub), "{word:#x}");
        }
        // Whether a program may, the host says.
        for (word, stub) in [
            (0xd50b_7b23, Some(Stub::Dc)), // dc cvau, x3
            (0xd50b_7e23, Some(Stub::Dc)), // dc civac, x3
            (0xd50b_7423, None),           // dc zva, x3
        ] {
            assert_eq!(first_stub(Ctx::default(), word), stub, "{word:#x}");
            assert_eq!(first_stub(Ctx::EL1, word), None, "{word:#x}");
        }
    }
}
