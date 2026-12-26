//! Branches, exceptions and the system instructions.

use super::{bit, bits, byte, cond, reg, reg_sp, signed};
use crate::inst::{
    Auth, BarrierOp, BranchOp, ExcOp, FlagOp, HintOp, Inst, Key, PstateField, Reg, SysOp, SysReg,
};

pub(super) fn decode(w: u32) -> Option<Inst> {
    match (bits(w, 31, 29), bits(w, 25, 24)) {
        (0b000, _) => Some(Inst::B {
            off: signed(bits(w, 25, 0), 26) * 4,
        }),
        (0b100, _) => Some(Inst::Bl {
            off: signed(bits(w, 25, 0), 26) * 4,
        }),
        (0b001 | 0b101, 0 | 1) => Some(Inst::Cbz {
            sf: bit(w, 31),
            nz: bit(w, 24),
            rt: reg(w, 0),
            off: signed(bits(w, 23, 5), 19) * 4,
        }),
        (0b001 | 0b101, _) => Some(Inst::Tbz {
            nz: bit(w, 24),
            rt: reg(w, 0),
            bit: byte(w, 31, 31) << 5 | byte(w, 23, 19),
            off: signed(bits(w, 18, 5), 14) * 4,
        }),
        (0b010, 0) => Some(Inst::BCond {
            cond: cond(bits(w, 3, 0)),
            hinted: bit(w, 4),
            off: signed(bits(w, 23, 5), 19) * 4,
        }),
        (0b110, 0) => exception(w),
        (0b110, 1) if bits(w, 23, 22) == 0 => system(w),
        (0b110, 2 | 3) => branch(w),
        _ => None,
    }
}

fn exception(w: u32) -> Option<Inst> {
    let op = match (bits(w, 23, 21), bits(w, 4, 0)) {
        (0, 1) => ExcOp::Svc,
        (0, 2) => ExcOp::Hvc,
        (0, 3) => ExcOp::Smc,
        (1, 0) => ExcOp::Brk,
        (2, 0) => ExcOp::Hlt,
        (5, 1) => ExcOp::Dcps1,
        (5, 2) => ExcOp::Dcps2,
        (5, 3) => ExcOp::Dcps3,
        _ => return None,
    };
    Some(Inst::Exc {
        op,
        imm: bits(w, 20, 5) as u16,
    })
}

fn branch(w: u32) -> Option<Inst> {
    if bits(w, 20, 16) != 0b11111 {
        return None;
    }
    let (rn, low) = (reg(w, 5), bits(w, 4, 0));
    let key = match bits(w, 15, 10) {
        0 if low == 0 => None,
        2 => Some(Key::Ia),
        3 => Some(Key::Ib),
        _ => return None,
    };
    let none = rn == Reg::ZR;
    let zero_modifier = low == 31;
    let auth = |modifier| match key {
        Some(key) => Auth::With { key, modifier },
        None => Auth::No,
    };
    Some(match (bits(w, 24, 21), key) {
        (0, _) if key.is_none() || zero_modifier => Inst::BranchReg {
            op: BranchOp::Br,
            rn,
            auth: auth(Reg::ZR),
        },
        (1, _) if key.is_none() || zero_modifier => Inst::BranchReg {
            op: BranchOp::Blr,
            rn,
            auth: auth(Reg::ZR),
        },
        (2, None) => Inst::BranchReg {
            op: BranchOp::Ret,
            rn,
            auth: Auth::No,
        },
        (2, Some(_)) if none && zero_modifier => Inst::BranchReg {
            op: BranchOp::Ret,
            rn: Reg::LR,
            auth: auth(Reg::SP),
        },
        (4, _) if none && (key.is_none() || zero_modifier) => Inst::Eret { key },
        (5, None) if none => Inst::Drps,
        (8, Some(_)) => Inst::BranchReg {
            op: BranchOp::Br,
            rn,
            auth: auth(reg_sp(w, 0)),
        },
        (9, Some(_)) => Inst::BranchReg {
            op: BranchOp::Blr,
            rn,
            auth: auth(reg_sp(w, 0)),
        },
        _ => return None,
    })
}

