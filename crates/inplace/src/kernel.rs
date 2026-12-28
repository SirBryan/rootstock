//! What a kernel's code has beyond a program's: registers of EL1 and the fields of PSTATE, which the host keeps in
//! memory behind the save area, and accesses with a program's rights.
//!
//! The CPU runs it at EL0 too, so all of these would trap.

use a64::{Addr, Inst, Mask, PstateField, Reg, SysOp, SysReg};

use crate::asm;
use crate::fate::Fate;
use crate::stub::{At, Builder, Stub};

/// Where the registers of the guest's EL1 are: bytes from the start of the save area, which is as large as that takes
/// where code of EL1 runs.
#[derive(Clone, Copy, Debug)]
pub struct Kernel {
    pub register: fn(SysReg) -> Option<Register>,
    /// 4 bytes with DAIF, `SPSel`, DIT and SSBS where SPSR has them.
    pub pstate: u32,
    /// 4 bytes, 0 if no interrupt waits: whoever lets interrupts in asks the host otherwise ([`Way::Asks`](crate::Way)).
    pub pending: u32,
}

/// What a stub may do with a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Register {
    /// Its 8 bytes are here, and these are the bits that keep what is written, the others being 0. 0: a write is the
    /// host's to do.
    At { offset: u32, writable: u64 },
    /// SP_EL0's are here, which is not for the code that uses it as its stack pointer.
    OtherStack { offset: u32 },
    /// It is always this.
    Is(u16),
}

/// Of LDTR and STTR: without it they are LDUR and STUR.
const UNPRIVILEGED: u32 = 1 << 11;
const DAIF: (u32, u32) = (6, 4);
const DIT: (u32, u32) = (24, 1);
const SSBS: (u32, u32) = (12, 1);
const SP: (u32, u32) = (0, 1);

/// The fate of an instruction in code of EL1, if it is another one than in a program.
pub(crate) fn vet(word: u32, inst: &Inst, kernel: &Kernel) -> Option<Fate> {
    Some(match *inst {
        Inst::Mrs { rt, reg } => read(kernel, rt, reg)?,
        Inst::Msr {
            rt,
            reg: SysReg::DAIF,
        } => Fate::Stub(mask(kernel, inst, &Change::To(rt))),
        Inst::Msr { rt, reg } => write(kernel, inst, rt, reg)?,
        Inst::MsrImm { field, imm } => change(kernel, inst, field, imm.into())?,
        Inst::Sys { op, rt } => clean(op, rt)?,
        Inst::Load {
            user: true,
            addr: Addr::Imm { rn, off, .. },
            ..
        }
        | Inst::Store {
            user: true,
            addr: Addr::Imm { rn, off, .. },
            ..
        } => {
            if rn == Reg::SP {
                Fate::Trap
            } else if off < 0 {
                Fate::Stub(as_program_below(word, inst, rn, off))
            } else {
                Fate::Stub(as_program(word, rn))
            }
        }
        Inst::Load { user: true, .. } | Inst::Store { user: true, .. } => Fate::Trap,
        _ => return None,
    })
}

/// DC by address, which goes through at EL0 where the host lets it. The two that this CPU has not at EL0 or at all have
/// another that does no less.
fn clean(op: SysOp, rt: Reg) -> Option<Fate> {
    const IVAC: SysOp = SysOp::new(0, 7, 6, 1);
    const CVAC: SysOp = SysOp::new(3, 7, 10, 1);
    const CVAU: SysOp = SysOp::new(3, 7, 11, 1);
    const CVAP: SysOp = SysOp::new(3, 7, 12, 1);
    const CIVAC: SysOp = SysOp::new(3, 7, 14, 1);
    match op {
        CVAC | CVAU | CIVAC => Some(Fate::Same),
        IVAC => Some(Fate::Word(asm::sys(CIVAC, rt))),
        CVAP => Some(Fate::Word(asm::sys(CVAC, rt))),
        _ => None,
    }
}

/// LDTR and STTR: every page of the low half that EL1 has here is a program's too, so there the plain instruction
/// with the same offset does it. In the high half it is the host's to do. A copy to a program is a loop of these, which
/// takes them in.
fn as_program(word: u32, rn: Reg) -> Stub {
    let mut b = Builder::new(Mask::default(), 0, 0);
    b.push(At::Before, asm::tbz_high(rn, 55, 2));
    b.push(At::Before, asm::UDF);
    b.push(At::Before, word & !UNPRIVILEGED);
    b.finish()
}

/// The same with an offset below 0, which can lead from the low half to the high one: the address itself is looked at.
fn as_program_below(word: u32, inst: &Inst, rn: Reg, off: i32) -> Stub {
    const OFFSET: u32 = 0x1ff << 12;
    const BASE: u32 = 0x1f << 5;
    let mut b = Builder::new(inst.uses() | inst.defs(), 1, 0);
    let at = b.x(0);
    b.push(At::Before, asm::add_imm(at, rn, off));
    b.push(At::Before, asm::tbz_high(at, 55, 2));
    b.push(At::Before, asm::UDF);
    b.push(
        At::Before,
        word & !(UNPRIVILEGED | OFFSET | BASE) | u32::from(at.0) << 5,
    );
    b.finish()
}

