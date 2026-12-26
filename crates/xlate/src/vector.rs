//! What every emitter of vector instructions works with: where an ARM vector register is, and how a
//! result gets there.
//!
//! An emitter reads its sources where they are, in a host register or in the vCPU, works in the three
//! scratch registers, and writes the destination last, since that may be one of the sources.

mod memory;

use a64::{Size, V};

use crate::asm::{Vm, Xmm};
use crate::emit::Emitter;
use crate::vop::{VINSERTPS, VMOVD, VMOVQ};

/// Which vector registers are known to be zero from some bit on, a bit for each. It holds inside a
/// straight run of code: whoever enters it elsewhere may bring anything.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Zeros {
    from_32: u32,
    from_64: u32,
}

impl Emitter<'_> {
    /// The vector registers that are free inside one ARM instruction.
    pub(crate) fn vector_scratch(&self) -> [Xmm; 3] {
        self.plan.vector_scratch().map(Xmm)
    }

    /// A vector register as an operand: where it is.
    pub(crate) fn vector_operand(&self, register: V) -> Vm {
        self.vector_home(register)
            .map_or(Vm::Mem(Self::vector_slot(register)), Vm::Reg)
    }

    /// A host register with the value: its home, not to be written, or `scratch`.
    pub(crate) fn vector_read(&mut self, register: V, scratch: Xmm) -> Xmm {
        self.vector_home(register).unwrap_or_else(|| {
            self.asm.vector_load(scratch, Self::vector_slot(register));
            scratch
        })
    }

    /// The same for a source of which the lowest `size` count. What is above them is zero if they come
    /// from the vCPU, and else whatever it is.
    #[expect(dead_code, reason = "for the scalar instructions")]
    pub(crate) fn vector_read_low(&mut self, register: V, size: Size, scratch: Xmm) -> Xmm {
        let load = match size {
            Size::S => VMOVD,
            Size::D => VMOVQ,
            _ => return self.vector_read(register, scratch),
        };
        self.vector_home(register).unwrap_or_else(|| {
            let slot = Self::vector_slot(register);
            self.asm.vector(load, scratch, Xmm(0), slot);
            scratch
        })
    }

    /// Whether all bits from `size` on, S or D, are known to be zero.
    #[expect(dead_code, reason = "for the operations on 64 bits and scalars")]
    pub(crate) fn vector_is_low(&self, register: V, size: Size) -> bool {
        let known = match size {
            Size::S => self.zeros.from_32,
            Size::D => self.zeros.from_64,
            _ => 0,
        };
        known >> register.0 & 1 != 0
    }

    /// Where to put a new value: the register's home, or `scratch`. [`Emitter::vector_write`] ends it.
    pub(crate) fn vector_dest(&self, register: V, scratch: Xmm) -> Xmm {
        self.vector_home(register).unwrap_or(scratch)
    }

    /// The register = all 128 bits of `from`.
    pub(crate) fn vector_write(&mut self, register: V, from: Xmm) {
        self.vector_write_low(register, Size::Q, from);
    }

    /// The same where the bits of `from` are zero from `size` on.
    pub(crate) fn vector_write_low(&mut self, register: V, size: Size, from: Xmm) {
        match self.vector_home(register) {
            Some(home) => self.asm.vector_copy(home, from),
            None => self.asm.vector_store_all(Self::vector_slot(register), from),
        }
        let bit = 1 << register.0;
        self.zeros.from_32 &= !bit;
        self.zeros.from_64 &= !bit;
        if size <= Size::S {
            self.zeros.from_32 |= bit;
        }
        if size <= Size::D {
            self.zeros.from_64 |= bit;
        }
    }

    /// The register = the lowest `size` of `from`, S, D or Q, and zeros. May change `from`.
    pub(crate) fn vector_end(&mut self, register: V, size: Size, from: Xmm) {
        let to = self.vector_dest(register, from);
        match size {
            Size::S => self.asm.vector_imm(VINSERTPS, to, from, from, 0b1110),
            Size::D => self.asm.vector(VMOVQ, to, Xmm(0), from),
            _ => return self.vector_write(register, from),
        }
        self.vector_write_low(register, size, to);
    }
}
