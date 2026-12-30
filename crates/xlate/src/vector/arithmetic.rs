//! Integers of the same size in and out: logic, addition, comparison, the smaller and larger, pairs and
//! whole vectors to one element, and counts of bits.

use a64::{Inst, Lanes, Size, V, V2Op, V3Op, VAcrossOp, VPairOp};

use crate::asm::{Vm, Vop, Xmm};
use crate::emit::{Done, Emitter, Uncovered};
use crate::vop::*;

use super::{
    PABS, PADD, PCMPEQ, PCMPGT, PMAXS, PMAXU, PMINS, PMINU, PSRA, PSRL, PSUB, SRAD, SRLD, SRLW,
    Sizes, ZERO, covered, of, ones, shuffle, sign, splat, wider,
};

/// The third operand of AVX-512's comparisons.
const NOT_LESS: u8 = 5;
const GREATER: u8 = 6;

/// The halves of a register exchanged, for `VPSHUFD`; and each pair's upper word at the lower's place.
const SWAP_HALVES: u8 = 0b01_00_11_10;
const UPPER_WORDS: u8 = 0b11_11_01_01;

impl Emitter<'_> {
    /// The instructions of this module.
    pub(crate) fn vector_arithmetic(&mut self, inst: &Inst) -> Done {
        match *inst {
            Inst::V3 {
                op,
                esz,
                lanes,
                vd,
                vn,
                vm,
            } => self.arithmetic_of_two(op, esz, lanes, vd, vn, vm),
            Inst::V2 {
                op,
                esz,
                lanes,
                vd,
                vn,
            } => self.arithmetic_of_one(op, esz, lanes, vd, vn),
            Inst::VAcross {
                op: VAcrossOp::Uminv,
                esz: Size::B,
                q: true,
                vd,
                vn,
            } => {
                if !self.search(vd, vn) {
                    self.smallest(0, Size::B, true, vd, vn);
                }
                Ok(())
            }
            Inst::VAcross { op, esz, q, vd, vn } => self.across(op, esz, q, vd, vn),
            Inst::VPair {
                op: VPairOp::Addp,
                vd,
                vn,
                ..
            } => {
                let [t0, ..] = self.vector_scratch();
                let from = self.vector_operand(vn);
                self.fold(VPADDQ, from, t0, Size::D);
                self.vector_end(vd, Size::D, t0);
                Ok(())
            }
            _ => Err(Uncovered),
        }
    }

    fn arithmetic_of_two(&mut self, op: V3Op, esz: Size, lanes: Lanes, d: V, n: V, m: V) -> Done {
        use V3Op::*;
        match op {
            Add => self.commutative(of(PADD, esz), esz, lanes, [d, n, m]),
            Sub => self.ordered(of(PSUB, esz), esz, lanes, [d, n, m]),
            And => self.commutative(VPAND, esz, lanes, [d, n, m]),
            Eor => self.commutative(VPXOR, esz, lanes, [d, n, m]),
            Orr if n == m => self.move_lanes(lanes, d, n),
            Orr => self.commutative(VPOR, esz, lanes, [d, n, m]),
            Bic => self.ordered(VPANDN, esz, lanes, [d, m, n]),
            Smax => self.commutative(of(PMAXS, esz), esz, lanes, [d, n, m]),
            Umax => self.commutative(of(PMAXU, esz), esz, lanes, [d, n, m]),
            Smin => self.commutative(of(PMINS, esz), esz, lanes, [d, n, m]),
            Umin => self.commutative(of(PMINU, esz), esz, lanes, [d, n, m]),
            Orn => self.or_not(lanes, d, n, m),
            Bsl | Bit | Bif => self.select_bits(op, lanes, d, n, m),
            Cmeq | Cmgt | Cmge | Cmhs | Cmhi | Cmtst => {
                self.compare_lanes(op, esz, lanes, [d, n, m])
            }
            Sabd | Uabd | Saba | Uaba => {
                let [t0, t1, _] = self.vector_scratch();
                let clear = matches!(op, Sabd | Uabd) && self.is_clear_above(lanes, &[n, m]);
                let to = self.place_of(d, lanes, clear);
                let signed = matches!(op, Sabd | Saba);
                let (a, b) = self.vector_either(n, m, t0);
                let (min, max) = if signed {
                    (of(PMINS, esz), of(PMAXS, esz))
                } else {
                    (of(PMINU, esz), of(PMAXU, esz))
                };
                self.asm.vector(min, t1, a, b);
                self.asm.vector(max, t0, a, b);
                if matches!(op, Saba | Uaba) {
                    self.asm.vector(of(PSUB, esz), t0, t0, t1);
                    let sum = self.vector_operand(d);
                    self.asm.vector(of(PADD, esz), to, t0, sum);
                } else {
                    self.asm.vector(of(PSUB, esz), to, t0, t1);
                }
                self.finish_lanes(d, lanes, esz, to, clear);
            }
            Uhadd | Shadd | Urhadd | Srhadd | Uhsub | Shsub if esz == Size::S => {
                self.halve_words(op, lanes, d, n, m);
            }
            Uhadd | Shadd | Urhadd | Srhadd | Uhsub | Shsub => {
                self.halve(op, esz, lanes, [d, n, m]);
            }
            Addp => self.pairwise(PADD, esz, lanes, [d, n, m]),
            Smaxp => self.pairwise(PMAXS, esz, lanes, [d, n, m]),
            Umaxp => self.pairwise(PMAXU, esz, lanes, [d, n, m]),
            Sminp => {
                let [b, h, s] = PMINS;
                // There is no such instruction for D.
                self.pairwise([b, h, s, s], esz, lanes, [d, n, m]);
            }
            Uminp => self.pairwise(PMINU, esz, lanes, [d, n, m]),
            _ => return Err(Uncovered),
        }
        Ok(())
    }

    // ------------------------------------------------------------------ one host instruction

    /// `d = op(n, m)`, which is 0 where both are, and where their order is all the same.
    fn commutative(&mut self, op: Vop, esz: Size, lanes: Lanes, [d, n, m]: [V; 3]) {
        let [t0, ..] = self.vector_scratch();
        let (a, b) = self.vector_either(n, m, t0);
        self.last(op, esz, lanes, d, [n, m], (a, b));
    }

    /// `d = op(n, m)`, which is 0 where both are.
    fn ordered(&mut self, op: Vop, esz: Size, lanes: Lanes, [d, n, m]: [V; 3]) {
        let [t0, ..] = self.vector_scratch();
        let (a, b) = (self.vector_read(n, t0), self.vector_operand(m));
        self.last(op, esz, lanes, d, [n, m], (a, b));
    }

    /// The one instruction, and what is left to zero of its result.
    fn last(&mut self, op: Vop, esz: Size, lanes: Lanes, d: V, from: [V; 2], (a, b): (Xmm, Vm)) {
        let [t0, ..] = self.vector_scratch();
        let size = match lanes {
            Lanes::Full => Size::Q,
            Lanes::Low => Size::D,
            Lanes::One => esz,
        };
        // Zeros above both sources give zeros above the result.
        if from.iter().all(|&v| self.vector_is_low(v, size)) {
            let to = self.vector_dest(d, t0);
            self.asm.vector(op, to, a, b);
            return self.vector_write_low(d, size, to);
        }
        let to = self.vector_target(d, lanes, t0);
        self.asm.vector(op, to, a, b);
        self.vector_finish(d, lanes, esz, to);
    }

    // ------------------------------------------------------------------ logic

    fn move_lanes(&mut self, lanes: Lanes, d: V, n: V) {
        let [t0, ..] = self.vector_scratch();
        if lanes == Lanes::Full || self.vector_is_low(n, Size::D) {
            let size = if self.vector_is_low(n, Size::S) {
                Size::S
            } else if self.vector_is_low(n, Size::D) {
                Size::D
            } else {
                Size::Q
            };
            let to = self.vector_dest(d, t0);
            let from = self.vector_read(n, to);
            self.vector_write_low(d, size, from);
            return self.vector_is_copy(d, n);
        }
        let to = self.vector_dest(d, t0);
        let from = self.vector_operand(n);
        self.vector1(VMOVQ, to, from);
        self.vector_write_low(d, Size::D, to);
    }

    fn or_not(&mut self, lanes: Lanes, d: V, n: V, m: V) {
        let [t0, ..] = self.vector_scratch();
        let to = self.vector_target(d, lanes, t0);
        if self.avx512() {
            let (a, b) = (self.vector_read(n, t0), self.vector_operand(m));
            // a | !b, whatever `to` was. It is one of them, as the CPU waits for it.
            if Vm::Reg(to) != b {
                self.asm.vector_copy(to, a);
            }
            self.asm.vector_imm(VPTERNLOGQ, to, a, b, 0b1101_1101);
        } else {
            let b = self.vector_operand(m);
            self.asm.vector(VPCMPEQD, t0, t0, t0);
            self.asm.vector(VPXOR, t0, t0, b);
            let a = self.vector_operand(n);
            self.asm.vector(VPOR, to, t0, a);
        }
        self.vector_finish(d, lanes, Size::D, to);
    }

    /// BSL, BIT and BIF: each bit from one of two registers, as a third says.
    fn select_bits(&mut self, op: V3Op, lanes: Lanes, d: V, n: V, m: V) {
        let [t0, t1, _] = self.vector_scratch();
        let clear = self.is_clear_above(lanes, &[d, n, m]);
        let to = self.place_of(d, lanes, clear);
        if self.avx512() {
            // The table's index is d, n and m from its top.
            let table = match op {
                V3Op::Bsl => 0b1100_1010,
                V3Op::Bit => 0b1101_1000,
                _ => 0b1110_0100,
            };
            let (old, a) = (self.vector_read(d, t0), self.vector_read(n, t1));
            let b = self.vector_operand(m);
            self.asm.vector_copy(to, old);
            self.asm.vector_imm(VPTERNLOGQ, to, a, b, table);
            return self.finish_lanes(d, lanes, Size::D, to, clear);
        }
        // x ^ (x ^ y) & mask
        let (x, y, mask) = if op == V3Op::Bsl {
            (m, n, d)
        } else {
            (d, n, m)
        };
        let (a, b) = self.vector_either(x, y, t0);
        self.asm.vector(VPXOR, t0, a, b);
        if op == V3Op::Bif {
            let mask = self.vector_read(mask, t1);
            self.asm.vector(VPANDN, t0, mask, t0);
        } else {
            let mask = self.vector_operand(mask);
            self.asm.vector(VPAND, t0, t0, mask);
        }
        let x = self.vector_operand(x);
        self.asm.vector(VPXOR, to, t0, x);
        self.finish_lanes(d, lanes, Size::D, to, clear);
    }

    // ------------------------------------------------------------------ comparison

    /// AVX-512's comparison, for any relation. `to` = ones where it holds.
    fn compare_by_mask(&mut self, signed: bool, relation: u8, esz: Size, to: Xmm, a: Xmm, b: Vm) {
        let table = if signed {
            [VPCMPB, VPCMPW, VPCMPD, VPCMPQ]
        } else {
            [VPCMPUB, VPCMPUW, VPCMPUD, VPCMPUQ]
        };
        self.asm.vector_mask_imm(of(table, esz), a, b, relation);
        self.vector_from_mask(esz, to);
    }

    fn compare_lanes(&mut self, op: V3Op, esz: Size, lanes: Lanes, [d, n, m]: [V; 3]) {
        use V3Op::*;
        let [t0, t1, _] = self.vector_scratch();
        let clear = matches!(op, Cmgt | Cmhi | Cmtst) && self.is_clear_above(lanes, &[n, m]);
        let to = self.place_of(d, lanes, clear);
        let table = [VPTESTMB, VPTESTMW, VPTESTMD, VPTESTMQ];
        match op {
            Cmeq => {
                let (a, b) = self.vector_either(n, m, t0);
                self.vector_compare(PCMPEQ, esz, to, a, b);
            }
            Cmgt => {
                let (a, b) = (self.vector_read(n, t0), self.vector_operand(m));
                self.vector_compare(PCMPGT, esz, to, a, b);
            }
            Cmtst if self.avx512() => {
                let (a, b) = self.vector_either(n, m, t0);
                self.asm.vector_mask(of(table, esz), a, b);
                self.vector_from_mask(esz, to);
            }
            Cmtst => {
                let zero = self.asm.constant(0);
                let (mut a, b) = self.vector_either(n, m, t0);
                if n != m {
                    self.asm.vector(VPAND, t0, a, b);
                    a = t0;
                }
                self.vector_compare(PCMPEQ, esz, t0, a, zero);
                self.vector_flip(to, t0.into(), !0);
            }
            _ if self.avx512() => {
                let (a, b) = (self.vector_read(n, t0), self.vector_operand(m));
                let relation = if op == Cmhi { GREATER } else { NOT_LESS };
                self.compare_by_mask(op == Cmge, relation, esz, to, a, b);
            }
            Cmge | Cmhs if esz < Size::D => {
                // n is the larger one.
                let (a, b) = self.vector_either(n, m, t0);
                let larger = if op == Cmge { PMAXS } else { PMAXU };
                self.asm.vector(of(larger, esz), t0, a, b);
                let a = self.vector_operand(n);
                self.vector_compare(PCMPEQ, esz, to, t0, a);
            }
            Cmhi if esz < Size::D => {
                // n is not the smaller one.
                let (a, b) = self.vector_either(n, m, t0);
                self.asm.vector(of(PMINU, esz), t0, a, b);
                let a = self.vector_operand(n);
                self.vector_compare(PCMPEQ, esz, t0, t0, a);
                self.vector_flip(to, t0.into(), !0);
            }
            Cmge => {
                let (b, a) = (self.vector_read(m, t0), self.vector_operand(n));
                self.asm.vector(VPCMPGTQ, t0, b, a);
                self.vector_flip(to, t0.into(), !0);
            }
            _ => {
                // x86 compares signed numbers alone: move the range by half.
                let half = splat(esz, sign(esz));
                let (a, b) = (self.vector_operand(n), self.vector_operand(m));
                self.vector_flip(t0, a, half);
                self.vector_flip(t1, b, half);
                if op == Cmhi {
                    self.asm.vector(VPCMPGTQ, to, t0, t1);
                } else {
                    self.asm.vector(VPCMPGTQ, t0, t1, t0);
                    self.vector_flip(to, t0.into(), !0);
                }
            }
        }
        self.finish_mask(d, lanes, esz, to, clear);
    }

    /// Whether what is above these lanes is zero in all of them. Then zeros are above a result that is made of their bits or of how far they are apart,
    /// and above a comparison too, as zeros are neither larger nor smaller than each other and have no bit in common.
    fn is_clear_above(&self, lanes: Lanes, from: &[V]) -> bool {
        lanes == Lanes::Low && from.iter().all(|&v| self.vector_is_low(v, Size::D))
    }

    /// Where the last instruction may put its result. `clear`: it is zero above its lanes by itself.
    fn place_of(&self, d: V, lanes: Lanes, clear: bool) -> Xmm {
        let [t0, ..] = self.vector_scratch();
        if clear {
            self.vector_dest(d, t0)
        } else {
            self.vector_target(d, lanes, t0)
        }
    }

    /// Has the result, which is where [`Emitter::place_of`] says, in the register.
    fn finish_lanes(&mut self, d: V, lanes: Lanes, esz: Size, to: Xmm, clear: bool) {
        if clear {
            self.vector_write_low(d, Size::D, to);
        } else {
            self.vector_finish(d, lanes, esz, to);
        }
    }

    /// The end of a comparison, and of what asks behind it whether any of its lanes has ones, or all have: UMAXV or UMINV, which for
    /// other numbers is six instructions. So hash tables look for a free place, and strings for their end.
    fn finish_mask(&mut self, d: V, lanes: Lanes, esz: Size, to: Xmm, clear: bool) {
        self.finish_lanes(d, lanes, esz, to, clear);
        let Some(Inst::VAcross {
            op: op @ (VAcrossOp::Umaxv | VAcrossOp::Uminv),
            esz: of,
            q,
            vd,
            vn,
        }) = self.next()
        else {
            return;
        };
        // For the smallest of 16 bytes there may be something better: `search`.
        let is_search = op == VAcrossOp::Uminv && q && of == Size::B;
        if vn != d || q != (lanes == Lanes::Full) || lanes == Lanes::One || of > esz || is_search {
            return;
        }
        self.fuse();
        let any = op == VAcrossOp::Umaxv;
        let [t0, ..] = self.vector_scratch();
        let from = if q {
            let from = self.vector_operand(d);
            let op = if any { VPOR } else { VPAND };
            self.fold(op, from, t0, Size::D);
            t0
        } else {
            let from = self.vector_read(d, t0);
            if from.0 < 16 {
                from
            } else {
                // Of these a comparison goes by a mask, and since `d` is written, whoever is interrupted here may lose that.
                self.asm.vector_copy(t0, from);
                t0
            }
        };
        let none = self.asm.constant(if any { 0 } else { !0 });
        self.vector_compare(PCMPEQ, Size::D, t0, from, none);
        let result = self.asm.constant(ones(of).into());
        let to = self.vector_dest(vd, t0);
        self.asm
            .vector(if any { VPANDN } else { VPAND }, to, t0, result);
        self.vector_write_low(vd, of, to);
    }

    /// With zero.
    fn compare_zero(&mut self, op: V2Op, esz: Size, lanes: Lanes, d: V, n: V) {
        let [t0, ..] = self.vector_scratch();
        let clear = matches!(op, V2Op::Cmgt | V2Op::Cmlt) && self.is_clear_above(lanes, &[n]);
        let to = self.place_of(d, lanes, clear);
        match op {
            V2Op::Cmeq | V2Op::Cmgt => {
                let table = if op == V2Op::Cmeq { PCMPEQ } else { PCMPGT };
                let a = self.vector_read(n, t0);
                let zero = self.asm.constant(0);
                self.vector_compare(table, esz, to, a, zero);
            }
            V2Op::Cmge => {
                // Above -1.
                let a = self.vector_read(n, t0);
                let ones = self.asm.constant(!0);
                self.vector_compare(PCMPGT, esz, to, a, ones);
            }
            V2Op::Cmlt if matches!(esz, Size::H | Size::S) => {
                let a = self.vector_read(n, t0);
                self.vector_shift(of(PSRA, esz), to, a, esz.bits() as u8 - 1);
            }
            _ => {
                // Below 0, or below 1.
                let bound = u64::from(op == V2Op::Cmle);
                self.vector_set(t0, splat(esz, bound));
                let a = self.vector_operand(n);
                self.vector_compare(PCMPGT, esz, to, t0, a);
            }
        }
        self.finish_mask(d, lanes, esz, to, clear);
    }

    // ------------------------------------------------------------------ half of a sum

    /// For S: n + m is 2(n & m) + (n ^ m), or 2(n | m) - (n ^ m), and n - m is (n ^ m) - 2(!n & m).
    fn halve_words(&mut self, op: V3Op, lanes: Lanes, d: V, n: V, m: V) {
        use V3Op::*;
        let [t0, t1, _] = self.vector_scratch();
        let to = self.vector_target(d, lanes, t0);
        let signed = matches!(op, Shadd | Srhadd | Shsub);
        let (a, b) = self.vector_either(n, m, t0);
        self.asm.vector(VPXOR, t1, a, b);
        self.vector_shift(if signed { SRAD } else { SRLD }, t1, t1, 1);
        match op {
            Shsub | Uhsub => {
                let (a, b) = (self.vector_read(n, t0), self.vector_operand(m));
                self.asm.vector(VPANDN, t0, a, b);
                self.asm.vector(VPSUBD, to, t1, t0);
            }
            Srhadd | Urhadd => {
                self.asm.vector(VPOR, t0, a, b);
                self.asm.vector(VPSUBD, to, t0, t1);
            }
            _ => {
                self.asm.vector(VPAND, t0, a, b);
                self.asm.vector(VPADDD, to, t0, t1);
            }
        }
        self.vector_finish(d, lanes, Size::S, to);
    }

    /// For B and H. x86 has the unsigned average rounded up: right for URHADD, and for the others between
    /// operands and a result that are flipped so.
    fn halve(&mut self, op: V3Op, esz: Size, lanes: Lanes, [d, n, m]: [V; 3]) {
        use V3Op::*;
        let [t0, t1, _] = self.vector_scratch();
        let to = self.vector_target(d, lanes, t0);
        let average = if esz == Size::B { VPAVGB } else { VPAVGW };
        let half = splat(esz, sign(esz));
        let (flip_n, flip_m, flip_d) = match op {
            Urhadd => return self.commutative(average, esz, lanes, [d, n, m]),
            Srhadd => (half, half, half),
            Uhadd => (!0, !0, !0),
            Shadd => (!half, !half, !half),
            Uhsub => (0, !0, half),
            _ => (half, !half, half),
        };
        let a = if flip_n == 0 {
            self.vector_read(n, t0)
        } else {
            let a = self.vector_operand(n);
            self.vector_flip(t0, a, flip_n);
            t0
        };
        let b = self.vector_operand(m);
        self.vector_flip(t1, b, flip_m);
        self.asm.vector(average, t0, a, t1);
        self.vector_flip(to, t0.into(), flip_d);
        self.vector_finish(d, lanes, esz, to);
    }

    // ------------------------------------------------------------------ neighbours

    fn pairwise(&mut self, table: Sizes, esz: Size, lanes: Lanes, [d, n, m]: [V; 3]) {
        let [t0, t1, t2] = self.vector_scratch();
        let op = of(table, esz);
        let bytes = esz.bytes() as u8;
        let to = self.vector_dest(d, t0);
        let (a, b) = (self.vector_read(n, t0), self.vector_operand(m));
        if lanes != Lanes::Full {
            self.asm.vector(VPUNPCKLQDQ, t0, a, b);
            let every_other = |odd: u8| {
                shuffle(|i| {
                    if i < 8 {
                        (i / bytes * 2 + odd) * bytes + i % bytes
                    } else {
                        ZERO
                    }
                })
            };
            let mask = self.asm.constant(every_other(1));
            self.asm.vector(VPSHUFB, t1, t0, mask);
            let mask = self.asm.constant(every_other(0));
            self.asm.vector(VPSHUFB, t0, t0, mask);
            self.asm.vector(op, to, t0, t1);
            return self.vector_write_low(d, Size::D, to);
        }
        let mut odd = t1;
        match esz {
            Size::D => {
                self.asm.vector(VPUNPCKHQDQ, t1, a, b);
                self.asm.vector(VPUNPCKLQDQ, t0, a, b);
            }
            Size::S => {
                self.asm.vector_imm(VSHUFPS, t1, a, b, 0b1101_1101);
                self.asm.vector_imm(VSHUFPS, t0, a, b, 0b1000_1000);
            }
            _ => {
                // Even elements in the low half, odd ones in the high half.
                let mask = shuffle(|i| ((i & 7) / bytes * 2 + i / 8) * bytes + i % bytes);
                let mask = self.asm.constant(mask);
                self.asm.vector(VPSHUFB, t0, a, mask);
                if n == m {
                    self.vector1_imm(VPSHUFD, t1, t0, SWAP_HALVES);
                } else {
                    let b = self.vector_read(m, t1);
                    self.asm.vector(VPSHUFB, t1, b, mask);
                    self.asm.vector(VPUNPCKHQDQ, t2, t0, t1);
                    self.asm.vector(VPUNPCKLQDQ, t0, t0, t1);
                    odd = t2;
                }
            }
        }
        self.asm.vector(op, to, t0, odd);
        self.vector_write(d, to);
    }

    /// `to` = sums of neighbours, twice as wide.
    fn add_long_pairs(&mut self, signed: bool, esz: Size, n: V, to: Xmm) {
        let [t0, t1, _] = self.vector_scratch();
        // One of each pair, times 1.
        match (esz, signed) {
            (Size::B, false) => {
                let a = self.vector_read(n, t0);
                let one = self.asm.constant(splat(Size::B, 1));
                self.asm.vector(VPMADDUBSW, to, a, one);
            }
            (Size::B, true) => {
                self.vector_set(t0, splat(Size::B, 1));
                let a = self.vector_operand(n);
                self.asm.vector(VPMADDUBSW, to, t0, a);
            }
            (Size::H, true) => {
                let a = self.vector_read(n, t0);
                let one = self.asm.constant(splat(Size::H, 1));
                self.asm.vector(VPMADDWD, to, a, one);
            }
            (Size::S, true) => {
                let one = self.asm.constant(splat(Size::S, 1));
                let a = self.vector_operand(n);
                self.vector1_imm(VPSHUFD, t1, a, UPPER_WORDS);
                self.asm.vector(VPMULDQ, t1, t1, one);
                let a = self.vector_read(n, t0);
                self.asm.vector(VPMULDQ, t0, a, one);
                self.asm.vector(VPADDQ, to, t0, t1);
            }
            _ => {
                let wide = wider(esz);
                let a = self.vector_read(n, t0);
                self.vector_shift(of(PSRL, wide), t1, a, esz.bits() as u8);
                self.vector_keep(t0, a.into(), splat(wide, ones(esz)));
                self.asm.vector(of(PADD, wide), to, t0, t1);
            }
        }
    }

    // ------------------------------------------------------------------ a vector to one element

    /// The two D, or four S, of `from` to one, in the lowest element of `to`.
    fn fold(&mut self, op: Vop, from: Vm, to: Xmm, esz: Size) {
        let [_, t1, _] = self.vector_scratch();
        let from = match from {
            Vm::Reg(from) => from,
            from => {
                self.vector1(VMOVDQA, to, from);
                to
            }
        };
        self.vector1_imm(VPSHUFD, t1, from, SWAP_HALVES);
        self.asm.vector(op, to, from, t1);
        if esz == Size::S {
            self.vector1_imm(VPSHUFD, t1, to, UPPER_WORDS);
            self.asm.vector(op, to, to, t1);
        }
    }

    fn across(&mut self, op: VAcrossOp, esz: Size, q: bool, d: V, n: V) -> Done {
        use VAcrossOp::*;
        let [t0, t1, _] = self.vector_scratch();
        match op {
            Addv | Uaddlv | Saddlv if esz == Size::B => self.sum_bytes(op, q, d, n),
            Addv if esz == Size::S => {
                let from = self.vector_operand(n);
                self.fold(VPADDD, from, t0, Size::S);
                self.vector_end(d, Size::S, t0);
            }
            Addv | Uaddlv | Saddlv => {
                // From H to sums of S, from S to sums of D.
                self.add_long_pairs(op != Uaddlv, esz, n, t0);
                if esz == Size::S {
                    self.fold(VPADDQ, t0.into(), t0, Size::D);
                    self.vector_end(d, Size::D, t0);
                    return Ok(());
                }
                if q {
                    self.fold(VPADDD, t0.into(), t0, Size::S);
                } else {
                    self.vector1_imm(VPSHUFD, t1, t0, UPPER_WORDS);
                    self.asm.vector(VPADDD, t0, t0, t1);
                }
                let size = if op == Addv { Size::H } else { Size::S };
                self.vector_finish(d, Lanes::One, size, t0);
            }
            Smaxv | Umaxv | Sminv | Uminv => {
                let signed = matches!(op, Smaxv | Sminv);
                let max = matches!(op, Smaxv | Umaxv);
                if esz == Size::S {
                    let op = match (signed, max) {
                        (true, true) => VPMAXSD,
                        (true, false) => VPMINSD,
                        (false, true) => VPMAXUD,
                        (false, false) => VPMINUD,
                    };
                    let from = self.vector_operand(n);
                    self.fold(op, from, t0, Size::S);
                    self.vector_end(d, Size::S, t0);
                } else {
                    let flip = match (signed, max) {
                        (false, false) => 0,
                        (false, true) => ones(esz),
                        (true, false) => sign(esz),
                        (true, true) => ones(esz) >> 1,
                    };
                    self.smallest(flip, esz, q, d, n);
                }
            }
            _ => return Err(Uncovered),
        }
        Ok(())
    }

    fn sum_bytes(&mut self, op: VAcrossOp, q: bool, d: V, n: V) {
        let [t0, t1, _] = self.vector_scratch();
        let signed = op == VAcrossOp::Saddlv;
        let zero = self.asm.constant(0);
        let mut from = t0;
        if signed {
            let n = self.vector_operand(n);
            self.vector_flip(t0, n, splat(Size::B, 0x80));
        } else {
            from = self.vector_read(n, t0);
        }
        self.asm.vector(VPSADBW, t0, from, zero);
        if q {
            self.vector1_imm(VPSHUFD, t1, t0, SWAP_HALVES);
            self.asm.vector(VPADDD, t0, t0, t1);
        }
        if signed {
            // Each byte had 128 more.
            let more = self.asm.constant(if q { 16 * 128 } else { 8 * 128 });
            self.asm.vector(VPSUBW, t0, t0, more);
        }
        if op == VAcrossOp::Addv {
            self.vector_finish(d, Lanes::One, Size::B, t0);
        } else {
            // The sum's upper half is that of the other eight bytes.
            self.vector_end(d, Size::D, t0);
            self.vector_is_now(d, Size::S);
        }
    }

    /// The smallest of the elements, B or H, between two flips. One host instruction finds the smallest of
    /// eight unsigned H.
    pub(crate) fn smallest(&mut self, flip: u64, esz: Size, q: bool, d: V, n: V) {
        let [t0, t1, _] = self.vector_scratch();
        let mut from = self.vector_operand(n);
        if !q {
            // The low half twice: so nothing else takes part.
            self.vector1_imm(VPSHUFD, t0, from, 0b01_00_01_00);
            from = t0.into();
        }
        if flip != 0 {
            self.vector_flip(t0, from, splat(esz, flip));
            from = t0.into();
        }
        if esz == Size::B {
            let from = match from {
                Vm::Reg(from) => from,
                from => {
                    self.vector1(VMOVDQA, t0, from);
                    t0
                }
            };
            self.vector_shift(SRLW, t1, from, 8);
            self.asm.vector(VPMINUB, t0, t1, from);
        } else if let Vm::Reg(high @ Xmm(16..)) = from {
            // The next instruction has no form for it.
            self.asm.vector_copy(t0, high);
        }
        let from = if esz == Size::B || matches!(from, Vm::Reg(Xmm(16..))) {
            t0.into()
        } else {
            from
        };
        self.vector1(VPHMINPOSUW, t0, from);
        let to = self.vector_dest(d, t0);
        let mask = covered(Lanes::One, esz);
        if flip == ones(esz) {
            let mask = self.asm.constant(mask);
            self.asm.vector(VPANDN, to, t0, mask);
        } else {
            self.vector_keep(to, t0.into(), mask);
            if flip != 0 {
                self.vector_flip(to, to.into(), flip.into());
            }
        }
        self.vector_write_low(d, esz, to);
    }

    // ------------------------------------------------------------------ one source

    fn arithmetic_of_one(&mut self, op: V2Op, esz: Size, lanes: Lanes, d: V, n: V) -> Done {
        use V2Op::*;
        let [t0, t1, _] = self.vector_scratch();
        let to = self.vector_target(d, lanes, t0);
        let mut size = esz;
        match op {
            Cmeq | Cmgt | Cmge | Cmlt | Cmle => {
                self.compare_zero(op, esz, lanes, d, n);
                return Ok(());
            }
            Not => {
                let from = self.vector_operand(n);
                // VPTERNLOG would do it alone, but waits for what was in the register before.
                self.vector_flip(to, from, !0);
            }
            Neg => {
                self.vector_set(t0, 0);
                let from = self.vector_operand(n);
                self.asm.vector(of(PSUB, esz), to, t0, from);
            }
            Abs if esz == Size::D && !self.avx512() => {
                let from = self.vector_operand(n);
                self.vector_set(t0, 0);
                self.asm.vector(VPCMPGTQ, t0, t0, from);
                self.asm.vector(VPXOR, t1, t0, from);
                self.asm.vector(VPSUBQ, to, t1, t0);
            }
            Abs => {
                let from = self.vector_operand(n);
                self.vector1(of(PABS, esz), to, from);
            }
            Cnt if self.avx512() => {
                let from = self.vector_operand(n);
                self.vector1(VPOPCNTB, to, from);
            }
            Cnt => {
                let from = self.vector_read(n, t0);
                let count = |nibble: u8| nibble.count_ones() as u8;
                self.nibbles(from, count, count, false);
                self.asm.vector(VPADDB, to, t0, t1);
            }
            Rbit if self.plan.features.has(state::Features::GFNI) => {
                // A matrix of bits: from the lowest row on, which has the highest byte, row `i` picks
                // the source's bit 7 - i.
                let mirror = self.asm.constant(splat(Size::D, 0x8040_2010_0804_0201));
                let from = self.vector_read(n, t0);
                self.asm.vector_imm(VGF2P8AFFINEQB, to, from, mirror, 0);
            }
            Rbit => {
                let from = self.vector_read(n, t0);
                let low = |nibble: u8| nibble.reverse_bits();
                self.nibbles(from, low, |nibble| nibble.reverse_bits() >> 4, false);
                self.asm.vector(VPOR, to, t0, t1);
            }
            Clz => {
                let from = self.vector_read(n, t0);
                self.leading_zeros(esz, lanes, from, to);
            }
            Cls => {
                // As many leading zeros has n ^ 2n, with the lowest bit set.
                let from = self.vector_read(n, t0);
                self.asm.vector(of(PADD, esz), t1, from, from);
                self.asm.vector(VPXOR, t0, from, t1);
                let one = self.asm.constant(splat(esz, 1));
                self.asm.vector(VPOR, t0, t0, one);
                self.leading_zeros(esz, lanes, t0, to);
            }
            Saddlp | Uaddlp => {
                size = wider(esz);
                self.add_long_pairs(op == Saddlp, esz, n, to);
            }
            Sadalp | Uadalp => {
                size = wider(esz);
                self.add_long_pairs(op == Sadalp, esz, n, t0);
                let sum = self.vector_operand(d);
                self.asm.vector(of(PADD, size), to, t0, sum);
            }
            _ => return Err(Uncovered),
        }
        self.vector_finish(d, lanes, size, to);
        Ok(())
    }

    /// What two tables say of each byte's low nibble (t0) and high nibble (t1). `bare`: the first says 0
    /// for bytes from 0x80 on.
    fn nibbles(&mut self, from: Xmm, low: impl Fn(u8) -> u8, high: impl Fn(u8) -> u8, bare: bool) {
        let [t0, t1, t2] = self.vector_scratch();
        let nibble = splat(Size::B, 0x0f);
        self.vector_shift(SRLW, t1, from, 4);
        self.vector_keep(t1, t1.into(), nibble);
        let mut index = from;
        if !bare {
            self.vector_keep(t0, from.into(), nibble);
            index = t0;
        }
        let (low, high) = (shuffle(low), shuffle(high));
        self.vector_set(t2, low);
        self.asm.vector(VPSHUFB, t0, t2, index);
        if low != high {
            self.vector_set(t2, high);
        }
        self.asm.vector(VPSHUFB, t1, t2, t1);
    }

    fn leading_zeros(&mut self, esz: Size, lanes: Lanes, from: Xmm, to: Xmm) {
        let [t0, t1, _] = self.vector_scratch();
        let q = lanes == Lanes::Full;
        let words = |value: u64| splat(Size::S, value);
        match esz {
            Size::B => {
                let zeros = |nibble: u8, less: u8| match nibble {
                    0 => 8,
                    _ => nibble.leading_zeros() as u8 - less,
                };
                self.nibbles(from, |low| zeros(low, 0), |high| zeros(high, 4), true);
                self.asm.vector(VPMINUB, to, t0, t1);
            }
            Size::S if self.avx512() => self.vector1(VPLZCNTD, to, from),
            Size::H if self.avx512() => {
                self.vector1(VPMOVZXWD.wide_if(q), t0, from);
                self.vector1(VPLZCNTD.wide_if(q), t0, t0);
                let sixteen = self.asm.constant_twice(words(16));
                self.asm.vector(VPSUBD.wide_if(q), t0, t0, sixteen);
                self.asm.vector_into(VPMOVDW.wide_if(q), to, t0, None);
            }
            // The exponent of the element as a float. The conversions are exact, so they raise nothing.
            Size::H => {
                self.vector1(VPMOVZXWD.wide_if(q), t0, from);
                self.vector1(VCVTDQ2PS.wide_if(q), t0, t0);
                self.vector_shift(SRLD.wide_if(q), t0, t0, 23);
                if q {
                    self.asm.vector_into(VEXTRACTI128, t1, t0, Some(1));
                }
                self.asm.vector(VPACKUSDW, t0, t0, t1);
                self.vector_set(t1, splat(Size::H, 142));
                self.asm.vector(VPSUBUSW, t0, t1, t0);
                let most = self.asm.constant(splat(Size::H, 16));
                self.asm.vector(VPMINUW, to, t0, most);
            }
            _ => {
                // More bits than a float holds would round: where the high half is not zero, the low half
                // goes.
                self.vector_shift(SRLD, t1, from, 16);
                let zero = self.asm.constant(0);
                self.asm.vector(VPCMPEQD, t1, t1, zero);
                let high = self.asm.constant(words(0xffff_0000));
                self.asm.vector(VPOR, t1, t1, high);
                self.asm.vector(VPAND, t0, t1, from);
                self.vector1(VCVTDQ2PS, t0, t0);
                self.vector_shift(SRLD, t0, t0, 23);
                self.vector_set(t1, words(158));
                self.asm.vector(VPSUBUSW, t0, t1, t0);
                let most = self.asm.constant(words(32));
                self.asm.vector(VPMINSW, to, t0, most);
            }
        }
    }
}
