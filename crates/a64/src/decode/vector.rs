//! Advanced SIMD, vector and scalar forms, and the cryptographic instructions.

use super::fp::constant;
use super::{bit, bits, byte, reg, vreg};
use crate::inst::{
    Crypto2Op, Crypto3Op, Crypto4Op, Inst, Lanes, Size, Sm3ttOp, V, V2Op, V3LongOp, V3Op,
    VAcrossOp, VImmOp, VNarrowOp, VPairOp, VShiftNarrowOp, VShiftOp,
};

pub(super) fn decode(w: u32) -> Option<Inst> {
    if w >> 24 == 0xce {
        return crypto(w);
    }
    if bit(w, 31) {
        return None;
    }
    let scalar = bit(w, 28);
    if scalar && !bit(w, 30) {
        return None;
    }
    let lanes = match (scalar, bit(w, 30)) {
        (true, _) => Lanes::One,
        (_, false) => Lanes::Low,
        (_, true) => Lanes::Full,
    };
    if bit(w, 24) {
        return match (bit(w, 10), bit(w, 23), bits(w, 22, 19)) {
            (false, ..) => by_element(w, lanes),
            (true, true, _) => None,
            (true, false, 0) if !scalar => modified_immediate(w),
            (true, false, 0) => None,
            (true, false, _) => shift_immediate(w, lanes),
        };
    }
    if bit(w, 21) {
        return match (bit(w, 11), bit(w, 10)) {
            (_, true) => three_same(w, lanes),
            (false, _) => three_different(w, lanes),
            _ => match bits(w, 20, 17) {
                0b0000 => two_registers(w, lanes),
                0b0100 => hash_two(w, scalar),
                0b1000 if scalar => pairwise(w),
                0b1000 => across(w),
                0b1100 => two_registers_half(w, lanes),
                _ => None,
            },
        };
    }
    match (bit(w, 15), bit(w, 10)) {
        (true, true) => three_same_extra(w, lanes),
        (false, true) if bits(w, 23, 22) == 0 => copy(w, lanes),
        (false, true) if bit(w, 22) && bit(w, 14) as u32 == 0 => three_same_half(w, lanes),
        (false, false) if scalar => hash_three(w),
        (false, false) if !bit(w, 29) => permute(w, lanes),
        (false, false) if bits(w, 23, 22) == 0 => {
            let (q, idx) = (bit(w, 30), byte(w, 14, 11));
            let ext = Inst::VExt {
                q,
                vd: vreg(w, 0),
                vn: vreg(w, 5),
                vm: vreg(w, 16),
                idx,
            };
            (q || idx < 8).then_some(ext)
        }
        _ => None,
    }
}

/// Which element sizes an operation has, as bits: B 1, H 2, S 4, D 8. A vector of D elements is
/// reserved in its 64-bit form throughout.
type Sizes = u8;
const NONE: Sizes = 0;
const B: Sizes = 1;
const BH: Sizes = 3;
const HS: Sizes = 6;
const BHS: Sizes = 7;
const D: Sizes = 8;
const SD: Sizes = 12;
const ALL: Sizes = 15;

/// Whether `esz` is among `vector` or, for the scalar form, `scalar`.
#[inline(always)]
fn has(esz: Size, lanes: Lanes, vector: Sizes, scalar: Sizes) -> bool {
    let sizes = match lanes {
        Lanes::One => scalar,
        Lanes::Low => vector & !D,
        Lanes::Full => vector,
    };
    sizes >> esz.log2() & 1 != 0
}

/// An operation, the sizes of its vector form and those of its scalar form.
type Row<T> = Option<(T, Sizes, Sizes)>;

