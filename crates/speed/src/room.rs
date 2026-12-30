//! What the programs have in place of a C library: memory, copies, and random numbers. It is compiled from
//! one source for both CPUs, so that neither is helped by a library made for it.

use core::arch::asm;
use core::slice;

/// Types that all zeros are a value of.
///
/// # Safety
/// They are.
pub(crate) unsafe trait Zero {}
// SAFETY: a number.
unsafe impl Zero for u8 {}
// SAFETY: a number.
unsafe impl Zero for u32 {}
// SAFETY: a number.
unsafe impl Zero for u64 {}
// SAFETY: a number.
unsafe impl Zero for f32 {}
// SAFETY: a null pointer.
unsafe impl<T> Zero for *mut T {}
// SAFETY: `None`.
unsafe impl<T> Zero for Option<&T> {}
// SAFETY: `None`.
unsafe impl<T> Zero for Option<&mut T> {}

/// Bytes of a [`Room`]. No program needs more.
pub const ROOM: usize = 12 << 20;

/// Zeroed memory, given out piece by piece.
#[derive(Debug)]
pub struct Room<'a>(&'a mut [u64]);

impl<'a> Room<'a> {
    #[must_use]
    pub fn new(zeros: &'a mut [u64; ROOM / 8]) -> Room<'a> {
        Room(zeros)
    }

    /// # Panics
    /// If there are not so many left.
    pub(crate) fn take<T: Zero>(&mut self, count: usize) -> &'a mut [T] {
        const { assert!(align_of::<T>() <= 8) };
        let (piece, rest) =
            core::mem::take(&mut self.0).split_at_mut((count * size_of::<T>()).div_ceil(8));
        self.0 = rest;
        // SAFETY: large enough and aligned, zero, and nobody else's from here on.
        unsafe { slice::from_raw_parts_mut(piece.as_mut_ptr().cast(), count) }
    }
}

/// Keeps the compiler from making a call of the C library out of a loop.
#[inline(always)]
fn as_written() {
    // SAFETY: nothing.
    unsafe { asm!("", options(nostack, preserves_flags)) };
}

/// `to = from`, of the same length.
#[inline(never)]
pub(crate) fn copy(to: &mut [u8], from: &[u8]) {
    let length = from.len();
    assert_eq!(to.len(), length, "two lengths");
    let (to, from) = (to.as_mut_ptr(), from.as_ptr());
    macro_rules! piece {
        ($at:expr, $size:ty) => {{
            let (to, from) = (to.wrapping_add($at), from.wrapping_add($at));
            // SAFETY: inside: a whole piece from the start, or the last one before the end.
            let value = unsafe { from.cast::<$size>().read_unaligned() };
            // SAFETY: as above.
            unsafe { to.cast::<$size>().write_unaligned(value) };
        }};
    }
    let mut at = 0;
    if length >= 16 {
        while length - at > 32 {
            piece!(at, [u64; 2]);
            piece!(at + 16, [u64; 2]);
            at += 32;
            as_written();
        }
        if length - at > 16 {
            piece!(at, [u64; 2]);
        }
        piece!(length - 16, [u64; 2]);
    } else if length >= 8 {
        piece!(0, u64);
        piece!(length - 8, u64);
    } else if length >= 4 {
        piece!(0, u32);
        piece!(length - 4, u32);
    } else {
        while at < length {
            piece!(at, u8);
            at += 1;
            as_written();
        }
    }
}

#[inline(never)]
pub(crate) fn clear<T: Zero>(all: &mut [T]) {
    let (start, bytes) = (all.as_mut_ptr().cast::<u8>(), size_of_val(all));
    let mut at = 0;
    while bytes - at >= 16 {
        // SAFETY: inside, and zero is a value.
        unsafe {
            start
                .wrapping_add(at)
                .cast::<[u64; 2]>()
                .write_unaligned([0; 2])
        };
        at += 16;
        as_written();
    }
    while at < bytes {
        // SAFETY: as above.
        unsafe { start.wrapping_add(at).write(0) };
        at += 1;
        as_written();
    }
}

#[inline(never)]
pub(crate) fn same(a: &[u8], b: &[u8]) -> bool {
    let (a_words, a_rest) = a.as_chunks::<8>();
    let (b_words, b_rest) = b.as_chunks::<8>();
    a.len() == b.len()
        && a_words
            .iter()
            .zip(b_words)
            .all(|(a, b)| u64::from_le_bytes(*a) == u64::from_le_bytes(*b))
        && a_rest.iter().zip(b_rest).all(|(a, b)| a == b)
}

/// The 8 bytes at `at`.
#[inline(always)]
pub(crate) fn word(bytes: &[u8], at: usize) -> u64 {
    bytes[at..]
        .first_chunk()
        .map_or(0, |bytes| u64::from_le_bytes(*bytes))
}

/// The 4 bytes at `at`.
#[inline(always)]
pub(crate) fn half(bytes: &[u8], at: usize) -> u32 {
    bytes[at..]
        .first_chunk()
        .map_or(0, |bytes| u32::from_le_bytes(*bytes))
}

pub(crate) struct Random(pub(crate) u64);

impl Random {
    #[inline(always)]
    pub(crate) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        #[cfg(test)]
        let x = changed::or_not(x);
        x
    }
}

/// Other numbers in the place of some that a program draws.
#[cfg(test)]
pub(crate) mod changed {
    extern crate std;
    use core::cell::Cell;
    use core::ops::Range;

    std::thread_local! {
        static DRAWN: Cell<u64> = const { Cell::new(0) };
        static WHICH: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    }

    pub(super) fn or_not(x: u64) -> u64 {
        let drawn = DRAWN.replace(DRAWN.get() + 1);
        let (from, to) = WHICH.get();
        if (from..to).contains(&drawn) { !x } else { x }
    }

    /// What `run` returns with the numbers `which` changed, and how many it has drawn.
    pub(crate) fn with<T>(which: Range<u64>, run: impl FnOnce() -> T) -> (T, u64) {
        DRAWN.set(0);
        WHICH.set((which.start, which.end));
        (run(), DRAWN.get())
    }
}
