//! Which parts of an area are free.

use alloc::collections::{BTreeMap, BTreeSet};

use image::GRAIN;

/// Free ranges, joined with their neighbours, handed out smallest fit first.
pub(crate) struct Extents {
    /// Offset to length.
    by_offset: BTreeMap<u32, u32>,
    /// (Length, offset).
    by_len: BTreeSet<(u32, u32)>,
    /// Bytes in them.
    free: u64,
}

/// `len` rounded up to whole grains.
fn grains(len: u32) -> Option<u32> {
    len.max(1).checked_next_multiple_of(GRAIN)
}

impl Extents {
    /// `len` free bytes from offset 0.
    pub(crate) fn new(len: u32) -> Extents {
        let mut extents = Extents {
            by_offset: BTreeMap::new(),
            by_len: BTreeSet::new(),
            free: 0,
        };
        let len = len / GRAIN * GRAIN;
        if len > 0 {
            extents.insert(0, len);
        }
        extents
    }

    /// How many ranges it is in.
    pub(crate) fn ranges(&self) -> usize {
        self.by_offset.len()
    }

    /// All that is free.
    pub(crate) fn free(&self) -> u64 {
        self.free
    }

    /// How far it is free from here on, if it is.
    pub(crate) fn free_at(&self, at: u32) -> Option<u32> {
        let (&from, &len) = self.by_offset.range(..=at).next_back()?;
        (from + len).checked_sub(at).filter(|&len| len > 0)
    }

    /// The bytes of the largest range.
    pub(crate) fn largest(&self) -> u32 {
        self.by_len.last().map_or(0, |&(len, _)| len)
    }

    pub(crate) fn take(&mut self, len: u32) -> Option<u32> {
        let len = grains(len)?;
        let &(found, at) = self.by_len.range((len, 0)..).next()?;
        self.remove(at, found);
        if found > len {
            self.insert(at + len, found - len);
        }
        Some(at)
    }

    /// Gives back what `take(len)` returned.
    pub(crate) fn give(&mut self, mut at: u32, len: u32) {
        let mut len = len.max(1).next_multiple_of(GRAIN);
        if let Some((&before, &its_len)) = self.by_offset.range(..at).next_back() {
            assert!(before + its_len <= at, "a range was given back twice");
            if before + its_len == at {
                self.remove(before, its_len);
                (at, len) = (before, len + its_len);
            }
        }
        if let Some((&after, &its_len)) = self.by_offset.range(at..).next() {
            assert!(at + len <= after, "a range was given back twice");
            if at + len == after {
                self.remove(after, its_len);
                len += its_len;
            }
        }
        self.insert(at, len);
    }

    fn insert(&mut self, at: u32, len: u32) {
        self.by_offset.insert(at, len);
        self.by_len.insert((len, at));
        self.free += u64::from(len);
    }

    fn remove(&mut self, at: u32, len: u32) {
        self.by_offset.remove(&at);
        self.by_len.remove(&(len, at));
        self.free -= u64::from(len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_given_back_join_in_any_order() {
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let mut extents = Extents::new(3 * GRAIN);
            let taken = [(); 3].map(|()| extents.take(GRAIN).unwrap());
            assert_eq!(extents.take(1), None);
            for index in order {
                extents.give(taken[index], GRAIN);
            }
            assert_eq!(extents.take(3 * GRAIN), Some(0));
        }
    }

    #[test]
    fn the_smallest_range_that_fits_is_taken() {
        let mut extents = Extents::new(10 * GRAIN);
        let big = extents.take(4 * GRAIN).unwrap();
        extents.take(1).unwrap();
        let small = extents.take(GRAIN + 1).unwrap();
        extents.take(3 * GRAIN).unwrap();
        extents.give(big, 4 * GRAIN);
        extents.give(small, GRAIN + 1);
        assert_eq!(extents.take(2 * GRAIN), Some(small));
        assert_eq!(extents.take(u32::MAX), None);
    }
}
