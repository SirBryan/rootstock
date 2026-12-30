//! Which parts of an area are free.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::ops::Range;

use image::GRAIN;

use crate::Key;

/// So many ranges are held at most: one for each vCPU, and some that nobody came back for.
const HELD: usize = 16;

/// Blocks of a unit's that aren't in its own memory, as those of its gates, lie together in pieces of this length, 64 grains. Among units each would be in
/// the way of one that needs a long piece, and the unit that it is of would go for it. A large unit has dozens of them.
const SHELF: u32 = 64 * GRAIN;
/// With less memory there are none.
const LEAST: u32 = 64 * SHELF;
/// So many shelves, or free ranges for a new one, are looked at for a block.
const LOOKS: usize = 4;

/// Free ranges, joined with their neighbours, handed out smallest fit first.
pub(crate) struct Extents {
    /// Offset to length.
    by_offset: BTreeMap<u32, u32>,
    /// (Length, offset).
    by_len: BTreeSet<(u32, u32)>,
    /// Bytes in them, and on the shelves.
    free: u64,
    /// Where they begin, and which of their grains are taken. One of which none is, is no shelf any more.
    shelves: BTreeMap<u32, u64>,
    /// Those of which some are free.
    open: BTreeSet<u32>,
    has_shelves: bool,
    /// What is free there, or will be, is for a unit of this page and of this length, and goes to nobody else. The oldest first.
    held: Vec<(Key, Range<u32>)>,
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
            shelves: BTreeMap::new(),
            open: BTreeSet::new(),
            has_shelves: len >= LEAST,
            held: Vec::new(),
        };
        let len = len / GRAIN * GRAIN;
        if len > 0 {
            extents.insert(0, len);
        }
        extents
    }

    /// How many ranges it is in, and shelves.
    pub(crate) fn ranges(&self) -> usize {
        self.by_offset.len() + self.shelves.len()
    }

    /// All that is free.
    pub(crate) fn free(&self) -> u64 {
        self.free
    }

    /// How far it is free from here on, if it is.
    pub(crate) fn free_at(&self, at: u32) -> Option<u32> {
        if let Some((shelf, taken)) = self.shelf_of(at) {
            let further = taken >> ((at - shelf) / GRAIN);
            let end = SHELF.min(at - shelf + further.trailing_zeros() * GRAIN);
            return Some(shelf + end - at).filter(|&len| len > 0);
        }
        let (&from, &len) = self.by_offset.range(..=at).next_back()?;
        (from + len).checked_sub(at).filter(|&len| len > 0)
    }

    /// Holds what [`take`](Extents::take) would find for a page now, if there is something.
    pub(crate) fn hold_free(&mut self, len: u32, whose: Key) -> bool {
        let Some(len) = grains(len) else {
            return false;
        };
        let at = self.find(len, Some(&whose));
        if let Some(at) = at {
            self.hold(whose, at..at + len);
        }
        at.is_some()
    }

    /// Some bytes for a page, out of what is held for so many of it if there is something, and out of what is held for nobody if not.
    pub(crate) fn take(&mut self, len: u32, whose: Option<&Key>) -> Option<u32> {
        let len = grains(len)?;
        let at = self.find(len, whose)?;
        let (&from, &found) = self.by_offset.range(..=at).next_back()?;
        self.remove(from, found);
        if at > from {
            self.insert(from, at - from);
        }
        let (end, all) = (at + len, from + found);
        if all > end {
            self.insert(end, all - end);
        }
        Some(at)
    }

    /// Some bytes for a block, on a shelf if there is one or room for one.
    pub(crate) fn take_small(&mut self, len: u32) -> Option<u32> {
        let len = grains(len)?;
        let count = len / GRAIN;
        // Where so many in a row are free.
        let gap = |taken: u64| {
            let first = (1..count).fold(!taken, |all, n| all & (!taken >> n));
            (first != 0).then(|| first.trailing_zeros())
        };
        let is_held = |shelf: u32| self.held_in(&(shelf..shelf + SHELF)).is_some();
        // The last ones first, so that they stay together, and those before them get empty.
        let last = self.open.iter().rev().filter(|&&shelf| !is_held(shelf));
        let found = last
            .take(LOOKS)
            .find_map(|&shelf| Some((shelf, gap(self.shelves[&shelf])?)));
        let Some((shelf, n)) = found.or_else(|| Some((self.new_shelf()?, 0))) else {
            return self.take(len, None);
        };
        let taken = self.shelves.entry(shelf).or_default();
        *taken |= (u64::MAX >> (u64::BITS - count)) << n;
        if *taken == u64::MAX {
            self.open.remove(&shelf);
        }
        self.free -= u64::from(len);
        Some(shelf + n * GRAIN)
    }

    /// At the end of the longest free range, as units come to its start.
    fn new_shelf(&mut self) -> Option<u32> {
        let long = self.by_len.range((SHELF, 0)..).rev().take(LOOKS);
        let mut ends = long.map(|&(len, from)| (from, len, from + len - SHELF));
        let (from, len, at) =
            ends.find(|&(.., at)| self.has_shelves && self.held_in(&(at..at + SHELF)).is_none())?;
        self.remove(from, len);
        if at > from {
            self.insert(from, at - from);
        }
        self.shelves.insert(at, 0);
        self.open.insert(at);
        self.free += u64::from(SHELF);
        Some(at)
    }

    /// The shelf that a place is on, and which of its grains are taken.
    fn shelf_of(&self, at: u32) -> Option<(u32, u64)> {
        let (&shelf, &taken) = self.shelves.range(..=at).next_back()?;
        (at - shelf < SHELF).then_some((shelf, taken))
    }

    /// Where the shelves end that lie one behind the other from the one on that a place is on.
    pub(crate) fn shelves_at(&self, at: u32) -> Option<u32> {
        let (first, _) = self.shelf_of(at)?;
        let ends = self
            .shelves
            .range(first..)
            .zip((first..).step_by(SHELF as usize));
        let (last, _) = ends.take_while(|((at, _), next)| *at == next).last()?;
        Some(last.0 + SHELF)
    }

    fn find(&self, len: u32, whose: Option<&Key>) -> Option<u32> {
        let is_its = |held: &&(Key, Range<u32>)| {
            let (key, Range { start, end }) = held;
            whose == Some(key) && end - start == len && self.free_at(*start) >= Some(len)
        };
        if let Some((_, range)) = self.held.iter().find(is_its) {
            return Some(range.start);
        }
        // Few are passed by, as few are held.
        let mut fit = self.by_len.range((len, 0)..);
        fit.find_map(|&(found, from)| {
            let mut at = from;
            while let Some(end) = self.held_in(&(at..at + len)) {
                at = end;
                if from + found < at + len {
                    return None;
                }
            }
            Some(at)
        })
    }

    /// Where something ends that is held for somebody and lies in a range at least in part.
    pub(crate) fn held_in(&self, range: &Range<u32>) -> Option<u32> {
        let is_in = |held: &Range<u32>| held.start < range.end && range.start < held.end;
        let mut held = self.held.iter().map(|(_, held)| held);
        held.find(|held| is_in(held)).map(|held| held.end)
    }

    /// Holds a range for a unit of a page that is as long, whether it's free already or not, and no other one any more. Nobody has to come for it: what was held first is let go for others.
    pub(crate) fn hold(&mut self, whose: Key, range: Range<u32>) {
        self.let_go(Some((&whose, range.end - range.start)));
        if self.held.len() == HELD {
            self.held.remove(0);
        }
        self.held.push((whose, range));
    }

    /// Holds nothing any more for units of a page and a length, or for anyone.
    pub(crate) fn let_go(&mut self, whose: Option<(&Key, u32)>) {
        let Some((key, len)) = whose else {
            return self.held.clear();
        };
        let len = grains(len);
        self.held
            .retain(|(its, held)| its != key || Some(held.end - held.start) != len);
    }

    /// Whether a range is held for units of a page and a length.
    pub(crate) fn is_held(&self, len: u32, whose: &Key) -> bool {
        let len = grains(len);
        let mut held = self.held.iter();
        held.any(|(its, held)| its == whose && Some(held.end - held.start) == len)
    }

    /// How many ranges are held.
    pub(crate) fn held(&self) -> usize {
        self.held.len()
    }

    /// Gives back what `take(len)` returned, or `take_small(len)`.
    pub(crate) fn give(&mut self, mut at: u32, len: u32) {
        let mut len = len.max(1).next_multiple_of(GRAIN);
        if let Some((shelf, taken)) = self.shelf_of(at) {
            let its = (u64::MAX >> (u64::BITS - len / GRAIN)) << ((at - shelf) / GRAIN);
            assert!(taken & its == its, "a block was given back twice");
            self.free += u64::from(len);
            if taken != its {
                self.shelves.insert(shelf, taken & !its);
                self.open.insert(shelf);
                return;
            }
            self.shelves.remove(&shelf);
            self.open.remove(&shelf);
            self.free -= u64::from(SHELF);
            (at, len) = (shelf, SHELF);
        }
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

    /// The free ranges, each with its length, in order, and then those on shelves.
    #[cfg(all(test, not(feature = "orders")))]
    pub(crate) fn all(&self) -> impl Iterator<Item = (u32, u32)> {
        let grains = |shelf: u32| (0..SHELF / GRAIN).map(move |n| shelf + n * GRAIN);
        let is_free = |&at: &u32| self.free_at(at).is_some();
        let on_shelves = self.open.iter().flat_map(move |&shelf| grains(shelf));
        let on_shelves = on_shelves.filter(is_free).map(|at| (at, GRAIN));
        let others = self.by_offset.iter().map(|(&at, &len)| (at, len));
        others.chain(on_shelves)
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
    use crate::Ctx;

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
            let taken = [(); 3].map(|()| extents.take(GRAIN, None).unwrap());
            assert_eq!(extents.take(1, None), None);
            for index in order {
                extents.give(taken[index], GRAIN);
            }
            assert_eq!(extents.take(3 * GRAIN, None), Some(0));
        }
    }

    #[test]
    fn the_smallest_range_that_fits_is_taken() {
        let mut extents = Extents::new(10 * GRAIN);
        let big = extents.take(4 * GRAIN, None).unwrap();
        extents.take(1, None).unwrap();
        let small = extents.take(GRAIN + 1, None).unwrap();
        extents.take(3 * GRAIN, None).unwrap();
        extents.give(big, 4 * GRAIN);
        extents.give(small, GRAIN + 1);
        assert_eq!(extents.take(2 * GRAIN, None), Some(small));
        assert_eq!(extents.take(u32::MAX, None), None);
    }

    #[test]
    fn blocks_lie_together_and_leave_whole_ranges_behind() {
        let mut extents = Extents::new(LEAST);
        let mut units = Vec::new();
        let mut blocks = Vec::new();
        for n in 0..100 {
            units.push(extents.take(3 * GRAIN, None).unwrap());
            let len = (1 + n % 2) * GRAIN;
            blocks.push((extents.take_small(len).unwrap(), len));
        }
        assert_eq!(extents.free(), u64::from(LEAST - 450 * GRAIN));
        assert!(
            units
                .iter()
                .enumerate()
                .all(|(n, &at)| at == n as u32 * 3 * GRAIN)
        );
        // 150 grains, on three shelves at the end.
        let first = LEAST - 3 * SHELF;
        assert!(blocks.iter().all(|&(at, _)| at >= first));
        assert_eq!(extents.shelves_at(first + GRAIN), Some(LEAST));
        assert_eq!(extents.shelves_at(first - 1), None);
        let (last, len) = blocks[99];
        assert_eq!(extents.free_at(last), None);
        extents.give(last, len);
        assert!(extents.free_at(last) >= Some(len));
        assert_eq!(extents.take_small(len), Some(last));
        for (at, len) in blocks {
            extents.give(at, len);
        }
        for at in units {
            extents.give(at, 3 * GRAIN);
        }
        assert_eq!((extents.ranges(), extents.free()), (1, u64::from(LEAST)));
        // Where there is no range for a shelf, or too little memory for any, a block is where a unit could be.
        extents.take(LEAST - SHELF + GRAIN, None).unwrap();
        assert_eq!(extents.take_small(GRAIN), Some(LEAST - SHELF + GRAIN));
        assert_eq!(Extents::new(LEAST - GRAIN).take_small(GRAIN), Some(0));
    }

    #[test]
    fn what_is_held_for_a_page_goes_to_nobody_else() {
        let key = |va_page| Key {
            va_page,
            frame: 0,
            ctx: Ctx(0),
        };
        let mut extents = Extents::new(10 * GRAIN);
        let all = extents.take(10 * GRAIN, None).unwrap();
        extents.hold(key(1), 2 * GRAIN..6 * GRAIN);
        extents.give(all, 10 * GRAIN);
        // Four of ten are held, with two in front of them and four behind.
        assert!(!extents.hold_free(5 * GRAIN, key(2)));
        assert_eq!(extents.take(3 * GRAIN, Some(&key(2))), Some(6 * GRAIN));
        assert_eq!(extents.take(GRAIN, None), Some(9 * GRAIN));
        assert_eq!(extents.take(2 * GRAIN, None), Some(0));
        assert_eq!(
            (extents.take(1, None), extents.free()),
            (None, u64::from(4 * GRAIN))
        );
        assert_eq!(extents.take(4 * GRAIN, Some(&key(1))), Some(2 * GRAIN));
        // If its unit isn't placed there after all it is still held for it.
        extents.give(2 * GRAIN, 4 * GRAIN);
        assert_eq!(extents.take(1, None), None);
        extents.let_go(Some((&key(1), GRAIN)));
        assert_eq!(extents.take(GRAIN, Some(&key(1))), None);
        extents.let_go(Some((&key(1), 4 * GRAIN)));
        assert_eq!(extents.take(GRAIN, None), Some(2 * GRAIN));
        // Those that nobody comes for don't pile up.
        for page in 0..2 * HELD as u64 {
            extents.hold(key(page), 0..GRAIN);
        }
        assert_eq!(extents.held(), HELD);
    }
}