/// The integer half of "three same", by opcode and U.
static THREE_SAME: [[Row<V3Op>; 2]; 24] = {
    use V3Op::*;
    [
        [Some((Shadd, BHS, NONE)), Some((Uhadd, BHS, NONE))],
        [Some((Sqadd, ALL, ALL)), Some((Uqadd, ALL, ALL))],
        [Some((Srhadd, BHS, NONE)), Some((Urhadd, BHS, NONE))],
        [None, None], // the logical operations
        [Some((Shsub, BHS, NONE)), Some((Uhsub, BHS, NONE))],
        [Some((Sqsub, ALL, ALL)), Some((Uqsub, ALL, ALL))],
        [Some((Cmgt, ALL, D)), Some((Cmhi, ALL, D))],
        [Some((Cmge, ALL, D)), Some((Cmhs, ALL, D))],
        [Some((Sshl, ALL, D)), Some((Ushl, ALL, D))],
        [Some((Sqshl, ALL, ALL)), Some((Uqshl, ALL, ALL))],
        [Some((Srshl, ALL, D)), Some((Urshl, ALL, D))],
        [Some((Sqrshl, ALL, ALL)), Some((Uqrshl, ALL, ALL))],
        [Some((Smax, BHS, NONE)), Some((Umax, BHS, NONE))],
        [Some((Smin, BHS, NONE)), Some((Umin, BHS, NONE))],
        [Some((Sabd, BHS, NONE)), Some((Uabd, BHS, NONE))],
        [Some((Saba, BHS, NONE)), Some((Uaba, BHS, NONE))],
        [Some((Add, ALL, D)), Some((Sub, ALL, D))],
        [Some((Cmtst, ALL, D)), Some((Cmeq, ALL, D))],
        [Some((Mla, BHS, NONE)), Some((Mls, BHS, NONE))],
        [Some((Mul, BHS, NONE)), Some((Pmul, B, NONE))],
        [Some((Smaxp, BHS, NONE)), Some((Umaxp, BHS, NONE))],
        [Some((Sminp, BHS, NONE)), Some((Uminp, BHS, NONE))],
        [Some((Sqdmulh, HS, HS)), Some((Sqrdmulh, HS, HS))],
        [Some((Addp, ALL, NONE)), None],
    ]
};

/// The FP half, by U, the size's upper bit and the opcode's low three; true where there is a scalar
/// form.
static THREE_SAME_FP: [[Option<(V3Op, bool)>; 8]; 4] = {
    use V3Op::*;
    let (v, s) = (false, true);
    [
        [
            Some((Fmaxnm, v)),
            Some((Fmla, v)),
            Some((Fadd, v)),
            Some((Fmulx, s)),
            Some((Fcmeq, s)),
            None,
            Some((Fmax, v)),
            Some((Frecps, s)),
        ],
        [
            Some((Fminnm, v)),
            Some((Fmls, v)),
            Some((Fsub, v)),
            None,
            None,
            None,
            Some((Fmin, v)),
            Some((Frsqrts, s)),
        ],
        [
            Some((Fmaxnmp, v)),
            None,
            Some((Faddp, v)),
            Some((Fmul, v)),
            Some((Fcmge, s)),
            Some((Facge, s)),
            Some((Fmaxp, v)),
            Some((Fdiv, v)),
        ],
        [
            Some((Fminnmp, v)),
            None,
            Some((Fabd, s)),
            None,
            Some((Fcmgt, s)),
            Some((Facgt, s)),
            Some((Fminp, v)),
            None,
        ],
    ]
};

fn three_same_fp(w: u32, lanes: Lanes) -> Option<V3Op> {
    let row = bits(w, 29, 29) << 1 | bits(w, 23, 23);
    let (op, scalar) = THREE_SAME_FP[row as usize][bits(w, 13, 11) as usize]?;
    (scalar || lanes != Lanes::One).then_some(op)
}

fn three_same(w: u32, lanes: Lanes) -> Option<Inst> {
    let (vd, vn, vm) = (vreg(w, 0), vreg(w, 5), vreg(w, 16));
    let (opcode, u, size) = (bits(w, 15, 11), bits(w, 29, 29), bits(w, 23, 22));
    let (op, esz) = match opcode {
        3 => {
            use V3Op::*;
            if lanes == Lanes::One {
                return None;
            }
            (
                [And, Bic, Orr, Orn, Eor, Bsl, Bit, Bif][(u << 2 | size) as usize],
                Size::B,
            )
        }
        0..24 => {
            let (op, vector, scalar) = THREE_SAME[opcode as usize][u as usize]?;
            let esz = Size::of(size);
            if !has(esz, lanes, vector, scalar) {
                return None;
            }
            (op, esz)
        }
        _ => match (opcode, u, size) {
            // The widening multiplies, from H to S; no scalar form.
            (0b11101, 0, 0 | 2) | (0b11001, 1, 0 | 2) if lanes != Lanes::One => {
                use V3Op::*;
                (
                    [Fmlal, Fmlsl, Fmlal2, Fmlsl2][(u << 1 | size >> 1) as usize],
                    Size::S,
                )
            }
            _ => {
                let op = three_same_fp(w, lanes)?;
                let esz = Size::of(2 + (size & 1));
                if !has(esz, lanes, SD, SD) {
                    return None;
                }
                (op, esz)
            }
        },
    };
    Some(Inst::V3 {
        op,
        esz,
        lanes,
        vd,
        vn,
        vm,
    })
}

fn three_same_half(w: u32, lanes: Lanes) -> Option<Inst> {
    let op = three_same_fp(w, lanes)?;
    Some(Inst::V3 {
        op,
        esz: Size::H,
        lanes,
        vd: vreg(w, 0),
        vn: vreg(w, 5),
        vm: vreg(w, 16),
    })
}

