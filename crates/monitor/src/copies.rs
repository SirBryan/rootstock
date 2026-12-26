//! `memcpy`, `memmove` and `memset`, which Rust calls for what it does not write out in place: here, where
//! it has no vector registers, that is anything over 64 bytes, and all of a length known only as it runs.
//!
//! They take the place of those that come with the bare target. Those begin with `rep movs` however short the
//! copy is, which costs some 30 cycles before the first byte. A copy that knows its length is a hot path.
//!
//! Up to [`SHORT`] bytes, all is loaded before anything is stored, in words of which the last ones overlap.
//! So those copies are right for memory that overlaps too.
use core::arch::asm;
use core::ffi::c_void;

/// Up to this many bytes there is no loop.
const SHORT: usize = 64;
/// From this many on, `rep movsb` and `rep stosb` are faster than a loop.
const LONG: usize = 512;
/// What one turn of the loops moves.
const TURN: usize = 32;

/// # Safety
/// `at` can be read for as many bytes as `T` has.
unsafe fn get<T: Copy>(at: *const u8) -> T {
    // SAFETY: the caller's.
    unsafe { at.cast::<T>().read_unaligned() }
}

/// # Safety
/// `at` can be written for as many bytes as `T` has.
unsafe fn put<T: Copy>(at: *mut u8, value: T) {
    // SAFETY: the caller's.
    unsafe { at.cast::<T>().write_unaligned(value) };
}

/// Copies up to [`SHORT`] bytes, of memory that may overlap.
///
/// # Safety
/// `from` can be read, and `to` written, for `len` bytes.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each reads or writes within the first `len` bytes, or as far before their end"
)]
unsafe fn short(to: *mut u8, from: *const u8, len: usize) {
    // SAFETY: the caller's; no offset below is more than `len` less the bytes moved there.
    unsafe {
        let (to_end, from_end) = (to.add(len), from.add(len));
        match len {
            0 => {}
            1 => put(to, get::<u8>(from)),
            2..=3 => {
                let (a, z): (u16, u16) = (get(from), get(from_end.sub(2)));
                put(to, a);
                put(to_end.sub(2), z);
            }
            4..=7 => {
                let (a, z): (u32, u32) = (get(from), get(from_end.sub(4)));
                put(to, a);
                put(to_end.sub(4), z);
            }
            8..=16 => {
                let (a, z): (u64, u64) = (get(from), get(from_end.sub(8)));
                put(to, a);
                put(to_end.sub(8), z);
            }
            17..=32 => {
                let (a, b): (u64, u64) = (get(from), get(from.add(8)));
                let (y, z): (u64, u64) = (get(from_end.sub(16)), get(from_end.sub(8)));
                put(to, a);
                put(to.add(8), b);
                put(to_end.sub(16), y);
                put(to_end.sub(8), z);
            }
            _ => {
                let (a, b): (u64, u64) = (get(from), get(from.add(8)));
                let (c, d): (u64, u64) = (get(from.add(16)), get(from.add(24)));
                let (w, x): (u64, u64) = (get(from_end.sub(32)), get(from_end.sub(24)));
                let (y, z): (u64, u64) = (get(from_end.sub(16)), get(from_end.sub(8)));
                put(to, a);
                put(to.add(8), b);
                put(to.add(16), c);
                put(to.add(24), d);
                put(to_end.sub(32), w);
                put(to_end.sub(24), x);
                put(to_end.sub(16), y);
                put(to_end.sub(8), z);
            }
        }
    }
}

