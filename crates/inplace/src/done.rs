//! Instructions done in Rust on the registers in memory: what an ARMv8.0 CPU lacks, and is too long or
//! too rare for a stub. Most of them are done by [`by_hand::operate`], as on an x86-64 host. Here are
//! those that x86 has an instruction for.

mod aes;

use a64::{
    BarrierOp, Cond, Crypto2Op, Crypto3Op, Crypto4Op, Inst, Lanes, Reg, Size, SysReg, V, V3LongOp,
    V3Op, VImmOp, decode,
};
use state::{Cpu, to_arm};
use unit::FlagsAt;

/// Does the instruction `word` on the registers, but for the PC. False if it can't be done here: then
/// nothing has changed. Data addresses carry a tag if `tags`, which XPACD leaves.
#[must_use]
pub fn operate(cpu: &mut Cpu, tags: bool, word: u32) -> bool {
    let inst = decode(word);
    if let Some((to, value)) = vector(cpu, &inst) {
        cpu.v[usize::from(to.0)] = [value as u64, (value >> 64) as u64];
        return true;
    }
    match inst {
        // The CPU has not all the bits that the guest's has.
        Inst::Mrs {
            rt,
            reg: SysReg::FPCR,
        } => set(cpu, rt, cpu.fpcr.into()),
        Inst::Msr {
            rt,
            reg: SysReg::FPCR,
        } => cpu.set_fpcr(get(cpu, rt) as u32),
        Inst::FmovToGp {
            size: Size::H,
            rd,
            vn,
            ..
        } => set(cpu, rd, cpu.v[usize::from(vn.0)][0] & 0xffff),
        // As its stub does.
        Inst::Pacga { rd, rn, rm } => {
            let of = |register| match register {
                Reg::SP => cpu.sp,
                _ => get(cpu, register),
            };
            let sum = checksum(checksum(0, of(rn)), of(rm));
            set(cpu, rd, u64::from(sum) << 32);
        }
        // To come here and go back does more.
        Inst::Barrier {
            op: BarrierOp::Sb, ..
        } => {}
        _ => return by_hand::operate(cpu, if tags { by_hand::TAGS } else { 0 }, word),
    }
    true
}

/// `CRC32CX`.
pub(crate) fn checksum(before: u32, value: u64) -> u32 {
    let sum = (0..64).fold(u64::from(before) ^ value, |sum, _| {
        sum >> 1 ^ if sum & 1 != 0 { 0x82f6_3b78 } else { 0 }
    });
    sum as u32
}

fn get(cpu: &Cpu, register: Reg) -> u64 {
    cpu.x.get(usize::from(register.0)).copied().unwrap_or(0)
}

fn set(cpu: &mut Cpu, register: Reg, value: u64) {
    if let Some(x) = cpu.x.get_mut(usize::from(register.0)) {
        *x = value;
    }
}

fn read(cpu: &Cpu, register: V) -> u128 {
    joined(cpu.v[usize::from(register.0)])
}

fn joined([low, high]: [u64; 2]) -> u128 {
    u128::from(high) << 64 | u128::from(low)
}

fn halves(value: u128) -> [u64; 2] {
    [value as u64, (value >> 64) as u64]
}

fn words(value: u128) -> [u32; 4] {
    core::array::from_fn(|i| (value >> (32 * i)) as u32)
}

fn from_words(words: [u32; 4]) -> u128 {
    let backwards = words.into_iter().rev();
    backwards.fold(0, |all, word| all << 32 | u128::from(word))
}

