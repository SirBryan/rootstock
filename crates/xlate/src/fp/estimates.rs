//! FRECPE and FRSQRTE of singles: ARM's estimates, which have 8 bits and are the same on every CPU.
//!
//! Each is the exact result for the middle of the numbers that share the operand's first digits, rounded to
//! 8 bits. No such result is halfway between two of these, and none is near it. x86's own estimates are good
//! to one part in 2730 and differ between CPUs: rounded, the most that they are off by is one in the last
//! place. So this takes the lower of the two candidates, and a product in integers tells whether it is the
//! other. Nothing here raises a flag, as nothing does on ARM. The runtime does what is not a normal number,
//! or has a result that isn't.

use a64::{Lanes, Size, V};

use crate::asm::{Cc, RAX, Width, Xmm};
use crate::emit::Emitter;
use crate::vector::{SLLD, SRLD, splat};
use crate::vop::*;

/// The sign, the exponent and the 8 bits.
const KEPT: u64 = 0xffff_8000;
/// What makes the lower candidate of an estimate when what is not in [`KEPT`] is cut off: half of the last
/// place, less the most that the estimate is too large by.
const LOWER: u64 = 0x4000 - 0x1800;

impl Emitter<'_> {
    pub(crate) fn estimate(&mut self, root: bool, lanes: Lanes, vd: V, vn: V) {
        let [t, u, w] = self.vector_scratch();
        let n = self.vector_read(vn, w);
        let words = |value| splat(Size::S, value);
        // The sign is shifted out of the way, or a negative number is one of the rare. Then the least of the
        // good ones becomes the least integer, and what is above the greatest is above as an integer too.
        let (least, greatest) = if root {
            (0x7f80_0000, 0xfeff_ffff)
        } else {
            (0x7f00_0000, 0x7bff_ffff)
        };
        let least = self.asm.constant(words(least));
        let greatest = self.asm.constant(words(greatest));
        if root {
            self.asm.vector(VPADDD, t, n, least);
        } else {
            self.asm.vector(VPADDD, t, n, n);
            self.asm.vector(VPADDD, t, t, least);
        }
        self.asm.vector(VPCMPGTD, t, t, greatest);
        self.asm.general_from(VMOVMSKPS, Width::B32, RAX, t);
        let wanted = match lanes {
            Lanes::One => 1,
            Lanes::Low => 3,
            Lanes::Full => 15,
        };
        self.asm.test_imm(Width::B32, RAX, wanted);
        self.rare_if(Cc::Ne);

        // The middle of the numbers with these digits: 8 of them, or 7 for the root.
        let kept = self.asm.constant(words(KEPT));
        let (digits, half) = if root {
            (words(0xffff_0000), words(0x8000))
        } else {
            (words(KEPT), words(0x4000))
        };
        let (digits, half) = (self.asm.constant(digits), self.asm.constant(half));
        self.asm.vector(VPAND, t, n, digits);
        self.asm.vector(VPOR, t, t, half);
        self.vector1(if root { VRSQRTPS } else { VRCPPS }, u, t);
        let lower = self.asm.constant(words(LOWER));
        self.asm.vector(VPADDD, u, u, lower);

        // Whether the exact result is above the middle between the candidates, `k / 512`: of a reciprocal,
        // whether `k` times the operand is less than 1, and of a root, whether `k` squared is. As integers.
        if root {
            // An odd power of 2 in the operand doubles it, or halves the limit.
            let waiting = Self::waiting(0);
            let odd = self.asm.constant(words(0x0800_0000));
            let limit = self.asm.constant(words(0x07ff_ffff));
            self.vector_shift(SLLD, w, t, 4);
            self.asm.vector(VPAND, w, w, odd);
            self.asm.vector(VPOR, w, w, limit);
            self.asm.vector_store_all(waiting, w);
            self.middle(w, u);
            self.asm.vector(VPMADDWD, w, w, w);
            let digits = self.asm.constant(words(0xff));
            let first = self.asm.constant(words(0x100));
            self.vector_shift(SRLD, t, t, 15);
            self.asm.vector(VPAND, t, t, digits);
            self.asm.vector(VPOR, t, t, first);
            self.asm.vector(VPMULLD, w, w, t);
            self.asm.vector(VPCMPGTD, w, w, waiting);
        } else {
            self.middle(w, u);
            self.middle(t, t);
            self.asm.vector(VPMADDWD, w, w, t);
            let limit = self.asm.constant(words((1 << 19) - 1));
            self.asm.vector(VPCMPGTD, w, w, limit);
        }
        // One more in the last place, but where it is not.
        self.asm.vector(VPANDN, w, w, kept);
        self.asm.vector(VPAND, u, u, kept);
        self.asm.vector(VPSUBD, u, u, w);
        self.vector_finish(vd, lanes, Size::S, u);
    }

    /// `to` = the first 9 digits of a number and a 1 behind them, as an integer.
    fn middle(&mut self, to: Xmm, from: Xmm) {
        let digits = self.asm.constant(splat(Size::S, 0x1fe));
        let ends = self.asm.constant(splat(Size::S, 0x201));
        self.vector_shift(SRLD, to, from, 14);
        self.asm.vector(VPAND, to, to, digits);
        self.asm.vector(VPOR, to, to, ends);
    }
}