/// Copies more than [`SHORT`] bytes, from the first to the last.
///
/// # Safety
/// `from` can be read, and `to` written, for `len` bytes, and `to` is not within the `len` bytes from `from` on.
#[inline(always)]
unsafe fn forwards(to: *mut u8, from: *const u8, len: usize) {
    if len >= LONG {
        // SAFETY: the caller's.
        unsafe {
            asm!("rep movsb", inout("rcx") len => _, inout("rsi") from => _, inout("rdi") to => _,
                options(nostack, preserves_flags));
        }
        return;
    }
    // SAFETY: there are more than `TURN`.
    let from_last = unsafe { from.add(len - TURN) };
    // SAFETY: the same.
    let to_last = unsafe { to.add(len - TURN) };
    // The last ones may be written over before their turn.
    // SAFETY: the caller's.
    let last: [u64; TURN / 8] = unsafe { get(from_last) };
    // All but the last 1 to 32 bytes.
    let turns = (len - 1) / TURN;
    // SAFETY: the caller's; that is `turns * TURN` bytes, fewer than `len`.
    unsafe {
        asm!(
            "2:",
            "mov {a}, [{from}]",
            "mov {b}, [{from} + 8]",
            "mov [{to}], {a}",
            "mov [{to} + 8], {b}",
            "mov {a}, [{from} + 16]",
            "mov {b}, [{from} + 24]",
            "mov [{to} + 16], {a}",
            "mov [{to} + 24], {b}",
            "add {from}, 32",
            "add {to}, 32",
            "dec {turns}",
            "jnz 2b",
            from = inout(reg) from => _, to = inout(reg) to => _, turns = inout(reg) turns => _,
            a = out(reg) _, b = out(reg) _, options(nostack),
        );
    }
    // SAFETY: as for reading them.
    unsafe { put(to_last, last) };
}

/// Copies more than [`SHORT`] bytes, from the last to the first.
///
/// # Safety
/// `from` can be read, and `to` written, for `len` bytes, and `to` is not below `from` within `len` bytes.
#[inline(always)]
unsafe fn backwards(to: *mut u8, from: *const u8, len: usize) {
    // The first ones may be written over before their turn.
    // SAFETY: the caller's; there are more than `TURN`.
    let first: [u64; TURN / 8] = unsafe { get(from) };
    // All but the first 1 to 32 bytes.
    let turns = (len - 1) / TURN;
    // SAFETY: the caller's; that is the last `turns * TURN` bytes, fewer than `len`.
    unsafe {
        asm!(
            "2:",
            "mov {a}, [{from} + {len} - 8]",
            "mov {b}, [{from} + {len} - 16]",
            "mov [{to} + {len} - 8], {a}",
            "mov [{to} + {len} - 16], {b}",
            "mov {a}, [{from} + {len} - 24]",
            "mov {b}, [{from} + {len} - 32]",
            "mov [{to} + {len} - 24], {a}",
            "mov [{to} + {len} - 32], {b}",
            "sub {len}, 32",
            "dec {turns}",
            "jnz 2b",
            from = in(reg) from, to = in(reg) to, len = inout(reg) len => _,
            turns = inout(reg) turns => _, a = out(reg) _, b = out(reg) _, options(nostack),
        );
    }
    // SAFETY: as for reading them.
    unsafe { put(to, first) };
}

/// # Safety
/// As C has it: `from` can be read, and `to` written, for `len` bytes, and they don't overlap.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub(crate) unsafe extern "C" fn memcpy(
    to: *mut c_void,
    from: *const c_void,
    len: usize,
) -> *mut c_void {
    if len <= SHORT {
        // SAFETY: the caller's.
        unsafe { short(to.cast(), from.cast(), len) };
    } else {
        // SAFETY: the caller's.
        unsafe { forwards(to.cast(), from.cast(), len) };
    }
    to
}

/// # Safety
/// As C has it: `from` can be read, and `to` written, for `len` bytes.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub(crate) unsafe extern "C" fn memmove(
    to: *mut c_void,
    from: *const c_void,
    len: usize,
) -> *mut c_void {
    if len <= SHORT {
        // SAFETY: the caller's.
        unsafe { short(to.cast(), from.cast(), len) };
    } else if to.addr().wrapping_sub(from.addr()) >= len {
        // SAFETY: the caller's; `to` is below `from`, or behind all of its bytes.
        unsafe { forwards(to.cast(), from.cast(), len) };
    } else {
        // SAFETY: the caller's; `to` is one of the bytes from `from` on.
        unsafe { backwards(to.cast(), from.cast(), len) };
    }
    to
}