/// The vector register that an instruction writes, and its value.
fn vector(cpu: &mut Cpu, inst: &Inst) -> Option<(V, u128)> {
    let value = |register| read(cpu, register);
    Some(match *inst {
        Inst::FmovFromGp {
            size: Size::H,
            vd,
            rn,
            ..
        } => (vd, u128::from(get(cpu, rn) & 0xffff)),
        Inst::FmovImm {
            size: Size::H,
            vd,
            bits,
        } => (vd, bits.into()),
        Inst::Fcsel {
            size: Size::H,
            vd,
            vn,
            vm,
            cond,
        } => (vd, value(if holds(cpu, cond) { vn } else { vm }) & 0xffff),
        Inst::VImm {
            op: VImmOp::Mov,
            q,
            vd,
            imm,
        } => (vd, joined([imm, if q { imm } else { 0 }])),
        Inst::VFixed {
            to_int: true,
            signed,
            esz: Size::H,
            lanes,
            vd,
            vn,
            fbits,
        } => {
            let n = value(vn);
            let count = match lanes {
                Lanes::One => 1,
                Lanes::Low => 4,
                Lanes::Full => 8,
            };
            let mut all = 0;
            for i in 0..count {
                let one = to_fixed(cpu, (n >> (16 * i)) as u16, signed, fbits);
                all |= u128::from(one) << (16 * i);
            }
            (vd, all)
        }
        Inst::V3 {
            op,
            lanes,
            vd,
            vn,
            vm,
            ..
        } => (vd, products(op, lanes, value(vd), value(vn), value(vm))?),
        Inst::VElem {
            op,
            lanes,
            vd,
            vn,
            vm,
            idx,
            ..
        } => {
            let group = words(value(vm)).get(usize::from(idx)).copied()?;
            let m = from_words([group; 4]);
            (vd, products(op, lanes, value(vd), value(vn), m)?)
        }
        Inst::V3Long {
            op: V3LongOp::Pmull,
            esz: Size::D,
            lanes,
            vd,
            vn,
            vm,
        } => {
            let half = usize::from(lanes == Lanes::Full);
            let [n, m] = [vn, vm].map(|register| halves(value(register))[half]);
            let bits = (0..64).filter(|bit| m >> bit & 1 != 0);
            (vd, bits.fold(0, |sum, bit| sum ^ u128::from(n) << bit))
        }
        Inst::Crypto2 { op, vd, vn } => (vd, crypto2(op, value(vd), value(vn))?),
        Inst::Crypto3 { op, vd, vn, vm } => (vd, crypto3(op, value(vd), value(vn), value(vm))?),
        Inst::Crypto4 { op, vd, vn, vm, va } => {
            let [n, m, a] = [vn, vm, va].map(value);
            let result = match op {
                Crypto4Op::Eor3 => n ^ m ^ a,
                Crypto4Op::Bcax => n ^ (m & !a),
                Crypto4Op::Sm3ss1 => return None,
            };
            (vd, result)
        }
        Inst::Xar { vd, vn, vm, rotate } => {
            let mixed = halves(value(vn) ^ value(vm));
            (
                vd,
                joined(mixed.map(|half| half.rotate_right(rotate.into()))),
            )
        }
        _ => return None,
    })
}

fn holds(cpu: &Cpu, cond: Cond) -> bool {
    let nzcv = to_arm(FlagsAt::Saved, cpu.flags, 0) >> 28;
    let [v, c, z, n] = [0, 1, 2, 3].map(|bit| nzcv >> bit & 1 != 0);
    let number = cond as u8;
    let base = match number >> 1 {
        0 => z,
        1 => c,
        2 => n,
        3 => v,
        4 => c && !z,
        5 => n == v,
        6 => n == v && !z,
        _ => return true,
    };
    base != (number & 1 != 0)
}

/// A number of half precision with `fbits` fraction bits as an integer, rounded to zero, or the nearest
/// there is. FPSR says if it is another number.
fn to_fixed(cpu: &mut Cpu, number: u16, signed: bool, fbits: u8) -> u16 {
    const INVALID: u32 = 1 << 0;
    const INEXACT: u32 = 1 << 4;
    const FLUSH: u32 = 1 << 19;
    let negative = number >> 15 != 0;
    let (exponent, fraction) = (i32::from(number >> 10 & 31), i64::from(number & 0x3ff));
    let (least, most) = if signed {
        (i64::from(i16::MIN), i64::from(i16::MAX))
    } else {
        (0, u16::MAX.into())
    };
    if exponent == 31 {
        cpu.fpsr |= INVALID;
        return match (fraction, negative) {
            (0, false) => most as u16,
            (0, true) => least as u16,
            _ => 0,
        };
    }
    let size = match exponent {
        0 if cpu.fpcr & FLUSH != 0 => 0,
        0 => fraction,
        _ => fraction | 1 << 10,
    };
    // At most 11 bits, by at most 2 to the 21st.
    let scale = exponent.max(1) - 25 + i32::from(fbits);
    let (whole, exact) = if scale >= 0 {
        (size << scale, true)
    } else {
        let whole = size >> -scale;
        (whole, whole << -scale == size)
    };
    let whole = if negative { -whole } else { whole };
    let near = whole.clamp(least, most);
    if near != whole {
        cpu.fpsr |= INVALID;
    } else if !exact {
        cpu.fpsr |= INEXACT;
    }
    near as u16
}