/// The dot products, matrix multiplies, complex arithmetic and SQRDMLAH.
fn three_same_extra(w: u32, lanes: Lanes) -> Option<Inst> {
    let (vd, vn, vm) = (vreg(w, 0), vreg(w, 5), vreg(w, 16));
    let (q, u, opcode, size) = (
        bit(w, 30),
        bit(w, 29),
        bits(w, 14, 11),
        Size::of(bits(w, 23, 22)),
    );
    if u && opcode < 2 {
        let op = if opcode == 0 {
            V3Op::Sqrdmlah
        } else {
            V3Op::Sqrdmlsh
        };
        let inst = Inst::V3 {
            op,
            esz: size,
            lanes,
            vd,
            vn,
            vm,
        };
        return has(size, lanes, HS, HS).then_some(inst);
    }
    if lanes == Lanes::One {
        return None;
    }
    let op = match (opcode, u, size) {
        (0b1000..=0b1011, true, _) if has(size, lanes, 14, NONE) => {
            return Some(Inst::Fcmla {
                rot: byte(w, 12, 11),
                esz: size,
                q,
                vd,
                vn,
                vm,
            });
        }
        (0b1100 | 0b1110, true, _) if has(size, lanes, 14, NONE) => {
            let rot = byte(w, 12, 12) * 2 + 1;
            return Some(Inst::Fcadd {
                rot,
                esz: size,
                q,
                vd,
                vn,
                vm,
            });
        }
        (0b0010, false, Size::S) => V3Op::Sdot,
        (0b0010, true, Size::S) => V3Op::Udot,
        (0b0011, false, Size::S) => V3Op::Usdot,
        (0b0100, false, Size::S) if q => V3Op::Smmla,
        (0b0100, true, Size::S) if q => V3Op::Ummla,
        (0b0101, false, Size::S) if q => V3Op::Usmmla,
        (0b1101, true, Size::H) if q => V3Op::Bfmmla,
        (0b1111, true, Size::H) => V3Op::Bfdot,
        (0b1111, true, Size::D) => return Some(bfmlal(q, vd, vn, vm, None)),
        _ => return None,
    };
    Some(Inst::V3 {
        op,
        esz: Size::S,
        lanes,
        vd,
        vn,
        vm,
    })
}

/// BFMLALB and BFMLALT, whose Q bit picks the even or the odd elements of a whole vector.
fn bfmlal(odd: bool, vd: V, vn: V, vm: V, idx: Option<u8>) -> Inst {
    let op = if odd { V3Op::Bfmlalt } else { V3Op::Bfmlalb };
    let (esz, lanes) = (Size::S, Lanes::Full);
    match idx {
        Some(idx) => Inst::VElem {
            op,
            esz,
            lanes,
            vd,
            vn,
            vm,
            idx,
        },
        None => Inst::V3 {
            op,
            esz,
            lanes,
            vd,
            vn,
            vm,
        },
    }
}

fn three_different(w: u32, lanes: Lanes) -> Option<Inst> {
    static OPS: [[Row<V3LongOp>; 2]; 16] = {
        use V3LongOp::*;
        [
            [Some((Saddl, BHS, NONE)), Some((Uaddl, BHS, NONE))],
            [Some((Saddw, BHS, NONE)), Some((Uaddw, BHS, NONE))],
            [Some((Ssubl, BHS, NONE)), Some((Usubl, BHS, NONE))],
            [Some((Ssubw, BHS, NONE)), Some((Usubw, BHS, NONE))],
            [Some((Addhn, BHS, NONE)), Some((Raddhn, BHS, NONE))],
            [Some((Sabal, BHS, NONE)), Some((Uabal, BHS, NONE))],
            [Some((Subhn, BHS, NONE)), Some((Rsubhn, BHS, NONE))],
            [Some((Sabdl, BHS, NONE)), Some((Uabdl, BHS, NONE))],
            [Some((Smlal, BHS, NONE)), Some((Umlal, BHS, NONE))],
            [Some((Sqdmlal, HS, HS)), None],
            [Some((Smlsl, BHS, NONE)), Some((Umlsl, BHS, NONE))],
            [Some((Sqdmlsl, HS, HS)), None],
            [Some((Smull, BHS, NONE)), Some((Umull, BHS, NONE))],
            [Some((Sqdmull, HS, HS)), None],
            [Some((Pmull, B | D, NONE)), None],
            [None, None],
        ]
    };
    let esz = Size::of(bits(w, 23, 22));
    let (op, vector, scalar) = OPS[bits(w, 15, 12) as usize][bits(w, 29, 29) as usize]?;
    // PMULL takes D elements from the lower half too.
    if !has(esz, lanes, vector, scalar) && !(op == V3LongOp::Pmull && esz == Size::D) {
        return None;
    }
    if lanes == Lanes::One && scalar == NONE {
        return None;
    }
    Some(Inst::V3Long {
        op,
        esz,
        lanes,
        vd: vreg(w, 0),
        vn: vreg(w, 5),
        vm: vreg(w, 16),
    })
}

