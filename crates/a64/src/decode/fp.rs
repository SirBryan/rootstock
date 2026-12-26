//! Scalar floating point.

use super::{bit, bits, byte, cond, reg, vreg};
use crate::inst::{Fp1Op, Fp2Op, Fp3Op, Inst, Round, Size};

/// The format field; its third value is reserved but for the moves of a register's upper half.
#[inline(always)]
fn format(w: u32) -> Option<Size> {
    match bits(w, 23, 22) {
        0 => Some(Size::S),
        1 => Some(Size::D),
        3 => Some(Size::H),
        _ => None,
    }
}

pub(super) fn decode(w: u32) -> Option<Inst> {
    if bit(w, 29) {
        return None;
    }
    let sf = bit(w, 31);
    let (vd, vn, vm) = (vreg(w, 0), vreg(w, 5), vreg(w, 16));
    if bit(w, 24) {
        let op = Fp3Op::ALL[(bits(w, 21, 21) << 1 | bits(w, 15, 15)) as usize];
        let size = format(w)?;
        return (!sf).then_some(Inst::Fp3 {
            op,
            size,
            vd,
            vn,
            vm,
            va: vreg(w, 10),
        });
    }
    if !bit(w, 21) {
        return fixed(w, sf);
    }
    if bits(w, 15, 10) == 0 {
        return integer(w, sf);
    }
    if sf {
        return None;
    }
    let size = format(w)?;
    match bits(w, 11, 10) {
        1 => Some(Inst::Fccmp {
            signal: bit(w, 4),
            size,
            vn,
            vm,
            nzcv: byte(w, 3, 0),
            cond: cond(bits(w, 15, 12)),
        }),
        2 => match bits(w, 15, 12) {
            op @ 0..=8 => Some(Inst::Fp2 {
                op: Fp2Op::ALL[op as usize],
                size,
                vd,
                vn,
                vm,
            }),
            _ => None,
        },
        3 => Some(Inst::Fcsel {
            size,
            vd,
            vn,
            vm,
            cond: cond(bits(w, 15, 12)),
        }),
        _ if bit(w, 12) => {
            let fmov = Inst::FmovImm {
                size,
                vd,
                bits: constant(bits(w, 20, 13), size),
            };
            (bits(w, 9, 5) == 0).then_some(fmov)
        }
        _ if bit(w, 13) => {
            let signal = bit(w, 4);
            if bits(w, 15, 14) != 0 || bits(w, 2, 0) != 0 {
                return None;
            }
            Some(if bit(w, 3) {
                Inst::FcmpZero { signal, size, vn }
            } else {
                Inst::Fcmp {
                    signal,
                    size,
                    vn,
                    vm,
                }
            })
        }
        _ if bit(w, 14) => one_source(w, size),
        _ => None,
    }
}

fn one_source(w: u32, size: Size) -> Option<Inst> {
    let (vd, vn) = (vreg(w, 0), vreg(w, 5));
    let op = match bits(w, 20, 15) {
        0 => Fp1Op::Mov,
        1 => Fp1Op::Abs,
        2 => Fp1Op::Neg,
        3 => Fp1Op::Sqrt,
        6 => return (size == Size::D).then_some(Inst::Bfcvt { vd, vn }),
        to @ (4 | 5 | 7) => {
            let to = [Size::S, Size::D, Size::Q, Size::H][(to & 3) as usize];
            return (to != size).then_some(Inst::Fcvt {
                from: size,
                to,
                vd,
                vn,
            });
        }
        8 => Fp1Op::RintN,
        9 => Fp1Op::RintP,
        10 => Fp1Op::RintM,
        11 => Fp1Op::RintZ,
        12 => Fp1Op::RintA,
        14 => Fp1Op::RintX,
        15 => Fp1Op::RintI,
        16 if size != Size::H => Fp1Op::Rint32Z,
        17 if size != Size::H => Fp1Op::Rint32X,
        18 if size != Size::H => Fp1Op::Rint64Z,
        19 if size != Size::H => Fp1Op::Rint64X,
        _ => return None,
    };
    Some(Inst::Fp1 { op, size, vd, vn })
}

