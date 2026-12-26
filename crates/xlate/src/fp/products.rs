//! Sums of products of 16-bit numbers with the exponent of 32-bit ones, which are the upper halves of these.
//!
//! BFMLALB and BFMLALT are as FMLA is. BFDOT and BFMMLA round every sum to odd: towards zero, and then the last
//! bit is set if anything was lost. x86 has no such rounding, and its own instructions for this format round to
//! even. But the difference of a rounded sum and one of its terms is the other term exactly where nothing was
//! lost, whichever of the two is larger.
//!
//! They also have a mode of their own, with denormal numbers as zeros, and tell nothing in FPSR. So the code
//! here works with another MXCSR, and puts the old one back. The runtime gets what overflows, and NaNs.

use a64::{Inst, Lanes, Size, V, V3Op};

use crate::asm::{Cc, Mem, Vm, Width, Xmm};
use crate::emit::{Done, Emitter, Uncovered};
use crate::vector::{SLLD, ZERO, shuffle, splat};
use crate::vop::*;

use super::lanes::Shape;

/// MXCSR with every exception masked, denormal numbers taken for zeros, and rounding towards zero.
const MODE: i32 = 0xff_c0;
/// Of its flags: an invalid operation, and a result that is too large.
const FAILED: i32 = 0b1001;
/// Predicates of `VCMPPS`. The first is invalid for every NaN.
const EQUAL: u8 = 0x10;
const NOT_EQUAL: u8 = 0x4;
/// The upper half of each 32 bits.
const UPPER: u32 = 0xffff_0000;

/// An operand, and which of its 32 bits come to each place.
#[derive(Clone, Copy)]
struct Pairs(V, u8);

/// Each at its own place.
const SAME: u8 = 0b11_10_01_00;

