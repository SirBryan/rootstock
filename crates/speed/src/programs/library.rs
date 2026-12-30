//! What programs call most in a C library: copies, fills, lengths, searches and comparisons of bytes, most
//! of them short. Each CPU does them as its libraries do, with vector registers of its own size: the
//! others here have loops of plain Rust.

use crate::Room;
use crate::room::Random;

#[cfg(target_arch = "aarch64")]
mod block {
    #![expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each is unsafe only for a CPU without these registers"
    )]

    use core::arch::aarch64::*;

    pub(super) type Block = uint8x16_t;
    /// Bytes of a block.
    pub(super) const SIZE: usize = 16;

    #[inline(always)]
    pub(super) fn all(byte: u8) -> Block {
        // SAFETY: every ARM CPU of 64 bits has it.
        unsafe { vdupq_n_u8(byte) }
    }

    /// Whether some byte is the same in both.
    pub(super) fn any_equal(a: Block, b: Block) -> bool {
        // SAFETY: as above. The least of the differences is 0.
        unsafe { vminvq_u8(veorq_u8(a, b)) == 0 }
    }

    /// The first byte that is the same in both, or not, or a large number.
    pub(super) fn first(a: Block, b: Block, same: bool) -> usize {
        const PLACES: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        // SAFETY: as above, and the load is of 16 bytes.
        unsafe {
            let equal = vceqq_u8(a, b);
            let places = vld1q_u8(PLACES.as_ptr());
            let found = if same {
                vornq_u8(places, equal)
            } else {
                vorrq_u8(places, equal)
            };
            vminvq_u8(found).into()
        }
    }

    /// Whether all bytes are the same in both.
    pub(super) fn equal(a: Block, b: Block) -> bool {
        // SAFETY: as above.
        unsafe { vminvq_u8(vceqq_u8(a, b)) != 0 }
    }
}

#[cfg(target_arch = "x86_64")]
mod block {
    #![expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each is unsafe only for a CPU without these registers"
    )]

    use core::arch::x86_64::*;

    pub(super) type Block = __m256i;
    pub(super) const SIZE: usize = 32;

    /// A bit for each byte that is the same.
    #[inline(always)]
    fn equals(a: Block, b: Block) -> u32 {
        // SAFETY: the program is built for a CPU that has AVX2.
        unsafe { _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32 }
    }

    #[inline(always)]
    pub(super) fn all(byte: u8) -> Block {
        // SAFETY: as above.
        unsafe { _mm256_set1_epi8(byte as i8) }
    }

    #[inline(always)]
    pub(super) fn any_equal(a: Block, b: Block) -> bool {
        equals(a, b) != 0
    }

    #[inline(always)]
    pub(super) fn first(a: Block, b: Block, same: bool) -> usize {
        let equals = equals(a, b);
        (if same { equals } else { !equals }).trailing_zeros() as usize
    }

    #[inline(always)]
    pub(super) fn equal(a: Block, b: Block) -> bool {
        equals(a, b) == !0
    }
}

use block::{Block, SIZE, all, any_equal, equal, first};

/// Bytes that a loop does each time.
const TURN: usize = 64;

/// # Safety
/// The bytes are there.
#[inline(always)]
unsafe fn load<T: Copy>(from: *const u8) -> T {
    // SAFETY: the caller's.
    unsafe { from.cast::<T>().read_unaligned() }
}

/// # Safety
/// The bytes are there.
#[inline(always)]
unsafe fn store<T: Copy>(to: *mut u8, value: T) {
    // SAFETY: the caller's.
    unsafe { to.cast::<T>().write_unaligned(value) };
}

/// Writes `length` bytes, at most [`TURN`], as pieces that may overlap: `piece!(at, type)` writes one.
macro_rules! up_to_a_turn {
    ($length:expr, $piece:ident) => {
        match $length {
            33.. => {
                $piece!(0, [u128; 2]);
                $piece!($length - 32, [u128; 2]);
            }
            16.. => {
                $piece!(0, u128);
                $piece!($length - 16, u128);
            }
            8.. => {
                $piece!(0, u64);
                $piece!($length - 8, u64);
            }
            4.. => {
                $piece!(0, u32);
                $piece!($length - 4, u32);
            }
            2.. => {
                $piece!(0, u16);
                $piece!($length - 2, u16);
            }
            1 => $piece!(0, u8),
            _ => {}
        }
    };
}

/// # Safety
/// `length` bytes are at both, and not the same ones.
#[inline(never)]
unsafe fn copy(to: *mut u8, from: *const u8, length: usize) {
    macro_rules! piece {
        ($at:expr, $size:ty) => {{
            // SAFETY: inside.
            let value = unsafe { load::<$size>(from.wrapping_add($at)) };
            // SAFETY: inside.
            unsafe { store(to.wrapping_add($at), value) };
        }};
    }
    if length <= TURN {
        return up_to_a_turn!(length, piece);
    }
    piece!(0, [Block; TURN / SIZE]);
    // From here on the destination is at a multiple of 32.
    let mut at = 32 - to.addr() % 32;
    while length - at > TURN {
        piece!(at, [Block; TURN / SIZE]);
        at += TURN;
    }
    piece!(length - TURN, [Block; TURN / SIZE]);
}

