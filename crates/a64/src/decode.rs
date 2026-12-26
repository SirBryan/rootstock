//! An instruction word to an [`Inst`].
//!
//! The split follows the architecture's own: bits 28 to 25 pick the group, and each group's module
//! the rest. A decoder here answers `None` for what is not allocated or reserved, which becomes
//! [`Inst::Undefined`]. Where the architecture says a bit *should* have a value without making the
//! word undefined otherwise, the bit is not looked at.

mod control;
mod fp;
mod immediate;
mod memory;
mod register;
mod vector;

use crate::inst::{Cond, Extend, Inst, Reg, Shift, V};

/// Decodes one word. Every word has an answer: one that is no instruction is [`Inst::Undefined`].
///
/// This is a hot path: whole libraries go through it when they are translated ahead of time.
#[must_use]
pub fn decode(w: u32) -> Inst {
    let inst = match bits(w, 28, 25) {
        0b1000 | 0b1001 => immediate::decode(w),
        0b1010 | 0b1011 => control::decode(w),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => memory::decode(w),
        0b0101 | 0b1101 => register::decode(w),
        0b0111 | 0b1111 if bit(w, 30) || !bit(w, 28) => vector::decode(w),
        0b0111 | 0b1111 => fp::decode(w),
        0b0010 => Some(Inst::Sve(w)),
        0b0000 if bit(w, 31) => Some(Inst::Sme(w)),
        0b0000 if w >> 10 == 0x0020_1000 >> 10 => Some(Inst::Amx(w)),
        _ => None,
    };
    inst.unwrap_or(Inst::Undefined(w))
}

/// Bits `hi` to `lo` of `w`.
#[inline(always)]
const fn bits(w: u32, hi: u32, lo: u32) -> u32 {
    (w >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// Bits `hi` to `lo` as a small number: at most eight of them.
#[inline(always)]
const fn byte(w: u32, hi: u32, lo: u32) -> u8 {
    bits(w, hi, lo) as u8
}

#[inline(always)]
const fn bit(w: u32, n: u32) -> bool {
    w >> n & 1 != 0
}

/// The low `width` bits of `v` as a signed number.
#[inline(always)]
const fn signed(v: u32, width: u32) -> i32 {
    ((v << (32 - width)) as i32) >> (32 - width)
}

/// The general register whose number starts at bit `lo`; 31 is ZR.
#[inline(always)]
const fn reg(w: u32, lo: u32) -> Reg {
    let n = byte(w, lo + 4, lo);
    Reg(n + (n == 31) as u8)
}

/// The general register whose number starts at bit `lo`; 31 is SP.
#[inline(always)]
const fn reg_sp(w: u32, lo: u32) -> Reg {
    Reg(byte(w, lo + 4, lo))
}

/// The vector register whose number starts at bit `lo`.
#[inline(always)]
const fn vreg(w: u32, lo: u32) -> V {
    V(byte(w, lo + 4, lo))
}

#[inline(always)]
const fn cond(n: u32) -> Cond {
    const ALL: [Cond; 16] = {
        use Cond::*;
        [
            Eq, Ne, Cs, Cc, Mi, Pl, Vs, Vc, Hi, Ls, Ge, Lt, Gt, Le, Al, Nv,
        ]
    };
    ALL[(n & 15) as usize]
}

#[inline(always)]
const fn shift(n: u32) -> Shift {
    match n & 3 {
        0 => Shift::Lsl,
        1 => Shift::Lsr,
        2 => Shift::Asr,
        _ => Shift::Ror,
    }
}

#[inline(always)]
const fn extend(n: u32) -> Extend {
    match n & 7 {
        0 => Extend::Uxtb,
        1 => Extend::Uxth,
        2 => Extend::Uxtw,
        3 => Extend::Uxtx,
        4 => Extend::Sxtb,
        5 => Extend::Sxth,
        6 => Extend::Sxtw,
        _ => Extend::Sxtx,
    }
}