/// The sums of products of signed and unsigned bytes. None if this is not one of them.
fn products(op: V3Op, lanes: Lanes, d: u128, n: u128, m: u128) -> Option<u128> {
    let (n_signed, m_signed, matrix) = match op {
        V3Op::Sdot => (true, true, false),
        V3Op::Udot => (false, false, false),
        V3Op::Usdot => (false, true, false),
        V3Op::Sudot => (true, false, false),
        V3Op::Smmla => (true, true, true),
        V3Op::Ummla => (false, false, true),
        V3Op::Usmmla => (false, true, true),
        _ => return None,
    };
    let byte = |all: u128, i: usize, signed| {
        let byte = (all >> (8 * i)) as u8;
        if signed {
            i32::from(byte.cast_signed())
        } else {
            i32::from(byte)
        }
    };
    let sum = |from_n: usize, from_m: usize, count: usize| {
        let each =
            (0..count).map(|i| byte(n, from_n + i, n_signed) * byte(m, from_m + i, m_signed));
        each.sum::<i32>().cast_unsigned()
    };
    let d = words(d);
    let mut result: [u32; 4] = core::array::from_fn(|i| {
        d[i].wrapping_add(if matrix {
            sum(i / 2 * 8, i % 2 * 8, 8)
        } else {
            sum(4 * i, 4 * i, 4)
        })
    });
    if lanes == Lanes::Low {
        result[2..].fill(0);
    }
    Some(from_words(result))
}

fn crypto2(op: Crypto2Op, d: u128, n: u128) -> Option<u128> {
    Some(match op {
        Crypto2Op::Aese => aes::encrypt(d ^ n),
        Crypto2Op::Aesd => aes::decrypt(d ^ n),
        Crypto2Op::Aesmc => aes::mix(n, [2, 3, 1, 1]),
        Crypto2Op::Aesimc => aes::mix(n, [14, 11, 13, 9]),
        Crypto2Op::Sha1h => u128::from((n as u32).rotate_left(30)),
        Crypto2Op::Sha1su1 => {
            let [a, b, c, e] = words(d ^ n >> 32);
            let last = e.rotate_left(1) ^ a.rotate_left(2);
            from_words([a.rotate_left(1), b.rotate_left(1), c.rotate_left(1), last])
        }
        Crypto2Op::Sha256su0 => {
            let (d, next) = (words(d), words(d >> 32 | n << 96));
            from_words(core::array::from_fn(|i| {
                let word = next[i];
                let mixed = word.rotate_right(7) ^ word.rotate_right(18) ^ word >> 3;
                d[i].wrapping_add(mixed)
            }))
        }
        Crypto2Op::Sha512su0 => {
            let [d0, d1] = halves(d);
            let mix = |word: u64| word.rotate_right(1) ^ word.rotate_right(8) ^ word >> 7;
            joined([d0.wrapping_add(mix(d1)), d1.wrapping_add(mix(halves(n)[0]))])
        }
        Crypto2Op::Sm4e => return None,
    })
}

fn crypto3(op: Crypto3Op, d: u128, n: u128, m: u128) -> Option<u128> {
    Some(match op {
        Crypto3Op::Sha1su0 => (d >> 64 | n << 64) ^ d ^ m,
        Crypto3Op::Sha256su1 => {
            let (d, between, m) = (words(d), words(n >> 32 | m << 96), words(m));
            let mut all = [0; 4];
            for i in 0..4 {
                let word = if i < 2 { m[i + 2] } else { all[i - 2] };
                let mixed = word.rotate_right(17) ^ word.rotate_right(19) ^ word >> 10;
                all[i] = mixed.wrapping_add(d[i]).wrapping_add(between[i]);
            }
            from_words(all)
        }
        Crypto3Op::Sha512su1 => {
            let [d, n, m] = [d, n, m].map(halves);
            joined(core::array::from_fn(|i| {
                let mixed = n[i].rotate_right(19) ^ n[i].rotate_right(61) ^ n[i] >> 6;
                mixed.wrapping_add(d[i]).wrapping_add(m[i])
            }))
        }
        Crypto3Op::Rax1 => n ^ joined(halves(m).map(|half| half.rotate_left(1))),
        _ => return None,
    })
}
