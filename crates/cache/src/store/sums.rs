//! What a page's units are looked up by, and what says that the file's bytes are as they were written. A hot path: each new
//! unit of a page that has none asks for the first, and then for the second of each of its records.

use core::array::from_fn;

/// A number for a page's words. Two pages with the same one are taken for each other when units are looked for,
/// and then the words that each unit was made from decide. So it is to be quick, and need not withstand somebody
/// who looks for such pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PageDigest(pub u64);

/// Odd numbers with their bits at random: the first digits of pi after the point.
const MIX: [u64; 4] = [
    0x243f_6a88_85a3_08d3,
    0x1319_8a2e_0370_7345,
    0xa409_3822_299f_31d1,
    0x082e_fa98_ec4e_6c89,
];
/// Words that the four sums take in at once, so that no multiplication waits for the one before.
const BLOCK: usize = 16;

impl PageDigest {
    /// That of these words.
    #[must_use]
    pub fn of(words: &[u32]) -> PageDigest {
        let (blocks, rest) = words.as_chunks::<BLOCK>();
        let mut last = [0; BLOCK];
        last[..rest.len()].copy_from_slice(rest);
        let last = (!rest.is_empty()).then_some(last);
        PageDigest(mix(words.len(), blocks.iter().copied().chain(last)))
    }
}

/// What the bytes of a part of the file have to add up to, at `place` in it. It is to notice what disks and machines that
/// stop do: zeros, an end that is missing, old bytes, bytes of another place. By chance one in 2^64 of these passes.
pub(crate) fn sum(place: u64, bytes: &[u8]) -> u64 {
    let (blocks, rest) = bytes.as_chunks::<{ 4 * BLOCK }>();
    let mut last = [0; 4 * BLOCK];
    last[..rest.len()].copy_from_slice(rest);
    let last = (!rest.is_empty()).then_some(last);
    let words = |block: [u8; 4 * BLOCK]| {
        let words = block.as_chunks::<4>().0;
        from_fn(|at| u32::from_le_bytes(words[at]))
    };
    let blocks = blocks.iter().copied().chain(last).map(words);
    fold(mix(bytes.len(), blocks), place ^ MIX[1])
}

fn mix(len: usize, blocks: impl Iterator<Item = [u32; BLOCK]>) -> u64 {
    // Each lane begins with another number than it mixes with, or its first words could change places.
    let mut sums = MIX;
    sums.rotate_left(1);
    for block in blocks {
        let (four, _) = block.as_chunks::<4>();
        for ((sum, mix), &[a, b, c, d]) in sums.iter_mut().zip(MIX).zip(four) {
            *sum = fold(*sum ^ two(a, b), mix ^ two(c, d));
        }
    }
    let whole = |all, sum| fold(all ^ sum, MIX[0]);
    sums.into_iter().fold(len as u64, whole)
}

const fn two(low: u32, high: u32) -> u64 {
    low as u64 | (high as u64) << 32
}

/// Both halves of the product, so that each bit of either changes many, and both factors, as a product with 0 says nothing
/// of the other.
const fn fold(a: u64, b: u64) -> u64 {
    let product = a as u128 * b as u128;
    product as u64 ^ (product >> 64) as u64 ^ a ^ b
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeSet;
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;

    const WORDS: usize = 4096;

    #[test]
    fn pages_that_differ_in_little_have_different_digests() {
        let full: Vec<u32> = (0..WORDS as u32)
            .map(|n| n.wrapping_mul(0x9e37_79b9))
            .collect();
        let mut all = BTreeSet::new();
        let mut count = 0;
        for page in [vec![0; WORDS], vec![u32::MAX; WORDS], full] {
            all.insert(PageDigest::of(&page));
            count += 1;
            // Each bit of some words, and some bits of each.
            for at in 0..WORDS {
                let bits = if at < 32 { 0..32 } else { at % 32..at % 32 + 1 };
                for bit in bits {
                    let mut other = page.clone();
                    other[at] ^= 1 << bit;
                    all.insert(PageDigest::of(&other));
                    count += 1;
                }
            }
        }
        assert_eq!(all.len(), count);
    }

    #[test]
    fn the_same_words_in_another_order_have_another_digest() {
        let page: Vec<u32> = (1..=WORDS as u32).collect();
        let mut all = BTreeSet::new();
        for by in 0..WORDS {
            let mut other = page.clone();
            other.rotate_left(by);
            all.insert(PageDigest::of(&other));
        }
        for by in [1, 2, 4, 16] {
            let mut other = page.clone();
            other.swap(0, by);
            all.insert(PageDigest::of(&other));
        }
        assert_eq!(all.len(), WORDS + 4);
    }

    #[test]
    fn what_is_damaged_has_another_sum() {
        for len in [1, 63, 64, 65, 200, 4096] {
            let bytes: Vec<u8> = (0..len).map(|at| (at * 7 + 1) as u8).collect();
            let mut all = BTreeSet::from([sum(5, &bytes), sum(6, &bytes)]);
            let mut count = 2;
            let mut add = |damaged: &[u8]| {
                if damaged != bytes {
                    all.insert(sum(5, damaged));
                    count += 1;
                }
                assert_eq!(all.len(), count, "{len}");
            };
            for at in 0..len {
                for by in [1, 0x80, 0xff] {
                    let mut other = bytes.clone();
                    other[at] ^= by;
                    add(&other);
                }
                add(&bytes[..at]);
            }
            // Zeros from there on, as far as that is not one of the above.
            for at in (0..len.saturating_sub(1)).step_by(16) {
                let mut other = bytes.clone();
                other[at..].fill(0);
                add(&other);
            }
        }
        assert_ne!(sum(0, &[1]), sum(0, &[1, 0]));
    }

    #[test]
    fn nothing_is_lost_behind_a_factor_that_is_zero() {
        // The first factor of the first lane, then of the second.
        for lane in 0..2 {
            let mut page = [0_u32; WORDS];
            let zero = MIX[lane + 1];
            page[lane * 4..][..2].copy_from_slice(&[zero as u32, (zero >> 32) as u32]);
            let mut other = page;
            other[lane * 4 + 2] = 1;
            assert_ne!(PageDigest::of(&page), PageDigest::of(&other));
        }
    }

    #[test]
    fn how_many_words_there_are_counts() {
        let lens = [0, 1, 2, 15, 16, 17, 1024, WORDS];
        let all = lens.map(|len| PageDigest::of(&vec![0; len]));
        assert_eq!(BTreeSet::from(all).len(), lens.len());
    }
}
