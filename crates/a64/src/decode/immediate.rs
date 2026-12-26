//! Data processing with an immediate.

use super::{bit, bits, byte, reg, reg_sp, signed};
use crate::inst::{BitfieldOp, Inst, LogicOp, MinMaxOp, MovOp};

pub(super) fn decode(w: u32) -> Option<Inst> {
    let sf = bit(w, 31);
    let op = bits(w, 30, 29);
    Some(match bits(w, 25, 23) {
        0 | 1 => {
            let imm = signed(bits(w, 23, 5) << 2 | bits(w, 30, 29), 21);
            if sf {
                Inst::Adrp {
                    rd: reg(w, 0),
                    off: i64::from(imm) << 12,
                }
            } else {
                Inst::Adr {
                    rd: reg(w, 0),
                    off: imm,
                }
            }
        }
        2 => {
            let s = bit(w, 29);
            Inst::AddSubImm {
                sf,
                sub: bit(w, 30),
                s,
                rd: if s { reg(w, 0) } else { reg_sp(w, 0) },
                rn: reg_sp(w, 5),
                imm: bits(w, 21, 10) << (12 * bits(w, 22, 22)),
            }
        }
        3 if bit(w, 22) => {
            // SMAX, UMAX, SMIN and UMIN.
            if op != 0 || bits(w, 21, 20) != 0 {
                return None;
            }
            let imm = bits(w, 17, 10);
            let op = MinMaxOp::ALL[bits(w, 19, 18) as usize];
            let is_signed = matches!(op, MinMaxOp::Smax | MinMaxOp::Smin);
            let imm = if is_signed {
                signed(imm, 8) as i16
            } else {
                imm as i16
            };
            Inst::MinMaxImm {
                sf,
                op,
                rd: reg(w, 0),
                rn: reg(w, 5),
                imm,
            }
        }
        3 => {
            if !sf || bit(w, 29) {
                return None;
            }
            Inst::AddTag {
                sub: bit(w, 30),
                rd: reg_sp(w, 0),
                rn: reg_sp(w, 5),
                off: (bits(w, 21, 16) << 4) as u16,
                tag: byte(w, 13, 10),
            }
        }
        4 => {
            if !sf && bit(w, 22) {
                return None;
            }
            let imm = bitmask(bits(w, 22, 22), bits(w, 21, 16), bits(w, 15, 10))?;
            let op = LogicOp::ALL[op as usize];
            Inst::LogicImm {
                sf,
                op,
                rd: if op == LogicOp::Ands {
                    reg(w, 0)
                } else {
                    reg_sp(w, 0)
                },
                rn: reg(w, 5),
                imm: if sf { imm } else { imm & 0xffff_ffff },
            }
        }
        5 => {
            let shift = byte(w, 22, 21) * 16;
            if !sf && shift >= 32 {
                return None;
            }
            let op = match op {
                0 => MovOp::Movn,
                2 => MovOp::Movz,
                3 => MovOp::Movk,
                _ => return None,
            };
            Inst::MovWide {
                sf,
                op,
                rd: reg(w, 0),
                imm: bits(w, 20, 5) as u16,
                shift,
            }
        }
        6 => {
            let (immr, imms) = (byte(w, 21, 16), byte(w, 15, 10));
            if op == 3 || bit(w, 22) != sf || !sf && (immr | imms) >= 32 {
                return None;
            }
            let op = BitfieldOp::ALL[op as usize];
            Inst::Bitfield {
                sf,
                op,
                rd: reg(w, 0),
                rn: reg(w, 5),
                immr,
                imms,
            }
        }
        _ => {
            let lsb = byte(w, 15, 10);
            if op != 0 || bit(w, 21) || bit(w, 22) != sf || !sf && lsb >= 32 {
                return None;
            }
            Inst::Extr {
                sf,
                rd: reg(w, 0),
                rn: reg(w, 5),
                rm: reg(w, 16),
                lsb,
            }
        }
    })
}

/// The constant of a logical immediate: `imms` ones, rotated right by `immr`, in elements of 2 to
/// 64 bits, repeated over 64 bits. `None` for the reserved forms.
const fn bitmask(n: u32, immr: u32, imms: u32) -> Option<u64> {
    let Some(len) = (n << 6 | (!imms & 0x3f)).checked_ilog2() else {
        return None;
    };
    if len == 0 {
        return None;
    }
    let size = 1u32 << len;
    let (s, r) = (imms & (size - 1), immr & (size - 1));
    if s == size - 1 {
        return None;
    }
    let ones = (1u64 << (s + 1)) - 1;
    // Ones over the whole element shifted by `size - r` run over its top; the copies below overlap
    // there, so the element is cut to its size first.
    let element = if r == 0 {
        ones
    } else {
        ones >> r | ones << (size - r)
    };
    let element = if size == 64 {
        element
    } else {
        element & ((1 << size) - 1)
    };
    // An element of `size` ones repeated: the all-ones word divided by the all-ones element.
    let copies = if size == 64 {
        1
    } else {
        u64::MAX / ((1 << size) - 1)
    };
    Some(element * copies)
}