fn system(w: u32) -> Option<Inst> {
    let (read, rt) = (bit(w, 21), reg(w, 0));
    match bits(w, 20, 19) {
        0 if read => None,
        0 => match (bits(w, 18, 16), bits(w, 15, 12)) {
            (3, 1) if bits(w, 11, 6) == 0 => Some(Inst::WaitUntil { irq: bit(w, 5), rt }),
            (3, 2) if rt == Reg::ZR => Some(hint(byte(w, 11, 5))),
            (3, 3) if rt == Reg::ZR => barrier(w),
            (_, 4) if rt == Reg::ZR => pstate(w),
            _ => None,
        },
        1 => {
            let op = SysOp(bits(w, 18, 5) as u16);
            Some(if read {
                Inst::Sysl { rt, op }
            } else {
                Inst::Sys { op, rt }
            })
        }
        _ => {
            let sys = SysReg(bits(w, 20, 5) as u16);
            Some(if read {
                Inst::Mrs { rt, reg: sys }
            } else {
                Inst::Msr { reg: sys, rt }
            })
        }
    }
}

/// The hints, by number. The pointer-authentication ones name their registers themselves.
fn hint(imm: u8) -> Inst {
    let pac = |auth, key, rd, modifier| Inst::Pac {
        auth,
        key,
        rd,
        modifier,
        hint: true,
    };
    let op = match imm {
        0 => HintOp::Nop,
        1 => HintOp::Yield,
        2 => HintOp::Wfe,
        3 => HintOp::Wfi,
        4 => HintOp::Sev,
        5 => HintOp::Sevl,
        6 => HintOp::Dgh,
        7 => {
            return Inst::Xpac {
                data: false,
                rd: Reg::LR,
                hint: true,
            };
        }
        8 => return pac(false, Key::Ia, Reg(17), Reg(16)),
        10 => return pac(false, Key::Ib, Reg(17), Reg(16)),
        12 => return pac(true, Key::Ia, Reg(17), Reg(16)),
        14 => return pac(true, Key::Ib, Reg(17), Reg(16)),
        16 => HintOp::Esb,
        17 => HintOp::Psb,
        18 => HintOp::Tsb,
        20 => HintOp::Csdb,
        22 => HintOp::Clrbhb,
        24 => return pac(false, Key::Ia, Reg::LR, Reg::ZR),
        25 => return pac(false, Key::Ia, Reg::LR, Reg::SP),
        26 => return pac(false, Key::Ib, Reg::LR, Reg::ZR),
        27 => return pac(false, Key::Ib, Reg::LR, Reg::SP),
        28 => return pac(true, Key::Ia, Reg::LR, Reg::ZR),
        29 => return pac(true, Key::Ia, Reg::LR, Reg::SP),
        30 => return pac(true, Key::Ib, Reg::LR, Reg::ZR),
        31 => return pac(true, Key::Ib, Reg::LR, Reg::SP),
        32 => HintOp::Bti,
        34 => HintOp::BtiC,
        36 => HintOp::BtiJ,
        38 => HintOp::BtiJc,
        _ => HintOp::Other,
    };
    Inst::Hint { op, imm }
}

fn barrier(w: u32) -> Option<Inst> {
    let option = byte(w, 11, 8);
    let op = match bits(w, 7, 5) {
        1 if option & 3 == 2 => BarrierOp::DsbNxs,
        2 => BarrierOp::Clrex,
        4 => BarrierOp::Dsb,
        5 => BarrierOp::Dmb,
        6 => BarrierOp::Isb,
        7 => BarrierOp::Sb,
        _ => return None,
    };
    Some(Inst::Barrier { op, option })
}

fn pstate(w: u32) -> Option<Inst> {
    let imm = byte(w, 11, 8);
    let field = match (bits(w, 18, 16), bits(w, 7, 5)) {
        (0, 0) => return Some(Inst::Flag { op: FlagOp::Cfinv }),
        (0, 1) => return Some(Inst::Flag { op: FlagOp::Xaflag }),
        (0, 2) => return Some(Inst::Flag { op: FlagOp::Axflag }),
        (0, 3) => PstateField::Uao,
        (0, 4) => PstateField::Pan,
        (0, 5) => PstateField::SpSel,
        (1, 0) if imm < 2 => PstateField::AllInt,
        (3, 1) => PstateField::Ssbs,
        (3, 2) => PstateField::Dit,
        // SMSTART and SMSTOP.
        (3, 3) => return Some(Inst::Sme(w)),
        (3, 4) => PstateField::Tco,
        (3, 6) => PstateField::DaifSet,
        (3, 7) => PstateField::DaifClr,
        _ => return None,
    };
    Some(Inst::MsrImm { field, imm })
}