/// The FP operations of "two registers" and their half-precision copies, by the size's upper bit,
/// the opcode from 12 on and U.
fn two_registers_fp(high: bool, opcode: u32, u: bool, scalar: bool) -> Option<V2Op> {
    use V2Op::*;
    let (op, has_scalar) = match (high, opcode, u) {
        (false, 0x18, false) => (Frintn, false),
        (false, 0x18, true) => (Frinta, false),
        (false, 0x19, false) => (Frintm, false),
        (false, 0x19, true) => (Frintx, false),
        (false, 0x1a, false) => (Fcvtns, true),
        (false, 0x1a, true) => (Fcvtnu, true),
        (false, 0x1b, false) => (Fcvtms, true),
        (false, 0x1b, true) => (Fcvtmu, true),
        (false, 0x1c, false) => (Fcvtas, true),
        (false, 0x1c, true) => (Fcvtau, true),
        (false, 0x1d, false) => (Scvtf, true),
        (false, 0x1d, true) => (Ucvtf, true),
        (true, 0x0c, false) => (Fcmgt, true),
        (true, 0x0c, true) => (Fcmge, true),
        (true, 0x0d, false) => (Fcmeq, true),
        (true, 0x0d, true) => (Fcmle, true),
        (true, 0x0e, false) => (Fcmlt, true),
        (true, 0x0f, false) => (Fabs, false),
        (true, 0x0f, true) => (Fneg, false),
        (true, 0x18, false) => (Frintp, false),
        (true, 0x19, false) => (Frintz, false),
        (true, 0x19, true) => (Frinti, false),
        (true, 0x1a, false) => (Fcvtps, true),
        (true, 0x1a, true) => (Fcvtpu, true),
        (true, 0x1b, false) => (Fcvtzs, true),
        (true, 0x1b, true) => (Fcvtzu, true),
        (true, 0x1d, false) => (Frecpe, true),
        (true, 0x1d, true) => (Frsqrte, true),
        (true, 0x1f, false) => return scalar.then_some(Frecpx),
        (true, 0x1f, true) => (Fsqrt, false),
        _ => return None,
    };
    (has_scalar || !scalar).then_some(op)
}

fn two_registers_half(w: u32, lanes: Lanes) -> Option<Inst> {
    if !bit(w, 22) {
        return None;
    }
    let scalar = lanes == Lanes::One;
    let op = two_registers_fp(bit(w, 23), bits(w, 16, 12), bit(w, 29), scalar)?;
    Some(Inst::V2 {
        op,
        esz: Size::H,
        lanes,
        vd: vreg(w, 0),
        vn: vreg(w, 5),
    })
}

