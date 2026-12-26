//! Data processing on registers.

use super::{bit, bits, byte, cond, extend, reg, reg_sp, shift};
use crate::inst::{Inst, Key, LogicOp, MinMaxOp, Reg, SelOp, Shift, Size, UnaryOp};

pub(super) fn decode(w: u32) -> Option<Inst> {
    let sf = bit(w, 31);
    let (op, s) = (bit(w, 30), bit(w, 29));
    let (rd, rn, rm) = (reg(w, 0), reg(w, 5), reg(w, 16));
    if !bit(w, 28) {
        let amount = byte(w, 15, 10);
        if !bit(w, 24) {
            if !sf && amount >= 32 {
                return None;
            }
            let op = LogicOp::ALL[bits(w, 30, 29) as usize];
            let (invert, shift) = (bit(w, 21), shift(bits(w, 23, 22)));
            return Some(Inst::LogicReg {
                sf,
                op,
                invert,
                rd,
                rn,
                rm,
                shift,
                amount,
            });
        }
        if !bit(w, 21) {
            let shift = shift(bits(w, 23, 22));
            if shift == Shift::Ror || !sf && amount >= 32 {
                return None;
            }
            return Some(Inst::AddSubReg {
                sf,
                sub: op,
                s,
                rd,
                rn,
                rm,
                shift,
                amount,
            });
        }
        let amount = byte(w, 12, 10);
        if bits(w, 23, 22) != 0 || amount > 4 {
            return None;
        }
        let ext = extend(bits(w, 15, 13));
        let rd = if s { rd } else { reg_sp(w, 0) };
        return Some(Inst::AddSubExt {
            sf,
            sub: op,
            s,
            rd,
            rn: reg_sp(w, 5),
            rm,
            ext,
            amount,
        });
    }
    match bits(w, 24, 21) {
        0b0000 => match bits(w, 15, 10) {
            0 => Some(Inst::AddSubCarry {
                sf,
                sub: op,
                s,
                rd,
                rn,
                rm,
            }),
            low if low & 0b1_1111 == 1 => {
                let rmif = Inst::Rmif {
                    rn,
                    rotate: byte(w, 20, 15),
                    mask: byte(w, 3, 0),
                };
                (sf && !op && s && !bit(w, 4)).then_some(rmif)
            }
            0b00_0010 | 0b01_0010 => {
                let size = if bit(w, 14) { Size::H } else { Size::B };
                let fixed = !sf && !op && s && bits(w, 20, 15) == 0 && bits(w, 4, 0) == 0b01101;
                fixed.then_some(Inst::Setf { size, rn })
            }
            _ => None,
        },
        0b0010 => {
            if !s || bit(w, 10) || bit(w, 4) {
                return None;
            }
            let (nzcv, cond) = (byte(w, 3, 0), cond(bits(w, 15, 12)));
            Some(if bit(w, 11) {
                Inst::CondCmpImm {
                    sf,
                    sub: op,
                    rn,
                    imm: byte(w, 20, 16),
                    nzcv,
                    cond,
                }
            } else {
                Inst::CondCmpReg {
                    sf,
                    sub: op,
                    rn,
                    rm,
                    nzcv,
                    cond,
                }
            })
        }
        0b0100 => {
            if s || bit(w, 11) {
                return None;
            }
            let kind = match (op, bit(w, 10)) {
                (false, false) => SelOp::Csel,
                (false, true) => SelOp::Csinc,
                (true, false) => SelOp::Csinv,
                (true, true) => SelOp::Csneg,
            };
            Some(Inst::CondSel {
                sf,
                op: kind,
                rd,
                rn,
                rm,
                cond: cond(bits(w, 15, 12)),
            })
        }
        0b0110 if !op => two_sources(w, sf, s, rd, rn, rm),
        0b0110 => one_source(w, sf, s, rd, rn),
        0b1000..=0b1111 => {
            if op || s {
                return None;
            }
            let (sub, ra) = (bit(w, 15), reg(w, 10));
            let is_signed = !bit(w, 23);
            match bits(w, 23, 21) {
                0b000 => Some(Inst::MulAdd {
                    sf,
                    sub,
                    rd,
                    rn,
                    rm,
                    ra,
                }),
                0b001 | 0b101 if sf => Some(Inst::MulAddLong {
                    signed: is_signed,
                    sub,
                    rd,
                    rn,
                    rm,
                    ra,
                }),
                0b010 | 0b110 if sf && !sub => Some(Inst::MulHigh {
                    signed: is_signed,
                    rd,
                    rn,
                    rm,
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

fn two_sources(w: u32, sf: bool, s: bool, rd: Reg, rn: Reg, rm: Reg) -> Option<Inst> {
    let opcode = bits(w, 15, 10);
    let (rn_sp, rm_sp) = (reg_sp(w, 5), reg_sp(w, 16));
    if opcode == 0 && sf {
        return Some(Inst::SubPtr {
            s,
            rd,
            rn: rn_sp,
            rm: rm_sp,
        });
    }
    if s {
        return None;
    }
    Some(match opcode {
        2 | 3 => Inst::Div {
            sf,
            signed: opcode == 3,
            rd,
            rn,
            rm,
        },
        4 if sf => Inst::Irg {
            rd: reg_sp(w, 0),
            rn: rn_sp,
            rm,
        },
        5 if sf => Inst::Gmi { rd, rn: rn_sp, rm },
        8..=11 => Inst::ShiftReg {
            sf,
            op: shift(opcode),
            rd,
            rn,
            rm,
        },
        12 if sf => Inst::Pacga { rd, rn, rm: rm_sp },
        16..=23 if sf == (opcode & 3 == 3) => Inst::Crc32 {
            c: opcode >= 20,
            size: Size::of(opcode & 3),
            rd,
            rn,
            rm,
        },
        24..=27 => Inst::MinMax {
            sf,
            op: MinMaxOp::ALL[(opcode & 3) as usize],
            rd,
            rn,
            rm,
        },
        _ => return None,
    })
}

fn one_source(w: u32, sf: bool, s: bool, rd: Reg, rn: Reg) -> Option<Inst> {
    let opcode = bits(w, 15, 10);
    if s {
        return None;
    }
    match bits(w, 20, 16) {
        0 => {
            let op = match (opcode, sf) {
                (0, _) => UnaryOp::Rbit,
                (1, _) => UnaryOp::Rev16,
                (2, true) => UnaryOp::Rev32,
                (2, false) | (3, true) => UnaryOp::Rev,
                (4, _) => UnaryOp::Clz,
                (5, _) => UnaryOp::Cls,
                (6, _) => UnaryOp::Ctz,
                (7, _) => UnaryOp::Cnt,
                (8, _) => UnaryOp::Abs,
                _ => return None,
            };
            Some(Inst::Unary { sf, op, rd, rn })
        }
        1 if sf => {
            let key = [Key::Ia, Key::Ib, Key::Da, Key::Db][(opcode & 3) as usize];
            let auth = opcode & 4 != 0;
            match opcode {
                0..=7 => Some(Inst::Pac {
                    auth,
                    key,
                    rd,
                    modifier: reg_sp(w, 5),
                    hint: false,
                }),
                8..=15 if rn == Reg::ZR => Some(Inst::Pac {
                    auth,
                    key,
                    rd,
                    modifier: Reg::ZR,
                    hint: false,
                }),
                16 | 17 if rn == Reg::ZR => Some(Inst::Xpac {
                    data: opcode == 17,
                    rd,
                    hint: false,
                }),
                _ => None,
            }
        }
        _ => None,
    }
}
