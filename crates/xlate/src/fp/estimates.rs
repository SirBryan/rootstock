//! FRECPE and FRSQRTE of singles: ARM's estimates, which have 8 bits and are the same on every CPU.
//!
//! Each is the exact result for the middle of the numbers that share the operand's first digits, rounded to
//! 8 bits. No such result is halfway between two of these, and none is near it. x86's own estimates are good
//! to one part in 2730 and differ between CPUs: rounded, the most that they are off by is one in the last
//! place. So this takes the lower of the two candidates, and what the middle between them gives, times the operand and less 1, tells
//! whether it is the other. That is exact in the CPU's singles, as few digits are left of each: so nothing here raises a flag, as
//! nothing does on ARM. The runtime does what is not a normal number, or has a result that isn't.

use a64::{Lanes, Size, V};

use crate::asm::{Cc, RAX, Width};
use crate::emit::Emitter;
use crate::vector::{SRLD, number_bits, splat};
use crate::vop::*;

/// The sign, the exponent and the 8 bits.
const KEPT: u64 = 0xffff_8000;
/// What makes the lower candidate of an estimate when what is not in [`KEPT`] is cut off: half of the last
/// place, less the most that the estimate is too large by.
const LOWER: u64 = 0x4000 - 0x1800;
/// The first bit that is cut off: half of the last place.
const HALF: u64 = 0x4000;

impl Emitter<'_> {
    pub(crate) fn estimate(&mut self, root: bool, lanes: Lanes, vd: V, vn: V) {
        let [t, u, w] = self.vector_scratch();
        let mut n = self.vector_read(vn, w);
        if lanes == Lanes::Low {
            // Then no lane has anything else, which could raise a flag or trap.
            self.vector1(VMOVDDUP, w, n);
            n = w;
        }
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
        let one = lanes == Lanes::One;
        self.asm.test_imm(Width::B32, RAX, if one { 1 } else { 15 });
        self.rare_elsewhere_if(Cc::Ne);

        // The middle of the numbers with these digits: 8 of them, or 7 for the root.
        let kept = self.asm.constant(words(KEPT));
        let (digits, half) = if root {
            (words(0xffff_0000), words(0x8000))
        } else {
            (words(KEPT), words(HALF))
        };
        let (digits, half) = (self.asm.constant(digits), self.asm.constant(half));
        self.asm.vector(VPAND, t, n, digits);
        self.asm.vector(VPOR, t, t, half);
        self.vector1(if root { VRSQRTPS } else { VRCPPS }, u, t);
        let lower = self.asm.constant(words(LOWER));
        self.asm.vector(VPADDD, u, u, lower);

        // Whether the exact result is above the middle between the candidates: of a reciprocal, whether the operand times
        // that is less than 1, and of a root, whether times its square it is. The other lanes of one are not calculated with.
        let middle = self.asm.constant(words(HALF));
        self.asm.vector(VPAND, u, u, kept);
        self.asm.vector(VPOR, u, u, middle);
        let unit = self.asm.constant(words(0x3f80_0000));
        let (multiply, less_one) = if one {
            (VMULSS, VFMSUB213SS)
        } else {
            (VMULPS, VFMSUB213PS)
        };
        if root {
            self.asm.vector(multiply, w, u, t);
            self.asm.vector(less_one, w, u, unit);
        } else {
            self.asm.vector_copy(w, u);
            self.asm.vector(less_one, w, t, unit);
        }
        // Its sign is another half of the last place, which makes the upper one of them. What comes with it is less than that.
        self.vector_shift(SRLD, w, w, 17);
        self.asm.vector(VPADDD, u, u, w);
        self.asm.vector(VPAND, u, u, kept);
        self.vector_finish(vd, lanes, Size::S, u);
        if !self.is_checked() {
            if vn != vd {
                self.vector_numbers_are(vn, number_bits(lanes, Size::S));
            }
            self.vector_numbers_are(vd, number_bits(Lanes::Full, Size::S));
        }
        if root {
            // The operand is less than 2^128.
            self.vector_is_no_smaller(vd, 64);
        }
    }
}

#[cfg(test)]
mod tests {
    use state::{Features, Plan};
    use unit::{Ctx, NoPeek, Unit, Words};

    use crate::{Request, translate};

    /// How many bytes of code these words have, with their constants and all.
    fn length(words: &[u32], features: Features) -> usize {
        let mut unit = Unit::default();
        let request = Request {
            words,
            entry: 0,
            ctx: Ctx::default(),
            tagged: &[],
            ends: &Words::NONE,
            splits: &Words::NONE,
            ways: None,
            plan: &Plan::new(features),
            limit: words.len() as u32,
        };
        translate(&request, &mut NoPeek, &mut unit);
        unit.code.len()
    }

    /// The look is for a NaN and for a factor too small to take half of, and is more than the step itself.
    #[test]
    fn a_step_of_newtons_has_no_look_at_what_an_estimate_gave() {
        // FRSQRTE V2, V1; and twice FMUL V3, V1, V2; FRSQRTS V4, V3, V2; FMUL V2, V2, V4
        let step = [0x6e22_dc23, 0x4ea2_fc64, 0x6e24_dc42];
        let known = [&[0x6ea1_d822][..], &step, &step].concat();
        // The same with the estimate moved to V2 from elsewhere, FMOV V2.S[3], W0, in between: nothing is known of it then.
        let inserted = [&[0x6ea1_d822, 0x4e1c_1c02][..], &step, &step].concat();
        let alone = [0x6ea1_d822, 0x4e1c_1c02];
        for features in [Features::default(), Features::AVX512] {
            let of = |words: &[u32]| length(words, features);
            let first = of(&known[..4]) - of(&known[..1]);
            let second = of(&known) - of(&known[..4]);
            let looked_at = of(&inserted[..5]) - of(&alone);
            assert!(first + 60 < looked_at, "{first} and {looked_at} bytes");
            assert!(second + 60 < looked_at, "{second} and {looked_at} bytes");
        }
    }
}