impl Emitter<'_> {
    pub(crate) fn brain_float(&mut self, inst: &Inst) -> Done {
        let (op, lanes, vd, vn, vm, idx) = match *inst {
            Inst::V3 {
                op,
                lanes,
                vd,
                vn,
                vm,
                ..
            } => (op, lanes, vd, vn, vm, None),
            Inst::VElem {
                op,
                lanes,
                vd,
                vn,
                vm,
                idx,
                ..
            } => (op, lanes, vd, vn, vm, Some(idx)),
            _ => return Err(Uncovered),
        };
        if let V3Op::Bfmlalb | V3Op::Bfmlalt = op {
            self.accumulate_brains(op == V3Op::Bfmlalt, vd, vn, vm, idx);
            return Ok(());
        }
        let [mode, old, new] = [0, 4, 8].map(|at| Mem {
            disp: Self::waiting(0).disp + at,
            ..Self::waiting(0)
        });
        let rounds: &[[u8; 2]] = match (op, idx) {
            (V3Op::Bfdot, None) => &[[SAME, SAME]],
            (V3Op::Bfdot, Some(idx)) => &[[SAME, idx * 0b01_01_01_01]],
            // Each row of `n` by each of `m`: their first halves, then the second.
            (V3Op::Bfmmla, None) => &[
                [0b10_10_00_00, 0b10_00_10_00],
                [0b11_11_01_01, 0b11_01_11_01],
            ],
            _ => return Err(Uncovered),
        };
        self.asm.store_mxcsr(old);
        self.asm.store_imm(Width::B32, mode, MODE);
        // The instruction is not started again from here on, as FPSR is in MXCSR.
        self.asm.load_mxcsr(mode);
        let [t, u, w] = self.vector_scratch();
        for (round, &[n, m]) in rounds.iter().enumerate() {
            if round != 0 {
                self.asm.vector_store_all(Self::waiting(2), u);
            }
            self.brain_products([Pairs(vn, n), Pairs(vm, m)]);
            self.add_to_odd(t, u, w, [t, u]);
            let mut sum = t;
            if round != 0 {
                self.asm.vector_load_all(t, Self::waiting(2));
            } else if let Some(home) = self.vector_home(vd).filter(|home| home.0 < 16) {
                sum = home;
            } else {
                let from = self.vector_operand(vd);
                self.vector1(VMOVAPS, t, from);
            }
            self.add_to_odd(sum, w, u, [t, w]);
        }
        self.asm.store_mxcsr(new);
        self.asm.load_mxcsr(old);
        self.asm.test_imm(Width::B32, new, FAILED);
        self.rare_if_put_back(Cc::Ne);
        let size = if lanes == Lanes::Full {
            Size::Q
        } else {
            Size::D
        };
        self.vector_end(vd, size, u);
        Ok(())
    }

    /// BFMLALB and BFMLALT: of each two numbers in `n` one, the `upper` or the other.
    fn accumulate_brains(&mut self, upper: bool, vd: V, vn: V, vm: V, idx: Option<u8>) {
        let shape = Shape {
            lanes: Lanes::Full,
            esz: Size::S,
        };
        let [t, u, w] = self.vector_scratch();
        match idx {
            Some(idx) => {
                let from = self.vector_read(vm, u);
                let everywhere = shuffle(|at| match at % 4 {
                    0 | 1 => ZERO,
                    byte => 2 * idx + byte - 2,
                });
                let everywhere = self.asm.constant(everywhere);
                self.asm.vector(VPSHUFB, u, from, everywhere);
            }
            None => self.widen_brains(upper, u, vm),
        }
        let a = self.vector_operand(vd);
        self.vector1(VMOVAPS, t, a);
        self.widen_brains(upper, w, vn);
        if !self.is_checked() {
            self.trap_nans(shape, w, t, w.into());
            self.widen_brains(upper, w, vn);
        }
        self.asm.vector(VFMADD231PS, t, u, w);
        self.check_lanes(shape, t, true);
        self.vector_write(vd, t);
    }

    /// `to` = one of each two numbers, as 32-bit ones.
    fn widen_brains(&mut self, upper: bool, to: Xmm, from: V) {
        let from = self.vector_read(from, to);
        if upper {
            let upper = self.asm.constant(splat(Size::S, UPPER.into()));
            self.asm.vector(VPAND, to, from, upper);
        } else {
            self.vector_shift(SLLD, to, from, 16);
        }
    }

    /// The first two scratch registers = the products of the lower halves of each 32 bits, and of the upper.
    /// They are exact, or zero for a denormal one.
    fn brain_products(&mut self, operands: [Pairs; 2]) {
        let [t, u, w] = self.vector_scratch();
        for (operand, to) in operands.into_iter().zip([t, u]) {
            let from = self.pairs_of(operand, to);
            self.vector_shift(SLLD, to, from, 16);
        }
        self.asm.vector(VMULPS, t, t, u);
        for (operand, to) in operands.into_iter().zip([u, w]) {
            let from = self.pairs_of(operand, to);
            let upper = self.asm.constant(splat(Size::S, UPPER.into()));
            self.asm.vector(VPAND, to, from, upper);
        }
        self.asm.vector(VMULPS, u, u, w);
    }

    fn pairs_of(&mut self, Pairs(register, places): Pairs, scratch: Xmm) -> Xmm {
        if places == SAME {
            return self.vector_read(register, scratch);
        }
        let from = self.vector_operand(register);
        self.vector1_imm(VPSHUFD, scratch, from, places);
        scratch
    }

    /// `to = a + b`, rounded to odd. Overwrites the other two, which `a` and `b` may be in this order.
    fn add_to_odd(&mut self, a: Xmm, b: Xmm, to: Xmm, [first, second]: [Xmm; 2]) {
        self.asm.vector(VADDPS, to, a, b);
        let mut kept = Vm::Reg(a);
        if a == first {
            self.asm.vector_store_all(Self::waiting(1), a);
            kept = Self::waiting(1).into();
        }
        self.asm.vector(VSUBPS, first, to, a);
        self.asm.vector_imm(VCMPPS, first, first, b, EQUAL);
        self.asm.vector(VSUBPS, second, to, b);
        self.asm.vector_imm(VCMPPS, second, second, kept, EQUAL);
        self.asm.vector(VANDPS, first, first, second);
        let last = self.asm.constant(splat(Size::S, 1));
        self.asm.vector(VANDNPS, first, first, last);
        // What was too small is zero, and stays it.
        let zero = self.asm.constant(0);
        self.asm.vector_imm(VCMPPS, second, to, zero, NOT_EQUAL);
        self.asm.vector(VANDPS, first, first, second);
        self.asm.vector(VORPS, to, to, first);
    }
}
