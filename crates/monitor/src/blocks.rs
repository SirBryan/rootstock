//! What a `TLBI` for some addresses drops besides the pages there.
//!
//! [`Blocks`]: which ARM code came from mappings larger than a page.
//! //! A `TLBI` for one address drops the whole mapping that the address is in. The code cache knows its
//! units by their pages, and once the mapping is gone nobody can say how large it was. So whoever
//! copies code notes the mapping's size first, for a range of addresses at once, and a `TLBI` takes
//! in as much as was ever noted there. Too much only costs a translation.
//!
//! [`Alone`]: where programs have code from global mappings as their own. A `TLBI` for an address and one ASID drops a
//! global mapping there too, whatever the ASID. Code that programs share is looked at then in any case. But some of it
//! is kept with the program's own code, by its ASID, and nothing tells it from the rest there. So where that was ever
//! noted, a `TLBI` for one ASID drops the code of all.
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering::*, fence};

use crate::lock::step;

/// A note is for 32 MiB, the largest mapping below 1 GiB, and for all others with the same hash.
const PART_BITS: u32 = 25;
const PARTS_BITS: u32 = 12;

pub(crate) struct Blocks {
    parts: [AtomicU8; 1 << PARTS_BITS],
    /// The largest of all.
    most: AtomicU8,
}

impl Blocks {
    pub(crate) const fn new() -> Blocks {
        Blocks {
            parts: [const { AtomicU8::new(0) }; 1 << PARTS_BITS],
            most: AtomicU8::new(0),
        }
    }

    fn part(&self, va: u64) -> &AtomicU8 {
        let hash = (va >> PART_BITS).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        &self.parts[(hash >> (64 - PARTS_BITS)) as usize]
    }

    /// Notes that code at `va` is about to be used from a mapping of `1 << bits` bytes. False if that is
    /// news: then the walk that found it may be older than a `TLBI` that did not know, and has to be
    /// done again.
    pub(crate) fn note(&self, va: u64, bits: u32) -> bool {
        // Before the walk that counts, and seen by all.
        let known = u32::from(self.part(va).fetch_max(bits as u8, SeqCst)) >= bits;
        known & (u32::from(self.most.fetch_max(bits as u8, SeqCst)) >= bits)
    }

    /// The addresses whose code a `TLBI` for `first..=last` may be about.
    pub(crate) fn around(&self, first: u64, last: u64) -> (u64, u64) {
        // The ARM tables' change is seen by all before the notes are read.
        fence(SeqCst);
        let most = u32::from(self.most.load(SeqCst));
        let bits = |va| {
            if most > PART_BITS {
                most
            } else {
                u32::from(self.part(va).load(SeqCst))
            }
        };
        let below = |bits| (1u64 << bits) - 1;
        (first & !below(bits(first)), last | below(bits(last)))
    }
}

/// A note is for 32 MiB, and for all others with the same hash.
pub(crate) struct Alone([AtomicU64; (1 << PARTS_BITS) / 64]);

impl Alone {
    pub(crate) const fn new() -> Alone {
        Alone([const { AtomicU64::new(0) }; (1 << PARTS_BITS) / 64])
    }

    fn part(&self, part: u64) -> (&AtomicU64, u64) {
        let hash = part.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - PARTS_BITS);
        (&self.0[(hash / 64) as usize], 1 << (hash % 64))
    }

    /// Notes that a program is about to have code from a global mapping at `va` as its own. False if that is news, and
    /// then the walk has to be done again, as for [`Blocks::note`].
    pub(crate) fn note(&self, va: u64) -> bool {
        let (word, bit) = self.part(va >> PART_BITS);
        step();
        word.fetch_or(bit, SeqCst) & bit != 0
    }

    /// Whether some program may have such code at one of these addresses. After [`Blocks::around`], which has the ARM
    /// tables' change seen by all first.
    pub(crate) fn is_any(&self, first: u64, last: u64) -> bool {
        let (first, last) = (first >> PART_BITS, last >> PART_BITS);
        step();
        last - first >= 1 << PARTS_BITS
            || (first..=last).any(|part| {
                let (word, bit) = self.part(part);
                word.load(SeqCst) & bit != 0
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tlbi_finds_where_programs_have_global_code_as_their_own() {
        let alone = Alone::new();
        let at = 0x1_8000_4000;
        assert!(!alone.is_any(0, at + (1 << 30)));
        assert!(!alone.note(at), "news");
        assert!(alone.note(at + 0x4000));
        assert!(alone.is_any(at, at));
        assert!(alone.is_any(0, at + (1 << 30)));
        assert!(!alone.is_any(at + (1 << 25), at + (1 << 25)));
        assert!(alone.is_any(0, u64::MAX >> 9), "too many to look at each");
    }

    #[test]
    fn a_drop_takes_in_the_whole_mapping_that_code_came_from() {
        let blocks = Blocks::new();
        let at = 0xffff_8000_0123_4000;
        assert_eq!(blocks.around(at, at + 0x3fff), (at, at + 0x3fff));
        assert!(!blocks.note(at, 21), "news");
        assert!(blocks.note(at, 21));
        assert!(blocks.note(at + (1 << 21), 16));
        let start = 0xffff_8000_0120_0000;
        assert_eq!(blocks.around(at, at + 1), (start, start + 0x1f_ffff));
        assert_eq!(
            blocks.around(at, at + (1 << 21)),
            (start, start + 0x3f_ffff)
        );
        let far = at + (1 << 30);
        assert_eq!(blocks.around(far, far), (far, far), "another part");
        // One of 1 GiB is in many parts, so it counts for all.
        assert!(!blocks.note(at, 30));
        assert_eq!(
            blocks.around(far, far),
            (0xffff_8000_4000_0000, 0xffff_8000_7fff_ffff)
        );
    }
}