fn two_registers(w: u32, lanes: Lanes) -> Option<Inst> {
    use V2Op::*;
    let (vd, vn, q, u) = (vreg(w, 0), vreg(w, 5), bit(w, 30), bit(w, 29));
    let (opcode, size) = (bits(w, 16, 12), bits(w, 23, 22));
    let esz = Size::of(size);
    let vector = lanes != Lanes::One;
    let pick = |signed, unsigned| if u { unsigned } else { signed };
    let narrow = |op, sizes, scalar| {
        has(esz, lanes, sizes, scalar).then_some(Inst::VNarrow {
            op,
            esz,
            lanes,
            vd,
            vn,
        })
    };
    let (op, sizes, scalar) = match opcode {
        0x00 => (pick(Rev64, Rev32), if u { BH } else { BHS }, NONE),
        0x01 if !u => (Rev16, B, NONE),
        0x02 => (pick(Saddlp, Uaddlp), BHS, NONE),
        0x03 => (pick(Suqadd, Usqadd), ALL, ALL),
        0x04 => (pick(Cls, Clz), BHS, NONE),
        0x05 if !u => (Cnt, B, NONE),
        0x05 if vector && size < 2 => {
            let op = if size == 0 { Not } else { Rbit };
            return Some(Inst::V2 {
                op,
                esz: Size::B,
                lanes,
                vd,
                vn,
            });
        }
        0x06 => (pick(Sadalp, Uadalp), BHS, NONE),
        0x07 => (pick(Sqabs, Sqneg), ALL, ALL),
        0x08 => (pick(Cmgt, Cmge), ALL, D),
        0x09 => (pick(Cmeq, Cmle), ALL, D),
        0x0a if !u => (Cmlt, ALL, D),
        0x0b => (pick(Abs, Neg), ALL, D),
        0x12 if !u => return narrow(VNarrowOp::Xtn, BHS, NONE),
        0x12 => return narrow(VNarrowOp::Sqxtun, BHS, BHS),
        0x13 if u && has(esz, lanes, BHS, NONE) => return Some(Inst::Shll { esz, q, vd, vn }),
        0x14 if !u => return narrow(VNarrowOp::Sqxtn, BHS, BHS),
        0x14 => return narrow(VNarrowOp::Uqxtn, BHS, BHS),
        0x16 => {
            let (op, esz) = match (u, size) {
                (false, 0) if vector => (VNarrowOp::Fcvtn, Size::H),
                (false, 1) if vector => (VNarrowOp::Fcvtn, Size::S),
                (false, 2) if vector => (VNarrowOp::Bfcvtn, Size::H),
                (true, 1) => (VNarrowOp::Fcvtxn, Size::S),
                _ => return None,
            };
            return Some(Inst::VNarrow {
                op,
                esz,
                lanes,
                vd,
                vn,
            });
        }
        0x17 if !u && vector && size < 2 => {
            return Some(Inst::Fcvtl {
                esz: Size::of(size + 1),
                q,
                vd,
                vn,
            });
        }
        _ => {
            let esz = Size::of(2 + (size & 1));
            let op = match (size >> 1, opcode, u) {
                (0, 0x1e, false) if vector => Frint32z,
                (0, 0x1e, true) if vector => Frint32x,
                (0, 0x1f, false) if vector => Frint64z,
                (0, 0x1f, true) if vector => Frint64x,
                (1, 0x1c, _) if vector && esz == Size::S => pick(Urecpe, Ursqrte),
                (high, ..) => two_registers_fp(high != 0, opcode, u, !vector)?,
            };
            return has(esz, lanes, SD, SD).then_some(Inst::V2 {
                op,
                esz,
                lanes,
                vd,
                vn,
            });
        }
    };
    has(esz, lanes, sizes, scalar).then_some(Inst::V2 {
        op,
        esz,
        lanes,
        vd,
        vn,
    })
}

fn across(w: u32) -> Option<Inst> {
    use VAcrossOp::*;
    let (vd, vn, q, u, size) = (
        vreg(w, 0),
        vreg(w, 5),
        bit(w, 30),
        bit(w, 29),
        bits(w, 23, 22),
    );
    let high = size & 2 != 0;
    let pick = |a, b| if u { b } else { a };
    let op = match bits(w, 16, 12) {
        0x03 => pick(Saddlv, Uaddlv),
        0x0a => pick(Smaxv, Umaxv),
        0x1a => pick(Sminv, Uminv),
        0x1b if !u => Addv,
        opcode @ (0x0c | 0x0f) => {
            let op = match (opcode, high) {
                (0x0c, false) => Fmaxnmv,
                (0x0c, true) => Fminnmv,
                (_, false) => Fmaxv,
                (_, true) => Fminv,
            };
            let esz = if u { Size::S } else { Size::H };
            let allocated = size & 1 == 0 && (q || !u);
            return allocated.then_some(Inst::VAcross { op, esz, q, vd, vn });
        }
        _ => return None,
    };
    let allocated = size < 2 || size == 2 && q;
    allocated.then_some(Inst::VAcross {
        op,
        esz: Size::of(size),
        q,
        vd,
        vn,
    })
}

fn pairwise(w: u32) -> Option<Inst> {
    use VPairOp::*;
    let (vd, vn, u, size) = (vreg(w, 0), vreg(w, 5), bit(w, 29), bits(w, 23, 22));
    let op = match (bits(w, 16, 12), size >> 1) {
        (0x1b, _) => {
            let addp = Inst::VPair {
                op: Addp,
                esz: Size::D,
                vd,
                vn,
            };
            return (!u && size == 3).then_some(addp);
        }
        (0x0c, 0) => Fmaxnmp,
        (0x0c, _) => Fminnmp,
        (0x0d, 0) => Faddp,
        (0x0f, 0) => Fmaxp,
        (0x0f, _) => Fminp,
        _ => return None,
    };
    let esz = match (u, size & 1) {
        (true, s) => Size::of(2 + s),
        (false, 0) => Size::H,
        _ => return None,
    };
    Some(Inst::VPair { op, esz, vd, vn })
}