fn read(kernel: &Kernel, rt: Reg, reg: SysReg) -> Option<Fate> {
    let field = match reg {
        SysReg::DAIF => Some(DAIF),
        SysReg::DIT => Some(DIT),
        SysReg::SSBS => Some(SSBS),
        SysReg::SPSEL => Some(SP),
        _ => None,
    };
    if let Some((from, bits)) = field {
        if rt == Reg::ZR {
            return Some(Fate::Word(asm::NOP));
        }
        let mut b = Builder::new(Mask::default(), 0, 0);
        b.save_area(At::Before, rt);
        b.push(At::After, asm::w_at(true, rt, rt, kernel.pstate));
        b.push(At::After, asm::and_bits(rt, rt, from, bits));
        b.back();
        return Some(Fate::Stub(b.done()));
    }
    match (kernel.register)(reg)? {
        Register::Is(value) if rt != Reg::ZR => Some(Fate::Word(asm::movz(rt, value))),
        Register::At { offset, .. } if rt != Reg::ZR => {
            let mut b = Builder::new(Mask::default(), 0, 0);
            b.save_area(At::Before, rt);
            b.push(At::After, asm::x_at(true, rt, rt, offset));
            b.back();
            Some(Fate::Stub(b.done()))
        }
        Register::Is(_) | Register::At { .. } => Some(Fate::Word(asm::NOP)),
        Register::OtherStack { offset } => Some(if rt == Reg::ZR {
            Fate::Trap
        } else {
            let mut b = Builder::holding(rt);
            other_stack(kernel, &mut b, rt);
            b.keep();
            b.save_area(At::After, rt);
            b.push(At::After, asm::x_at(true, rt, rt, offset));
            b.back();
            Fate::Stub(b.done())
        }),
    }
}

/// Goes on only while SP_EL0 is not the stack pointer in use: otherwise it has no name.
fn other_stack(kernel: &Kernel, b: &mut Builder, x: Reg) {
    b.save_area(At::Before, x);
    b.push(At::Before, asm::w_at(true, x, x, kernel.pstate));
    b.push(At::Before, asm::tbnz_low(x, SP.0, 2));
    b.push(At::Before, asm::UDF);
}

fn write(kernel: &Kernel, inst: &Inst, rt: Reg, reg: SysReg) -> Option<Fate> {
    let (offset, half, other) = match (kernel.register)(reg)? {
        Register::At { offset, writable } if writable == u64::MAX => (offset, false, false),
        // The upper half of its word is never anything but 0.
        Register::At { offset, writable } if writable == u32::MAX.into() => (offset, true, false),
        Register::OtherStack { offset } => (offset, false, true),
        Register::At { .. } | Register::Is(_) => return Some(Fate::Trap),
    };
    let mut b = Builder::new(inst.uses(), 1, 0);
    let area = b.x(0);
    if other {
        other_stack(kernel, &mut b, area);
    }
    b.save_area(At::Before, area);
    let store = if half {
        asm::w_at(false, rt, area, offset)
    } else {
        asm::x_at(false, rt, area, offset)
    };
    b.push(At::Before, store);
    Some(Fate::Stub(b.finish()))
}

/// What `MSR` does to DAIF.
enum Change {
    To(Reg),
    /// These bits of PSTATE are cleared: the first, and how many.
    Clear(u32, u32),
}

fn change(kernel: &Kernel, inst: &Inst, field: PstateField, imm: u32) -> Option<Fate> {
    let first = imm.trailing_zeros();
    let count = imm.count_ones();
    // The others are not one immediate.
    let is_run = imm != 0 && imm >> first == (1 << count) - 1;
    match field {
        PstateField::DaifSet if is_run => {
            Some(Fate::Stub(set(kernel, inst, DAIF.0 + first, count, true)))
        }
        PstateField::DaifClr if is_run => {
            let change = Change::Clear(DAIF.0 + first, count);
            Some(Fate::Stub(mask(kernel, inst, &change)))
        }
        PstateField::Dit | PstateField::Ssbs => {
            let (bit, _) = if field == PstateField::Dit { DIT } else { SSBS };
            Some(Fate::Stub(set(kernel, inst, bit, 1, imm & 1 != 0)))
        }
        _ => None,
    }
}

/// Sets or clears bits of PSTATE that let nothing in.
fn set(kernel: &Kernel, inst: &Inst, from: u32, count: u32, on: bool) -> Stub {
    let mut b = Builder::new(inst.uses(), 2, 0);
    let (area, pstate) = (b.x(0), b.x(1));
    b.push(At::Before, asm::w_at(true, pstate, area, kernel.pstate));
    let word = if on {
        asm::orr_bits(pstate, pstate, from, count)
    } else {
        asm::and_but_bits(pstate, pstate, from, count)
    };
    b.push(At::Before, word);
    b.push(At::Before, asm::w_at(false, pstate, area, kernel.pstate));
    b.finish()
}

/// Changes DAIF, which may let an interrupt in. If one waits the instruction is done, and the host is asked.
fn mask(kernel: &Kernel, inst: &Inst, change: &Change) -> Stub {
    let mut b = Builder::new(inst.uses(), 2, 0);
    let (area, pstate) = (b.x(0), b.x(1));
    b.push(At::Before, asm::w_at(true, pstate, area, kernel.pstate));
    match *change {
        Change::To(rt) => {
            b.push(At::Before, asm::eor(false, pstate, pstate, rt));
            b.push(
                At::Before,
                asm::and_but_bits(pstate, pstate, DAIF.0, DAIF.1),
            );
            b.push(At::Before, asm::eor(false, pstate, pstate, rt));
        }
        Change::Clear(from, count) => {
            b.push(At::Before, asm::and_but_bits(pstate, pstate, from, count));
        }
    }
    b.push(At::Before, asm::w_at(false, pstate, area, kernel.pstate));
    b.begin(1);
    let waits = pstate;
    b.push(At::Before, asm::w_at(true, waits, area, kernel.pending));
    // Past the three words back.
    b.push(At::Before, asm::cbnz(false, waits, 4));
    b.restore();
    b.back();
    b.restore();
    b.push(At::Asks, asm::UDF);
    b.done()
}