/// # Safety
/// `length` bytes are there.
#[inline(never)]
unsafe fn fill(to: *mut u8, byte: u8, length: usize) {
    let blocks = [all(byte); TURN / SIZE];
    let word = u128::from(byte) * (u128::MAX / 0xff);
    macro_rules! piece {
        ($at:expr, [u128; 2]) => {
            // SAFETY: inside.
            unsafe { store(to.wrapping_add($at), [word; 2]) }
        };
        ($at:expr, $size:ty) => {
            // SAFETY: inside.
            unsafe { store(to.wrapping_add($at), word as $size) }
        };
    }
    if length <= TURN {
        return up_to_a_turn!(length, piece);
    }
    // SAFETY: inside.
    unsafe { store(to, blocks) };
    let mut at = 32 - to.addr() % 32;
    while length - at > TURN {
        // SAFETY: inside.
        unsafe { store(to.wrapping_add(at), blocks) };
        at += TURN;
    }
    // SAFETY: inside.
    unsafe { store(to.wrapping_add(length - TURN), blocks) };
}

/// The place of the first `byte`, which is there.
///
/// # Safety
/// It is, and so are the bytes of its aligned block.
#[inline(never)]
unsafe fn find(text: *const u8, byte: u8) -> usize {
    let wanted = all(byte);
    let before = text.addr() % SIZE;
    let mut at = 0;
    if before != 0 {
        // SAFETY: a block behind the first byte, or up to the end of an aligned one; see `run`.
        let place = first(unsafe { load(text) }, wanted, true);
        if place < SIZE {
            return place;
        }
        at = SIZE - before;
    }
    loop {
        // SAFETY: an aligned block with the byte in it, or before that.
        let block = unsafe { load(text.wrapping_add(at)) };
        if any_equal(block, wanted) {
            return at + first(block, wanted, true);
        }
        at += SIZE;
    }
}

/// The place of the first byte that is another one, or `length`.
///
/// # Safety
/// `length` bytes are at both, and a block more.
#[inline(never)]
unsafe fn compare(a: *const u8, b: *const u8, length: usize) -> usize {
    let mut at = 0;
    while at < length {
        // SAFETY: the caller's.
        let a = unsafe { load(a.wrapping_add(at)) };
        // SAFETY: as above.
        let b = unsafe { load(b.wrapping_add(at)) };
        if !equal(a, b) {
            return length.min(at + first(a, b, false));
        }
        at += SIZE;
    }
    length
}

/// Pieces of text, and room behind them that every load may reach.
const PIECES: usize = 1024;
const BYTES: usize = PIECES * 1024;

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let mut random = Random(11);
    let [text, twin, other] = [0; 3].map(|_| room.take::<u8>(BYTES + 128));
    let pieces = room.take::<u32>(PIECES + 1);
    // Most are short: half below 24 bytes, one in eight up to some hundred, one in 64 up to 4,000.
    let mut end = 0u32;
    for piece in pieces.iter_mut() {
        *piece = end;
        let most = match random.next() % 64 {
            0 => 4000,
            1..8 => 400,
            8..24 => 64,
            _ => 24,
        };
        end = (end + (random.next() % most) as u32 + 1).min(BYTES as u32);
    }
    for byte in &mut text[..end as usize] {
        *byte = b'a' + (random.next() % 26) as u8;
    }
    // A zero ends each.
    for &at in &pieces[1..] {
        text[at as usize - 1] = 0;
    }
    // The same again, but for one byte in a hundred.
    for (twin, byte) in twin.iter_mut().zip(&text[..end as usize]) {
        *twin = byte ^ u8::from(random.next() % 100 == 0);
    }
    let mut result = 0u64;
    for turn in 0..1_200 {
        let mut to = turn % 32;
        for piece in pieces.array_windows::<2>() {
            let [start, end] = piece.map(|at| at as usize);
            let (from, twin) = (text[start..].as_ptr(), twin[start..].as_ptr());
            let there = other[to..].as_mut_ptr();
            // SAFETY: the zero that ends the piece, with 128 bytes behind the last.
            let length = unsafe { find(from, 0) };
            // SAFETY: the piece with its zero, and as much room, as `to` is at most 32 ahead of it.
            unsafe { copy(there, from, length + 1) };
            // SAFETY: as above.
            let same = unsafe { compare(from, twin, length + 1) };
            // SAFETY: as above.
            unsafe { fill(there, b' ', length) };
            result = result
                .rotate_left(5)
                .wrapping_add((length + same * 3 + end - start) as u64)
                ^ u64::from(other[to]);
            to += length + 1;
        }
    }
    // Spaces are all that is left of the copies above, so once more without them, and every byte counts.
    let mut to = 0;
    for piece in pieces.array_windows::<2>() {
        let [start, end] = piece.map(|at| at as usize);
        // SAFETY: a piece with its zero, or nothing, and no longer than the text, which has as much room there.
        unsafe {
            copy(
                other[to..].as_mut_ptr(),
                text[start..].as_ptr(),
                end - start,
            )
        };
        to += end - start;
    }
    other[..to].iter().fold(result, |result, &byte| {
        result.rotate_left(5).wrapping_add(u64::from(byte))
    })
}