fn copy(w: u32, lanes: Lanes) -> Option<Inst> {
    let (vd, vn, rn, q) = (vreg(w, 0), vreg(w, 5), reg(w, 5), bit(w, 30));
    let (imm5, imm4) = (byte(w, 20, 16), byte(w, 14, 11));
    let size = imm5.trailing_zeros();
    if size > 3 || bit(w, 21) {
        return None;
    }
    let (esz, idx) = (Size::of(size), imm5 >> (size + 1));
    let full = |inst| (q || esz != Size::D).then_some(inst);
    if bit(w, 29) {
        // The source's index: the bits below the element's own are not looked at.
        let ins = Inst::VIns {
            esz,
            vd,
            idx,
            vn,
            from: imm4 >> size,
        };
        return (lanes == Lanes::Full).then_some(ins);
    }
    if lanes == Lanes::One {
        return (imm4 == 0).then_some(Inst::VDup {
            esz,
            lanes,
            vd,
            vn,
            idx,
        });
    }
    let rd = reg(w, 0);
    match imm4 {
        0b0000 => full(Inst::VDup {
            esz,
            lanes,
            vd,
            vn,
            idx,
        }),
        0b0001 => full(Inst::VDupGp { esz, q, vd, rn }),
        0b0011 if q => Some(Inst::VInsGp { esz, vd, idx, rn }),
        0b0101 if size < 2 || size == 2 && q => Some(Inst::VToGp {
            sf: q,
            signed: true,
            esz,
            rd,
            vn,
            idx,
        }),
        0b0111 if q == (size == 3) => Some(Inst::VToGp {
            sf: q,
            signed: false,
            esz,
            rd,
            vn,
            idx,
        }),
        _ => None,
    }
}

fn permute(w: u32, lanes: Lanes) -> Option<Inst> {
    let (vd, vn, vm, q) = (vreg(w, 0), vreg(w, 5), vreg(w, 16), bit(w, 30));
    let esz = Size::of(bits(w, 23, 22));
    if !bit(w, 11) {
        let (keep, regs) = (bit(w, 12), byte(w, 14, 13) + 1);
        return (esz == Size::B).then_some(Inst::VTable {
            keep,
            q,
            regs,
            vd,
            vn,
            vm,
        });
    }
    let op = match bits(w, 14, 12) {
        1 => V3Op::Uzp1,
        2 => V3Op::Trn1,
        3 => V3Op::Zip1,
        5 => V3Op::Uzp2,
        6 => V3Op::Trn2,
        7 => V3Op::Zip2,
        _ => return None,
    };
    has(esz, lanes, ALL, NONE).then_some(Inst::V3 {
        op,
        esz,
        lanes,
        vd,
        vn,
        vm,
    })
}

fn modified_immediate(w: u32) -> Option<Inst> {
    let (q, inverted, vd) = (bit(w, 30), bit(w, 29), vreg(w, 0));
    let cmode = bits(w, 15, 12);
    let imm8 = bits(w, 18, 16) << 5 | bits(w, 9, 5);
    let value = u64::from(imm8);
    if bit(w, 11) {
        // Half precision is the one user of this bit.
        let imm = constant(imm8, Size::H) * 0x0001_0001_0001_0001;
        let fmov = Inst::VImm {
            op: VImmOp::Mov,
            q,
            vd,
            imm,
        };
        return (cmode == 15 && !inverted).then_some(fmov);
    }
    let words = |v: u64| v * 0x0000_0001_0000_0001;
    let imm = match cmode {
        0..8 => words(value << (cmode / 2 * 8)),
        8..12 => (value << (cmode / 2 % 2 * 8)) * 0x0001_0001_0001_0001,
        // Shifting ones in.
        12 => words(value << 8 | 0xff),
        13 => words(value << 16 | 0xffff),
        14 if !inverted => value * 0x0101_0101_0101_0101,
        14 => {
            // A byte of ones for each bit set.
            let imm = (0..8)
                .filter(|n| imm8 >> n & 1 != 0)
                .fold(0, |imm, n| imm | 0xff << (n * 8));
            return Some(Inst::VImm {
                op: VImmOp::Mov,
                q,
                vd,
                imm,
            });
        }
        _ if !inverted => words(constant(imm8, Size::S)),
        _ if q => {
            let imm = constant(imm8, Size::D);
            return Some(Inst::VImm {
                op: VImmOp::Mov,
                q,
                vd,
                imm,
            });
        }
        _ => return None,
    };
    let (op, imm) = match (cmode < 12 && cmode & 1 != 0, inverted) {
        (true, false) => (VImmOp::Orr, imm),
        (true, true) => (VImmOp::Bic, imm),
        (false, false) => (VImmOp::Mov, imm),
        (false, true) => (VImmOp::Mov, !imm),
    };
    Some(Inst::VImm { op, q, vd, imm })
}

