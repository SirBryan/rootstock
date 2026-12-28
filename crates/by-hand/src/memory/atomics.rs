//! Exclusives and atomics by hand. What stores is `Memory::exchange` alone, one step against other
//! vCPUs, which no access before or after it passes. The exclusive monitor is the one that units use (`atomics` in `xlate`).

use a64::{AtomicOp, Fill, Inst, Reg, Size};
use runtime::Undone;

use super::{Done, Hand, acquired, aligned, filled};
use crate::translator::register;

/// Does one of these instructions, whose first address is `va`.
pub(super) fn access(hand: &mut Hand<'_>, inst: &Inst, va: u64) -> Done {
    match *inst {
        Inst::LoadEx {
            size, acquire, rt, ..
        } => {
            aligned(size.bytes(), va, false)?;
            let value = hand.read(va, size)?;
            acquired(acquire);
            hand.note(va, [value, 0]);
            hand.set(rt, value);
        }
        Inst::LoadExPair {
            size,
            acquire,
            rt,
            rt2,
            ..
        } => {
            aligned(2 * size.bytes(), va, false)?;
            // Both at once, whether or not a store follows that would tell.
            let (both, [first, second]) = if size == Size::D {
                let both = hand.read_16(va)?;
                (both, both)
            } else {
                let both = hand.read(va, Size::D)?;
                ([both, 0], [both & u64::from(u32::MAX), both >> 32])
            };
            acquired(acquire);
            hand.note(va, both);
            hand.set(rt, first);
            hand.set(rt2, second);
        }
        Inst::StoreEx { size, rs, rt, .. } => {
            let new = register(&hand.vcpu.cpu, rt).into();
            hand.store_exclusive(rs, va, size.bytes(), new)?;
        }
        Inst::StoreExPair {
            size, rs, rt, rt2, ..
        } => {
            let new = hand.pair(size, rt, rt2);
            hand.store_exclusive(rs, va, 2 * size.bytes(), new)?;
        }
        Inst::Cas { size, rs, rt, .. } => {
            aligned(size.bytes(), va, false)?;
            let [old, new] = [rs, rt].map(|from| register(&hand.vcpu.cpu, from).into());
            let found = hand.exchange(va, size.bytes(), old, new)?;
            hand.set(rs, found as u64);
        }
        Inst::CasPair { size, rs, rt, .. } => {
            let bytes = 2 * size.bytes();
            aligned(bytes, va, false)?;
            let [old, new] = [rs, rt].map(|from| hand.pair(size, from, after(from)));
            let found = hand.exchange(va, bytes, old, new)?;
            hand.set(
                rs,
                filled(found as u64 & low(size.bytes()) as u64, size, Fill::Zero),
            );
            hand.set(after(rs), (found >> size.bits()) as u64);
        }
        Inst::Atomic {
            op, size, rs, rt, ..
        } => {
            aligned(size.bytes(), va, false)?;
            let by = register(&hand.vcpu.cpu, rs);
            // A guess first, rather than a read that a device would see.
            let mut old = 0;
            loop {
                let found = hand.exchange(
                    va,
                    size.bytes(),
                    old.into(),
                    result(op, size, old, by).into(),
                )?;
                let found = found as u64;
                if found == old {
                    break;
                }
                old = found;
            }
            hand.set(rt, old);
        }
        _ => return Err(Undone::Unknown),
    }
    Ok(())
}

/// What an atomic operation stores where `old` was. Of both only `size` counts, and of the result.
fn result(op: AtomicOp, size: Size, old: u64, by: u64) -> u64 {
    let signed = |value| filled(value, size, Fill::Sign64).cast_signed();
    let unsigned = |value: u64| value & low(size.bytes()) as u64;
    let choose = |first| if first { old } else { by };
    match op {
        AtomicOp::Swp => by,
        AtomicOp::Add => old.wrapping_add(by),
        AtomicOp::Clr => old & !by,
        AtomicOp::Eor => old ^ by,
        AtomicOp::Set => old | by,
        AtomicOp::Smax => choose(signed(old) > signed(by)),
        AtomicOp::Smin => choose(signed(old) < signed(by)),
        AtomicOp::Umax => choose(unsigned(old) > unsigned(by)),
        AtomicOp::Umin => choose(unsigned(old) < unsigned(by)),
    }
}

/// The lowest `bytes` of 16, all ones.
const fn low(bytes: u32) -> u128 {
    u128::MAX >> (128 - 8 * bytes)
}

/// Two registers as they are in memory, one behind the other.
fn join(size: Size, first: u64, second: u64) -> u128 {
    u128::from(first) & low(size.bytes()) | u128::from(second) << size.bits()
}

/// The second register of a pair that names one.
fn after(first: Reg) -> Reg {
    match first {
        Reg::LR | Reg::ZR => Reg::ZR,
        Reg(number) => Reg(number + 1),
    }
}

impl Hand<'_> {
    fn exchange(&mut self, va: u64, bytes: u32, old: u128, new: u128) -> Done<u128> {
        let low = low(bytes);
        self.memory
            .exchange(self.vcpu, va, bytes as usize, old & low, new & low)
    }

    fn pair(&self, size: Size, first: Reg, second: Reg) -> u128 {
        let cpu = &self.vcpu.cpu;
        join(size, register(cpu, first), register(cpu, second))
    }

    /// Opens the monitor for a store to `va`, where this was.
    fn note(&mut self, va: u64, value: [u64; 2]) {
        (self.vcpu.cpu.excl_addr, self.vcpu.cpu.excl_val) = (va, value);
    }

    /// `rs` = 0 if it stored, else 1.
    fn store_exclusive(&mut self, rs: Reg, va: u64, bytes: u32, new: u128) -> Done {
        aligned(bytes, va, true)?;
        let cpu = &self.vcpu.cpu;
        let [first, second] = cpu.excl_val;
        let old = (u128::from(second) << 64 | u128::from(first)) & low(bytes);
        let stored = if cpu.excl_addr == va {
            self.exchange(va, bytes, old, new)? == old
        } else {
            let may = cpu.is_exclusive_at(va);
            // It changes nothing, and faults where the store would.
            self.exchange(va, bytes, 0, 0)?;
            // The value alone doesn't tell whether others wrote there, and what came between may count on it.
            if may && self.memory.is_kept_alone() {
                let found = self.exchange(va, bytes, old, new);
                self.memory.let_others_in();
                found? == old
            } else {
                false
            }
        };
        self.vcpu.cpu.excl_addr = u64::MAX;
        self.set(rs, u64::from(!stored));
        Ok(())
    }
}
