//! The vector instructions on integers that x86 has no short sequence for.

use a64::{Crypto3Op, Inst, Lanes, Size, V, V3LongOp, V3Op};
use state::Cpu;

/// Does `inst` on the registers, but for the PC. False if it is none of this module's: then nothing
/// has changed.
pub(crate) fn operate(cpu: &mut Cpu, inst: &Inst) -> bool {
    let (to, value) = match *inst {
        Inst::V3 {
            op: V3Op::Pmul,
            esz: Size::B,
            lanes,
            vd,
            vn,
            vm,
        } => {
            let (n, m) = (read(cpu, vn).to_le_bytes(), read(cpu, vm).to_le_bytes());
            let products = core::array::from_fn(|i| product(n[i], m[i]) as u8);
            let value = u128::from_le_bytes(products);
            let low = u128::from(value as u64);
            (vd, if lanes == Lanes::Full { value } else { low })
        }
        Inst::V3Long {
            op: V3LongOp::Pmull,
            esz: Size::B,
            lanes,
            vd,
            vn,
            vm,
        } => {
            let upper = if lanes == Lanes::Full { 64 } else { 0 };
            let half = |register| ((read(cpu, register) >> upper) as u64).to_le_bytes();
            let products = half(vn).into_iter().zip(half(vm)).rev();
            let value = products.fold(0, |all, (n, m)| all << 16 | u128::from(product(n, m)));
            (vd, value)
        }
        Inst::Crypto3 { op, vd, vn, vm } => {
            let Some(value) = hash(op, read(cpu, vd), read(cpu, vn), read(cpu, vm)) else {
                return false;
            };
            (vd, value)
        }
        _ => return false,
    };
    cpu.v[usize::from(to.0)] = [value as u64, (value >> 64) as u64];
    true
}

fn read(cpu: &Cpu, register: V) -> u128 {
    let [low, high] = cpu.v[usize::from(register.0)];
    u128::from(high) << 64 | u128::from(low)
}

/// Of polynomials over the field of two elements.
fn product(n: u8, m: u8) -> u16 {
    (0..8)
        .filter(|bit| m >> bit & 1 != 0)
        .fold(0, |sum, bit| sum ^ u16::from(n) << bit)
}

fn words(value: u128) -> [u32; 4] {
    core::array::from_fn(|i| (value >> (32 * i)) as u32)
}

fn joined(words: [u32; 4]) -> u128 {
    let backwards = words.into_iter().rev();
    backwards.fold(0, |all, word| all << 32 | u128::from(word))
}

/// The names are those of the standard for SHA.
#[expect(clippy::many_single_char_names, reason = "the standard's")]
fn hash(op: Crypto3Op, d: u128, n: u128, m: u128) -> Option<u128> {
    let quads = |value: u128| [value as u64, (value >> 64) as u64];
    let value = match op {
        Crypto3Op::Sha1c | Crypto3Op::Sha1p | Crypto3Op::Sha1m => {
            let ([mut a, mut b, mut c, mut d], mut e) = (words(d), n as u32);
            for word in words(m) {
                let mixed = match op {
                    Crypto3Op::Sha1c => b & c | !b & d,
                    Crypto3Op::Sha1p => b ^ c ^ d,
                    _ => majority(b, c, d),
                };
                let first = a
                    .rotate_left(5)
                    .wrapping_add(mixed)
                    .wrapping_add(e)
                    .wrapping_add(word);
                (a, b, c, d, e) = (first, a, b.rotate_left(30), c, d);
            }
            joined([a, b, c, d])
        }
        Crypto3Op::Sha256h | Crypto3Op::Sha256h2 => {
            let first = op == Crypto3Op::Sha256h;
            let (abcd, efgh) = if first { (d, n) } else { (n, d) };
            let [mut a, mut b, mut c, mut d] = words(abcd);
            let [mut e, mut f, mut g, mut h] = words(efgh);
            for word in words(m) {
                let sum = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let more = h
                    .wrapping_add(sum)
                    .wrapping_add(e & f | !e & g)
                    .wrapping_add(word);
                let sum = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let last = sum.wrapping_add(majority(a, b, c));
                (h, g, f, e) = (g, f, e, d.wrapping_add(more));
                (d, c, b, a) = (c, b, a, more.wrapping_add(last));
            }
            joined(if first { [a, b, c, d] } else { [e, f, g, h] })
        }
        Crypto3Op::Sha512h => {
            let ([x0, x1], [y0, y1], [w0, w1]) = (quads(n), quads(m), quads(d));
            let half = |e: u64, f: u64, g: u64, more: u64| {
                let sum = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
                (e & f | !e & g).wrapping_add(sum).wrapping_add(more)
            };
            let high = half(y1, x0, x1, w1);
            let low = half(high.wrapping_add(y0), y1, x0, w0);
            u128::from(high) << 64 | u128::from(low)
        }
        Crypto3Op::Sha512h2 => {
            let ([x0, _], [y0, y1], [w0, w1]) = (quads(n), quads(m), quads(d));
            let half = |a: u64, b: u64, c: u64, more: u64| {
                let sum = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
                (a & b ^ a & c ^ b & c).wrapping_add(sum).wrapping_add(more)
            };
            let high = half(y0, y1, x0, w1);
            let low = half(high, y0, y1, w0);
            u128::from(high) << 64 | u128::from(low)
        }
        _ => return None,
    };
    Some(value)
}

fn majority(a: u32, b: u32, c: u32) -> u32 {
    a & b ^ a & c ^ b & c
}