/// Shifts by an immediate. The leading one of bits 22 to 19, not all zero here, gives the element.
fn shift_immediate(w: u32, lanes: Lanes) -> Option<Inst> {
    let (vd, vn, q, u) = (vreg(w, 0), vreg(w, 5), bit(w, 30), bit(w, 29));
    let imm = byte(w, 22, 16);
    let esz = Size::of((imm >> 3).ilog2());
    let width = esz.bits() as u8;
    let (right, left) = (width * 2 - imm, imm - width);
    let signed = !u;
    let scalar = lanes == Lanes::One;
    let pick = |a, b| if u { b } else { a };
    let shift = |op, amount, scalar| {
        has(esz, lanes, ALL, scalar).then_some(Inst::VShift {
            op,
            esz,
            lanes,
            vd,
            vn,
            amount,
        })
    };
    let narrow = |a, b, scalar| {
        let op = if u { b } else { a };
        let inst = Inst::VShiftNarrow {
            op,
            esz,
            lanes,
            vd,
            vn,
            amount: right,
        };
        has(esz, lanes, BHS, scalar).then_some(inst)
    };
    use VShiftNarrowOp as N;
    use VShiftOp as S;
    match bits(w, 15, 11) {
        0x00 => shift(pick(S::Sshr, S::Ushr), right, D),
        0x02 => shift(pick(S::Ssra, S::Usra), right, D),
        0x04 => shift(pick(S::Srshr, S::Urshr), right, D),
        0x06 => shift(pick(S::Srsra, S::Ursra), right, D),
        0x08 if u => shift(S::Sri, right, D),
        0x0a => shift(pick(S::Shl, S::Sli), left, D),
        0x0c if u => shift(S::Sqshlu, left, ALL),
        0x0e => shift(pick(S::Sqshl, S::Uqshl), left, ALL),
        0x10 => narrow(N::Shrn, N::Sqshrun, if u { BHS } else { NONE }),
        0x11 => narrow(N::Rshrn, N::Sqrshrun, if u { BHS } else { NONE }),
        0x12 => narrow(N::Sqshrn, N::Uqshrn, BHS),
        0x13 => narrow(N::Sqrshrn, N::Uqrshrn, BHS),
        0x14 if !scalar && esz != Size::D => Some(Inst::VShiftLong {
            signed,
            esz,
            q,
            vd,
            vn,
            amount: left,
        }),
        opcode @ (0x1c | 0x1f) if has(esz, lanes, HS | D, HS | D) => {
            let to_int = opcode == 0x1f;
            Some(Inst::VFixed {
                to_int,
                signed,
                esz,
                lanes,
                vd,
                vn,
                fbits: right,
            })
        }
        _ => None,
    }
}

fn by_element(w: u32, lanes: Lanes) -> Option<Inst> {
    use V3LongOp as L;
    use V3Op::*;
    let (vd, vn, q, u) = (vreg(w, 0), vreg(w, 5), bit(w, 30), bit(w, 29));
    let (size, vector) = (bits(w, 23, 22), lanes != Lanes::One);
    let (h, l, m) = (byte(w, 11, 11), byte(w, 21, 21), byte(w, 20, 20));
    let rm = vreg(w, 16);
    // An H element's index takes the register number's upper bit, which leaves 16 registers.
    let half = (V(rm.0 & 15), h << 2 | l << 1 | m);
    let word = (rm, h << 1 | l);
    let opcode = bits(w, 15, 12);

    let same = |op, esz, (vm, idx)| {
        Some(Inst::VElem {
            op,
            esz,
            lanes,
            vd,
            vn,
            vm,
            idx,
        })
    };
    let integer = |op| match size {
        1 => same(op, Size::H, half),
        2 => same(op, Size::S, word),
        _ => None,
    };
    let long = |op| {
        let (esz, (vm, idx)) = match size {
            1 => (Size::H, half),
            2 => (Size::S, word),
            _ => return None,
        };
        Some(Inst::VElemLong {
            op,
            esz,
            lanes,
            vd,
            vn,
            vm,
            idx,
        })
    };
    let float = |op| match size {
        0 => same(op, Size::H, half),
        2 => same(op, Size::S, word),
        3 if l == 0 && lanes != Lanes::Low => same(op, Size::D, (rm, h)),
        _ => None,
    };
    match (opcode, u) {
        (0x1, false) => float(Fmla),
        (0x5, false) => float(Fmls),
        (0x9, false) => float(Fmul),
        (0x9, true) => float(Fmulx),
        (0x3, false) => long(L::Sqdmlal),
        (0x7, false) => long(L::Sqdmlsl),
        (0xb, false) => long(L::Sqdmull),
        (0xc, false) => integer(Sqdmulh),
        (0xd, false) => integer(Sqrdmulh),
        (0xd, true) => integer(Sqrdmlah),
        (0xf, true) => integer(Sqrdmlsh),
        _ if !vector => None,
        (0x8, false) => integer(Mul),
        (0x0, true) => integer(Mla),
        (0x4, true) => integer(Mls),
        (0x2, _) => long(if u { L::Umlal } else { L::Smlal }),
        (0x6, _) => long(if u { L::Umlsl } else { L::Smlsl }),
        (0xa, _) => long(if u { L::Umull } else { L::Smull }),
        (0xe, false) if size == 2 => same(Sdot, Size::S, word),
        (0xe, true) if size == 2 => same(Udot, Size::S, word),
        (0xf, false) => match size {
            0 => same(Sudot, Size::S, word),
            1 => same(Bfdot, Size::S, word),
            2 => same(Usdot, Size::S, word),
            _ => Some(bfmlal(q, vd, vn, half.0, Some(half.1))),
        },
        (0x0, false) if size == 2 => same(Fmlal, Size::S, half),
        (0x4, false) if size == 2 => same(Fmlsl, Size::S, half),
        (0x8, true) if size == 2 => same(Fmlal2, Size::S, half),
        (0xc, true) if size == 2 => same(Fmlsl2, Size::S, half),
        (0x1 | 0x3 | 0x5 | 0x7, true) => {
            let (esz, idx) = match size {
                1 if q || h == 0 => (Size::H, h << 1 | l),
                2 if q && l == 0 => (Size::S, h),
                _ => return None,
            };
            Some(Inst::FcmlaElem {
                rot: byte(w, 14, 13),
                esz,
                q,
                vd,
                vn,
                vm: rm,
                idx,
            })
        }
        _ => None,
    }
}