/// # Safety
/// As C has it: `to` can be written for `len` bytes. Of `byte` the lowest eight bits count.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each writes within the first `len` bytes, or as far before their end"
)]
pub(crate) unsafe extern "C" fn memset(all: *mut c_void, byte: i32, len: usize) -> *mut c_void {
    let to: *mut u8 = all.cast();
    let word = u64::from(byte as u8) * 0x0101_0101_0101_0101;
    // SAFETY: the caller's; no offset below is more than `len` less the bytes written there.
    unsafe {
        let end = to.add(len);
        match len {
            0 => {}
            1 => put(to, word as u8),
            2..=3 => {
                put(to, word as u16);
                put(end.sub(2), word as u16);
            }
            4..=7 => {
                put(to, word as u32);
                put(end.sub(4), word as u32);
            }
            8..=16 => {
                put(to, word);
                put(end.sub(8), word);
            }
            17..=32 => {
                put(to, word);
                put(to.add(8), word);
                put(end.sub(16), word);
                put(end.sub(8), word);
            }
            33..LONG => {
                // As with the copies, all but the last 1 to 32 bytes.
                asm!(
                    "2:",
                    "mov [{to}], {word}",
                    "mov [{to} + 8], {word}",
                    "mov [{to} + 16], {word}",
                    "mov [{to} + 24], {word}",
                    "add {to}, 32",
                    "dec {turns}",
                    "jnz 2b",
                    to = inout(reg) to => _, turns = inout(reg) (len - 1) / TURN => _,
                    word = in(reg) word, options(nostack),
                );
                for back in [32, 24, 16, 8] {
                    put(end.sub(back), word);
                }
            }
            LONG.. => {
                asm!("rep stosb", inout("rcx") len => _, inout("rdi") to => _, in("al") byte as u8,
                    options(nostack, preserves_flags));
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: usize = 2 * LONG + 200;

    fn lengths() -> impl Iterator<Item = usize> {
        (0..200).chain(LONG - 40..LONG + 40).chain([1000])
    }

    fn numbers() -> Vec<u8> {
        (0..ROOM).map(|n| (n * 7 + n / 256) as u8).collect()
    }

    #[test]
    fn copies_every_length_and_nothing_beside_it() {
        for len in lengths() {
            for (to, from) in [(0, 1), (3, 0), (8, 8)] {
                let (source, mut target) = (numbers(), vec![0xee; ROOM]);
                let mut expected = target.clone();
                expected[to..to + len].copy_from_slice(&source[from..from + len]);
                let at = target[to..].as_mut_ptr().cast();
                // SAFETY: both have `ROOM` bytes, more than any length and offset here.
                let gave = unsafe { memcpy(at, source[from..].as_ptr().cast(), len) };
                assert_eq!(gave, at);
                assert!(target == expected, "{len} bytes from {from} to {to}");
            }
        }
    }

    #[test]
    fn moves_within_memory_in_both_directions() {
        for len in lengths() {
            for by in [0, 1, 7, 8, 9, 31, 32, 33, 63, 64, 65, 100] {
                for (to, from) in [(by, 0), (0, by)] {
                    let mut all = numbers();
                    let mut expected = all.clone();
                    expected.copy_within(from..from + len, to);
                    let start: *mut c_void = all.as_mut_ptr().cast();
                    let (to_at, from_at) =
                        (start.wrapping_byte_add(to), start.wrapping_byte_add(from));
                    // SAFETY: `ROOM` bytes are there, more than any length and offset here.
                    let gave = unsafe { memmove(to_at, from_at, len) };
                    assert_eq!(gave, to_at);
                    assert!(all == expected, "{len} bytes from {from} to {to}");
                }
            }
        }
    }

    #[test]
    fn fills_every_length_and_nothing_beside_it() {
        for len in lengths() {
            for to in [0, 1, 5] {
                let mut all = numbers();
                let mut expected = all.clone();
                expected[to..to + len].fill(0xa5);
                let at = all[to..].as_mut_ptr().cast();
                // SAFETY: `ROOM` bytes are there, more than any length and offset here.
                let gave = unsafe { memset(at, 0x12a5, len) };
                assert_eq!(gave, at);
                assert!(all == expected, "{len} bytes to {to}");
            }
        }
    }
}
