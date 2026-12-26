//! [`crate::Memory::exchange`] on memory that this CPU can reach.

use core::arch::asm;

/// In one step against every other CPU: stores the lowest `bytes` of `new` at `at` if those of `old`
/// are there, whose other bytes are 0. Returns what was there, likewise. All `bytes` lie inside 16
/// aligned ones.
///
/// It always exchanges these 16 bytes, so it writes to the ones beside, but only what they hold.
///
/// # Safety
/// Those 16 bytes are memory that may be read and written, and everybody who accesses it meanwhile
/// does so with atomic accesses, or is ARM code. An x86-64 CPU has `cmpxchg16b`.
pub unsafe fn exchange(at: *mut u8, bytes: usize, old: u128, new: u128) -> u128 {
    let offset = at.addr() % 16;
    assert!(
        bytes != 0 && offset + bytes <= 16,
        "an exchange of {bytes} bytes at {at:p}"
    );
    let whole = at.wrapping_sub(offset);
    let shift = 8 * offset;
    let part = u128::MAX >> (128 - 8 * bytes) << shift;
    // SAFETY: the caller's word, and `whole` is aligned.
    let step = |old, new| unsafe { whole_step(whole, old, new) };
    let mut there = step(0, 0);
    loop {
        let found = (there & part) >> shift;
        if found != old {
            return found;
        }
        let now = step(there, there & !part | new << shift & part);
        if now == there {
            return old;
        }
        // Another CPU was faster, if only beside.
        there = now;
    }
}

/// Stores `new` at `at` if `old` is there, in one step. Returns what was there.
///
/// `core`'s own one of this name calls a library that a build without the CPU's feature does not have.
///
/// # Safety
/// As for [`exchange`], and `at` is a multiple of 16.
#[cfg(target_arch = "x86_64")]
unsafe fn whole_step(at: *mut u8, old: u128, new: u128) -> u128 {
    let (low, high): (u64, u64);
    // SAFETY: the caller's word. `rbx`, which Rust keeps for itself, is put back.
    unsafe {
        asm!(
            "xchg rbx, {new}",
            "lock cmpxchg16b xmmword ptr [{at}]",
            "mov rbx, {new}",
            new = inout(reg) new as u64 => _,
            at = in(reg) at,
            in("rcx") (new >> 64) as u64,
            inout("rax") old as u64 => low,
            inout("rdx") (old >> 64) as u64 => high,
            options(nostack),
        );
    }
    u128::from(high) << 64 | u128::from(low)
}

/// The same. It orders every access before and after it.
///
/// # Safety
/// As for [`exchange`], and `at` is a multiple of 16.
#[cfg(target_arch = "aarch64")]
unsafe fn whole_step(at: *mut u8, old: u128, new: u128) -> u128 {
    let (low, high): (u64, u64);
    // SAFETY: the caller's word. Only the store says that the two loads were one, so what was there is
    // stored again if it is not `old`.
    unsafe {
        asm!(
            "2: ldaxp {low}, {high}, [{at}]",
            "cmp {low}, {old_low}",
            "ccmp {high}, {old_high}, #0, eq",
            "csel {a}, {new_low}, {low}, eq",
            "csel {b}, {new_high}, {high}, eq",
            "stlxp {failed:w}, {a}, {b}, [{at}]",
            "cbnz {failed:w}, 2b",
            "dmb ish",
            low = out(reg) low,
            high = out(reg) high,
            a = out(reg) _,
            b = out(reg) _,
            failed = out(reg) _,
            at = in(reg) at,
            old_low = in(reg) old as u64,
            old_high = in(reg) (old >> 64) as u64,
            new_low = in(reg) new as u64,
            new_high = in(reg) (new >> 64) as u64,
            options(nostack),
        );
    }
    u128::from(high) << 64 | u128::from(low)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::thread;

    use super::*;

    #[repr(align(16))]
    struct Memory([AtomicU64; 2]);

    impl Memory {
        fn at(&self, offset: usize) -> *mut u8 {
            self.0[0].as_ptr().cast::<u8>().wrapping_add(offset)
        }
    }

    #[test]
    fn only_its_own_bytes_change_and_only_from_the_old_value() {
        let start = [0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908];
        for (offset, bytes, old, new, after) in [
            (15, 1, 0x0f, 0xff, [start[0], 0xff0e_0d0c_0b0a_0908]),
            (
                7,
                2,
                0x0807,
                0,
                [0x0006_0504_0302_0100, 0x0f0e_0d0c_0b0a_0900],
            ),
            (
                4,
                4,
                0x0706_0504,
                0xaabb_ccdd,
                [0xaabb_ccdd_0302_0100, start[1]],
            ),
            (8, 8, start[1].into(), 5, [start[0], 5]),
            (
                0,
                16,
                0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100,
                1 << 64,
                [0, 1],
            ),
        ] {
            let memory = Memory(start.map(AtomicU64::new));
            let all = || [memory.0[0].load(Relaxed), memory.0[1].load(Relaxed)];
            // SAFETY: inside `memory`, which nobody else has.
            let step = |old| unsafe { exchange(memory.at(offset), bytes, old, new) };
            assert_eq!((step(old ^ 1), all()), (old, start), "{bytes} at {offset}");
            assert_eq!((step(old), all()), (old, after), "{bytes} at {offset}");
        }
    }

    #[test]
    fn no_addition_to_neighbours_is_lost() {
        const ROUNDS: u128 = 20_000;
        let memory = Memory([0, 0].map(AtomicU64::new));
        // Four of 4 bytes, all in the same 16.
        thread::scope(|scope| {
            for thread in 0..8 {
                let memory = &memory;
                scope.spawn(move || {
                    for _ in 0..ROUNDS {
                        let mut old = 0;
                        loop {
                            // SAFETY: inside `memory`, and all others do the same.
                            let found =
                                unsafe { exchange(memory.at(thread % 4 * 4), 4, old, old + 1) };
                            if found == old {
                                break;
                            }
                            old = found;
                        }
                    }
                });
            }
        });
        let each = 2 * ROUNDS as u64;
        assert_eq!(memory.0.map(AtomicU64::into_inner), [each << 32 | each; 2]);
    }
}
