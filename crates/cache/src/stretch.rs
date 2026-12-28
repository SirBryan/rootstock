//! Room in one piece, for a unit that is longer than any piece that is free.
//!
//! The units of a page were made at different times, so they lie all over the area, and dropping the oldest pages leaves short pieces
//! everywhere: a long one comes about when nearly everything is gone. So whoever needs one has those units go that lie next to each
//! other, whatever their pages, in the next stretch of the area that is long enough. It begins where the last one ended, so that it's not
//! always the same ones that go. Until its maker comes for it, it is held for it, or others would take a piece out of it, and whoever
//! comes back late would find it too short each time: see [`Extents::hold`](crate::extents::Extents::hold). Of many stretches to take the one with the fewest units, or with those that sleep, saves nothing: they
//! are all alike.

use core::ops::Range;

use crate::lock::Guard;
use crate::x86::Guesses;
use crate::{BITE, Block, Cache, GRAIN, Inner, Key, Moment, Why};

/// So many units and free pieces are looked at for a stretch: some hundred microseconds, and enough for the smallest units in 256 KiB.
const LOOKED: usize = 1 << 12;
/// So often a stretch is looked for of which nobody takes a piece while it is found.
const TAKEN: usize = 8;
/// The search goes on so far behind a place that somebody is about to use.
const FURTHER: u32 = 4096;

impl Cache {
    /// Has the units go that are in the way of `len` bytes in one piece, and if little is free in all, the oldest pages too, so that not
    /// each unit needs this. Returns when that is free, or the lock if there is no such stretch.
    pub(crate) fn make_stretch<'a>(
        &'a self,
        mut inner: Guard<'a, Inner>,
        key: &Key,
        len: u32,
    ) -> Result<Moment, Guard<'a, Inner>> {
        let level = crate::level(key.ctx);
        let space = &self.spaces[level];
        if space.hold_free(len, *key) {
            return Ok(Moment::PAST);
        }
        let enough = u64::from(self.codes[level].len() >> BITE);
        let lacks = |inner: &Inner, _| space.free() + u64::from(inner.unfreed[level]) < enough;
        inner = self.cut_oldest(inner, level..level + 1, Why::Code, lacks);
        let Some(Range { start, end }) = self.hold_stretch(&mut inner, level, key, len) else {
            return Err(inner);
        };
        let (mut at, mut went) = (start, 0);
        while at < end {
            let Some((to, whose)) = inner.part_at(level, at) else {
                break;
            };
            at = to;
            if let Some(slot) = whose.filter(|&slot| inner.slots[slot].live) {
                let before = inner.unfreed[level];
                self.cut_one(&mut inner, slot);
                went += u64::from(inner.unfreed[level] - before);
                inner = inner.give_way();
            }
        }
        inner.note_go(len.into(), went);
        Ok(self.all_free(&inner))
    }

    /// The next stretch, held for a page.
    fn hold_stretch(
        &self,
        inner: &mut Inner,
        level: usize,
        key: &Key,
        len: u32,
    ) -> Option<Range<u32>> {
        let space = &self.spaces[level];
        space.let_go(Some((key, len)));
        for _ in 0..TAKEN {
            let stretch = inner.next_stretch(level, len).or_else(|| {
                // It may all be held for some who never came.
                space.let_go(None);
                inner.next_stretch(level, len)
            })?;
            let its = stretch.start..stretch.start + len.next_multiple_of(GRAIN);
            space.hold(*key, its.clone());
            // Without this lock somebody may have taken a piece of it meanwhile.
            if inner.is_known(level, its) {
                return Some(stretch);
            }
        }
        space.let_go(Some((key, len)));
        None
    }

    /// Cuts off one unit for its room.
    fn cut_one(&self, inner: &mut Inner, slot: u32) {
        let unit = inner.placed.of(slot);
        if unit.region.is_some() {
            inner.cut_region(slot);
            inner.gone[Why::Code as usize] += 1;
            return self.retire_regions(inner);
        }
        self.cut(inner, unit.key(), Some(slot), Why::Code);
    }
}

impl Inner {
    /// Counts a call of [`Cache::make_room`] by the bytes that were asked for and those that went.
    pub(crate) fn note_go(&mut self, asked: u64, went: u64) {
        if went > self.largest_go[1] {
            self.largest_go = [asked, went];
        }
    }

    /// The part of the area that begins at a place or goes on there: where it ends, and the slot of whose it is, unless it's free. `None`:
    /// nobody knows, as somebody is about to place something there.
    fn part_at(&self, level: usize, at: u32) -> Option<(u32, Option<u32>)> {
        if let Some(len) = self.code[level].space.free_at(at) {
            return Some((at + len, None));
        }
        let slot = self.placed.last_at(level, at)?;
        let unit = self.placed.get(slot)?;
        if crate::level(unit.key().ctx) != level {
            return None;
        }
        let own = (unit.memory(), self.slots[slot].len);
        let gates = self.blocks(level, slot).map(|block| (block, Block::LEN));
        let guesses = self.guess_blocks(slot).map(|block| (block, Guesses::LEN));
        let mut all = core::iter::once(own).chain(gates).chain(guesses);
        let end = all.find_map(|(from, len)| {
            let to = from + len.next_multiple_of(GRAIN);
            (from..to).contains(&at).then_some(to)
        });
        Some((end?, Some(slot)))
    }

    /// Whether all of a part of the area is units' or free.
    fn is_known(&self, level: usize, part: Range<u32>) -> bool {
        let mut at = part.start;
        while at < part.end {
            let Some((to, _)) = self.part_at(level, at) else {
                return false;
            };
            at = to;
        }
        true
    }

    /// At least `len` bytes in one piece, all of them units' or free and held for nobody, behind the last ones that this returned.
    fn next_stretch(&mut self, level: usize, len: u32) -> Option<Range<u32>> {
        let end = self.code[level].area.len() / GRAIN * GRAIN;
        let mut at = self.swept[level];
        let mut start = at;
        for _ in 0..LOOKED {
            if at >= end {
                (start, at) = (0, 0);
            }
            match self.part_at(level, at) {
                Some((to, _)) => at = to,
                None => {
                    at += FURTHER;
                    start = at;
                }
            }
            if at - start >= len {
                if let Some(end) = self.code[level].space.held_in(&(start..at)) {
                    (start, at) = (end, end);
                    continue;
                }
                self.swept[level] = at;
                return Some(start..at);
            }
        }
        None
    }
}