/// AES (a vector form), SHA-1 and SHA-256 (a scalar form) on two registers.
fn hash_two(w: u32, scalar: bool) -> Option<Inst> {
    use Crypto2Op::*;
    let op = match (scalar, bits(w, 16, 12)) {
        (false, 4) => Aese,
        (false, 5) => Aesd,
        (false, 6) => Aesmc,
        (false, 7) => Aesimc,
        (true, 0) => Sha1h,
        (true, 1) => Sha1su1,
        (true, 2) => Sha256su0,
        _ => return None,
    };
    let allocated = bits(w, 23, 22) == 0 && bit(w, 30) && !bit(w, 29);
    allocated.then_some(Inst::Crypto2 {
        op,
        vd: vreg(w, 0),
        vn: vreg(w, 5),
    })
}

fn hash_three(w: u32) -> Option<Inst> {
    use Crypto3Op::*;
    if bits(w, 23, 22) != 0 || bit(w, 29) || bit(w, 11) {
        return None;
    }
    let op = match bits(w, 14, 12) {
        0 => Sha1c,
        1 => Sha1p,
        2 => Sha1m,
        3 => Sha1su0,
        4 => Sha256h,
        5 => Sha256h2,
        6 => Sha256su1,
        _ => return None,
    };
    Some(Inst::Crypto3 {
        op,
        vd: vreg(w, 0),
        vn: vreg(w, 5),
        vm: vreg(w, 16),
    })
}

/// SHA-512, SHA-3, SM3 and SM4: the words that begin with 0xce.
fn crypto(w: u32) -> Option<Inst> {
    use Crypto2Op::*;
    use Crypto3Op::*;
    let (vd, vn, vm, va) = (vreg(w, 0), vreg(w, 5), vreg(w, 16), vreg(w, 10));
    let top = bit(w, 15);
    match bits(w, 23, 21) {
        0 if !top => Some(Inst::Crypto4 {
            op: Crypto4Op::Eor3,
            vd,
            vn,
            vm,
            va,
        }),
        1 if !top => Some(Inst::Crypto4 {
            op: Crypto4Op::Bcax,
            vd,
            vn,
            vm,
            va,
        }),
        2 if !top => Some(Inst::Crypto4 {
            op: Crypto4Op::Sm3ss1,
            vd,
            vn,
            vm,
            va,
        }),
        2 if !bit(w, 14) => {
            let op = Sm3ttOp::ALL[bits(w, 11, 10) as usize];
            Some(Inst::Sm3tt {
                op,
                vd,
                vn,
                vm,
                idx: byte(w, 13, 12),
            })
        }
        3 => {
            let op = match bits(w, 15, 10) {
                0b10_0000 => Sha512h,
                0b10_0001 => Sha512h2,
                0b10_0010 => Sha512su1,
                0b10_0011 => Rax1,
                0b11_0000 => Sm3partw1,
                0b11_0001 => Sm3partw2,
                0b11_0010 => Sm4ekey,
                _ => return None,
            };
            Some(Inst::Crypto3 { op, vd, vn, vm })
        }
        4 => Some(Inst::Xar {
            vd,
            vn,
            vm,
            rotate: byte(w, 15, 10),
        }),
        6 => match bits(w, 20, 10) {
            0b10_0000 => Some(Inst::Crypto2 {
                op: Sha512su0,
                vd,
                vn,
            }),
            0b10_0001 => Some(Inst::Crypto2 { op: Sm4e, vd, vn }),
            _ => None,
        },
        _ => None,
    }
}
