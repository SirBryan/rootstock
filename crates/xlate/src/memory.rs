//! Loads and stores of general registers.
//!
//! A guest address is used as it is, so a load is a load. x86 keeps loads in order, stores in order, and
//! no store before an earlier load, so an acquiring load is a plain one. A releasing store is an exchange,
//! which later acquiring loads don't pass.

use core::mem::offset_of;

use a64::{Addr, Extend, Fill, Inst, Order, Reg, Size, Wb};
use state::{Private, Vcpu};
use unit::Ctx;

use crate::asm::{Alu, Cc, Gpr, Mem, RAX, RCX, RDX, Width, Xmm};
use crate::emit::{Done, Emitter, Uncovered};

pub(crate) fn width(size: Size) -> Result<Width, Uncovered> {
    match size {
        Size::B => Ok(Width::B8),
        Size::H => Ok(Width::B16),
        Size::S => Ok(Width::B32),
        Size::D => Ok(Width::B64),
        Size::Q => Err(Uncovered),
    }
}

/// An address, and what its base becomes after the access.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub(crate) at: Mem,
    back: Option<(Reg, i32)>,
}

impl Emitter<'_> {
    /// The instructions of this module.
    pub(crate) fn memory(&mut self, inst: &Inst) -> Done {
        match *inst {
            Inst::Load {
                size,
                fill,
                user: true,
                rt,
                addr,
                ..
            } if self.ctx.has(Ctx::EL1) => {
                let w = width(size)?;
                let at = self.open(addr);
                self.filled(w, fill, RAX, at);
                self.close();
                self.write(rt, RAX);
            }
            Inst::Store {
                size,
                user: true,
                rt,
                addr,
                ..
            } if self.ctx.has(Ctx::EL1) => {
                let w = width(size)?;
                let at = self.open(addr);
                self.store(w, at, rt);
                self.close();
            }
            Inst::Load {
                size,
                fill,
                rt,
                addr,
                ..
            } => {
                let w = width(size)?;
                let place = self.place(addr);
                self.load(w, fill, rt, place.at);
                self.write_back(place);
            }
            Inst::LoadAuth {
                rt, rn, wb, off, ..
            } => {
                let place = self.place(Addr::Imm { rn, wb, off });
                self.load(Width::B64, Fill::Zero, rt, place.at);
                self.write_back(place);
            }
            Inst::LoadLit {
                size,
                fill,
                rt,
                off,
            } => {
                let w = width(size)?;
                self.guest_address(RCX, i64::from(self.word()) * 4 + i64::from(off));
                self.load(w, fill, rt, Mem::at(RCX, 0));
            }
            Inst::Store {
                size,
                order,
                rt,
                addr,
                ..
            } => {
                let w = width(size)?;
                let place = self.place(addr);
                if order == Order::No {
                    self.store(w, place.at, rt);
                } else {
                    self.copy(Width::B64, RAX, rt);
                    self.asm.xchg(w, place.at, RAX);
                }
                self.write_back(place);
            }
            Inst::LoadPair {
                size,
                fill,
                rt,
                rt2,
                rn,
                wb,
                off,
                ..
            } => {
                let place = self.place(Addr::Imm { rn, wb, off });
                match size {
                    Size::S => self.load_words(fill, rt, rt2, place.at),
                    Size::D => {
                        let whole = self.loads_whole(rn, place.at);
                        self.load_pair(whole, rt, rt2, place.at);
                    }
                    _ => return Err(Uncovered),
                }
                self.write_back(place);
            }
            Inst::StorePair {
                size,
                rt,
                rt2,
                rn,
                wb,
                off,
                ..
            } => {
                let place = self.place(Addr::Imm { rn, wb, off });
                match size {
                    Size::S => self.store_words(rt, rt2, place.at),
                    Size::D => self.store_pair(is_stack(rn), rt, rt2, place.at),
                    _ => return Err(Uncovered),
                }
                self.write_back(place);
            }
            // Hints that never fault.
            Inst::Prefetch { .. } | Inst::PrefetchLit { .. } => {}
            _ => return Err(Uncovered),
        }
        Ok(())
    }

    // ------------------------------------------------------------------ addresses

    /// Uses `rcx` and `rdx` at most, and leaves EFLAGS alone.
    pub(crate) fn place(&mut self, addr: Addr) -> Place {
        match addr {
            Addr::Imm { rn, wb, off } => {
                let base = self.read(rn, RCX);
                let (disp, back) = match wb {
                    Wb::No => (off, None),
                    Wb::Pre => (off, Some((rn, off))),
                    Wb::Post => (0, Some((rn, off))),
                };
                Place {
                    at: Mem::at(base, disp),
                    back,
                }
            }
            Addr::Reg { rn, rm, ext, shift } => {
                let base = self.read(rn, RCX);
                let mut index = match ext {
                    Extend::Uxtw => {
                        let m = self.operand(rm, RDX);
                        self.asm.mov(Width::B32, RDX, m);
                        RDX
                    }
                    Extend::Sxtw => {
                        let m = self.operand(rm, RDX);
                        self.asm.sign_extend(Width::B64, Width::B32, RDX, m);
                        RDX
                    }
                    _ => self.read(rm, RDX),
                };
                let mut scale = shift;
                if scale > 3 {
                    self.asm.lea_scaled(Width::B64, RDX, index, 3);
                    index = RDX;
                    scale -= 3;
                }
                Place {
                    at: Mem::indexed(base, index, scale, 0),
                    back: None,
                }
            }
        }
    }

    /// The new base, once the access is done. `rcx` is still what [`Emitter::place`] left there.
    pub(crate) fn write_back(&mut self, place: Place) {
        if let Some((rn, by)) = place.back {
            let to = self.dest(rn, RCX);
            // A pair that loads its own base has overwritten it, which ARM leaves open.
            self.asm.lea(Width::B64, to, Mem::at(place.at.base, by));
            self.write(rn, to);
        }
    }

    // ------------------------------------------------------------------ accesses

    /// LDTR and STTR at EL1 have EL0's rights. While `Private::low_end` is the end of the low half, a page
    /// there that is in the CPU's tables is one that programs may reach, by docs/interfaces.md, section 8,
    /// and a write is allowed to both or none. So the CPU checks all, once PAN does not stand in the way.
    /// Whatever lies from `low_end` on is done by hand. [`Emitter::close`] ends it.
    fn open(&mut self, addr: Addr) -> Mem {
        let place = self.place(addr);
        self.asm.lea(Width::B64, RDX, place.at);
        // Every entry closes the pages again, so after a fault the runtime starts from here. Nothing may
        // be lost until then, not even flags that nobody reads.
        self.have_saved();
        let end = offset_of!(Vcpu, private) + offset_of!(Private, low_end);
        self.asm.alu(Width::B64, Alu::Cmp, RDX, Mem::state(end));
        self.by_hand_if(Cc::Ae);
        self.asm.user_access(true);
        Mem::at(RDX, 0)
    }

    /// Puts EFLAGS.AC back as PAN has it.
    fn close(&mut self) {
        let pan = offset_of!(Vcpu, private) + offset_of!(Private, pan);
        self.asm.mov(Width::B64, RCX, Mem::state(pan));
        let may = self.asm.skip_if_rcx_zero();
        self.asm.user_access(false);
        self.asm.land(may);
    }

    fn load(&mut self, w: Width, fill: Fill, rt: Reg, at: Mem) {
        // Into ZR it is still an access.
        let to = self.dest(rt, RAX);
        self.filled(w, fill, to, at);
        self.write(rt, to);
    }

    fn filled(&mut self, w: Width, fill: Fill, to: Gpr, at: Mem) {
        match fill {
            Fill::Zero => self.asm.zero_extend(w, to, at),
            Fill::Sign32 => self.asm.sign_extend(Width::B32, w, to, at),
            Fill::Sign64 => self.asm.sign_extend(Width::B64, w, to, at),
        }
    }

    fn store(&mut self, w: Width, at: Mem, rt: Reg) {
        if rt == Reg::ZR {
            return self.asm.store_imm(w, at, 0);
        }
        let from = self.read(rt, RAX);
        self.asm.store(w, at, from);
    }

    /// Whether to load the 16 bytes of a pair in one access. At a multiple of 16 it has to be one, as
    /// nobody may see half of a store (docs/interfaces.md, rule 9). But such a load waits for the caches
    /// if a half of it was just stored, some 20 cycles, where two accesses get it from the store at once.
    /// So it is two at the other addresses, and on the stack, as the stores it reads were.
    ///
    /// Bases are mostly multiples of 16: then the offset says which it is, and the other way is a jump
    /// away. Overwrites EFLAGS.
    pub(crate) fn loads_whole(&mut self, base: Reg, at: Mem) -> bool {
        if is_stack(base) {
            return false;
        }
        let whole = at.disp & 8 == 0;
        if self.is_again() {
            return !whole;
        }
        self.asm.test_imm(Width::B32, at.base, 8);
        self.again_if(Cc::Ne);
        whole
    }

    /// Two registers of 64 bits.
    fn load_pair(&mut self, whole: bool, rt: Reg, rt2: Reg, at: Mem) {
        // Nothing is written before both halves are there, as the second access may fault.
        let second = self.dest(rt2, RDX);
        if !whole {
            self.asm.mov(Width::B64, RAX, at);
            self.asm.mov(Width::B64, second, above(at, 8));
            self.write(rt2, second);
            return self.write(rt, RAX);
        }
        let [both, ..] = self.plan.vector_scratch().map(Xmm);
        self.asm.vector_load_all(both, at);
        let first = self.dest(rt, RAX);
        self.asm.low_half(first, both);
        self.write(rt, first);
        self.asm.high_half(second, both);
        self.write(rt2, second);
    }

    fn store_pair(&mut self, stack: bool, rt: Reg, rt2: Reg, at: Mem) {
        if stack {
            self.store(Width::B64, at, rt);
            return self.store(Width::B64, above(at, 8), rt2);
        }
        let [both, ..] = self.plan.vector_scratch().map(Xmm);
        let first = self.operand(rt, RAX);
        self.asm.low_from(both, first);
        if rt2 != Reg::ZR {
            let second = self.operand(rt2, RAX);
            self.asm.insert_high(both, second);
        }
        self.asm.vector_store_all(at, both);
    }

    /// Two registers of 32 bits, in one access of 8 bytes.
    fn load_words(&mut self, fill: Fill, rt: Reg, rt2: Reg, at: Mem) {
        self.asm.mov(Width::B64, RAX, at);
        self.write_words(fill, rt, rt2);
    }

    /// The two registers = the halves of `rax`.
    pub(crate) fn write_words(&mut self, fill: Fill, rt: Reg, rt2: Reg) {
        self.asm.rorx(Width::B64, RDX, RAX, 32);
        for (register, half) in [(rt, RAX), (rt2, RDX)] {
            let to = self.dest(register, half);
            if fill == Fill::Zero {
                self.asm.mov(Width::B32, to, half);
            } else {
                self.asm.sign_extend(Width::B64, Width::B32, to, half);
            }
            self.write(register, to);
        }
    }

    fn store_words(&mut self, rt: Reg, rt2: Reg, at: Mem) {
        if rt == Reg::ZR && rt2 == Reg::ZR {
            return self.asm.store_imm(Width::B64, at, 0);
        }
        // The address is in `rcx` at most, as a pair has no index.
        self.copy(Width::B32, RAX, rt2);
        self.asm.rorx(Width::B64, RAX, RAX, 32);
        if rt != Reg::ZR {
            self.copy(Width::B32, RDX, rt);
            self.asm.lea(Width::B64, RAX, Mem::indexed(RAX, RDX, 0, 0));
        }
        self.asm.store(Width::B64, at, RAX);
    }
}

/// Whether pairs from this base are two accesses.
pub(crate) fn is_stack(base: Reg) -> bool {
    matches!(base, Reg::SP | Reg(29))
}

pub(crate) fn above(at: Mem, by: i32) -> Mem {
    Mem {
        disp: at.disp + by,
        ..at
    }
}