fn fixed(w: u32, sf: bool) -> Option<Inst> {
    let size = format(w)?;
    let fbits = 64 - byte(w, 15, 10);
    if !sf && fbits > 32 {
        return None;
    }
    let signed = !bit(w, 16);
    match bits(w, 20, 17) {
        0b0001 => Some(Inst::IntToFp {
            sf,
            signed,
            size,
            fbits,
            vd: vreg(w, 0),
            rn: reg(w, 5),
        }),
        0b1100 => {
            let (round, rd, vn) = (Round::Z, reg(w, 0), vreg(w, 5));
            Some(Inst::FpToInt {
                sf,
                signed,
                round,
                size,
                fbits,
                rd,
                vn,
            })
        }
        _ => None,
    }
}

fn integer(w: u32, sf: bool) -> Option<Inst> {
    let (mode, opcode) = (bits(w, 20, 19), bits(w, 18, 16));
    let (rd, vn, vd, rn) = (reg(w, 0), vreg(w, 5), vreg(w, 0), reg(w, 5));
    let Some(size) = format(w) else {
        // FMOV between a general register and the upper half of a vector register.
        let size = Size::D;
        return match (sf, mode, opcode) {
            (true, 1, 6) => Some(Inst::FmovToGp {
                sf,
                size,
                top: true,
                rd,
                vn,
            }),
            (true, 1, 7) => Some(Inst::FmovFromGp {
                sf,
                size,
                top: true,
                vd,
                rn,
            }),
            _ => None,
        };
    };
    let signed = opcode & 1 == 0;
    let round = match (mode, opcode) {
        (_, 0 | 1) => [Round::N, Round::P, Round::M, Round::Z][mode as usize],
        (0, 4 | 5) => Round::A,
        (0, 2 | 3) => {
            return Some(Inst::IntToFp {
                sf,
                signed,
                size,
                fbits: 0,
                vd,
                rn,
            });
        }
        (0, 6 | 7) => {
            // H goes to and from either width, S and D only to and from their own.
            if size != Size::H && (size == Size::D) != sf {
                return None;
            }
            return Some(if opcode == 6 {
                Inst::FmovToGp {
                    sf,
                    size,
                    top: false,
                    rd,
                    vn,
                }
            } else {
                Inst::FmovFromGp {
                    sf,
                    size,
                    top: false,
                    vd,
                    rn,
                }
            });
        }
        (3, 6) if !sf && size == Size::D => return Some(Inst::Fjcvtzs { rd, vn }),
        _ => return None,
    };
    Some(Inst::FpToInt {
        sf,
        signed,
        round,
        size,
        fbits: 0,
        rd,
        vn,
    })
}

/// The FP constant an 8-bit immediate stands for: a sign, a 3-bit exponent and a 4-bit fraction.
pub(super) const fn constant(imm: u32, size: Size) -> u64 {
    let (sign, exp, frac) = ((imm >> 7) as u64, imm >> 6 & 1, (imm & 0x3f) as u64);
    // The exponent is NOT(b), then copies of b, then cd.
    let (copies, frac_bits, top) = match size {
        Size::H => (2, 10, 15),
        Size::S => (5, 23, 31),
        _ => (8, 52, 63),
    };
    let exponent = if exp == 1 {
        (1u64 << copies) - 1
    } else {
        1u64 << copies
    };
    sign << top | (exponent << 2 | frac >> 4) << frac_bits | (frac & 15) << (frac_bits - 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_are_the_numbers_they_stand_for() {
        for (imm, value) in [
            (0x70, 1.0f64),
            (0x00, 2.0),
            (0xf8, -1.5),
            (0x3f, 31.0),
            (0x40, 0.125),
        ] {
            assert_eq!(constant(imm, Size::D), value.to_bits());
            assert_eq!(constant(imm, Size::S), u64::from((value as f32).to_bits()));
        }
        assert_eq!(constant(0x70, Size::H), 0x3c00);
        assert_eq!(constant(0x00, Size::H), 0x4000);
    }
}
