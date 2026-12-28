//! The monitor's memory in 4 KiB frames: a buddy allocator over one span of guest-physical addresses.
//!
//! It keeps physical addresses only, and reaches the memory through `reach`, so it stands as it is when the monitor moves
//! from the VMM's page tables to its own.

use core::ops::Range;

pub(crate) const FRAME: u64 = 4096;
/// Blocks of up to 2^14 frames, 64 MiB.
const ORDERS: usize = 15;
const NONE: u64 = u64::MAX;
/// What `state` says of a frame that begins a free block, with the block's order in the low bits.
const FREE: u8 = 0x80;

/// A physical address as a pointer that may be used now.
pub(crate) type Reach = fn(u64) -> *mut u8;

pub(crate) struct Frames {
    /// Of the first frame given out, `span.start` plus the room for `state`.
    base: u64,
    count: u64,
    /// Physical address of one byte for each frame.
    state: u64,
    /// The first free block of each order; its first 16 bytes are the next and the one before.
    free: [u64; ORDERS],
    left: u64,
    /// The fewest that were ever left.
    least: u64,
}

impl Frames {
    pub(crate) const EMPTY: Frames = Frames {
        base: 0,
        count: 0,
        state: 0,
        free: [NONE; ORDERS],
        left: 0,
        least: 0,
    };

    /// # Safety
    /// `start..end`, whole frames, is memory nobody else uses, and `reach` works on all of it.
    pub(crate) unsafe fn new(start: u64, end: u64, reach: Reach) -> Frames {
        assert!(start.is_multiple_of(FRAME) && end.is_multiple_of(FRAME) && start < end);
        let all = (end - start) / FRAME;
        let states = all.div_ceil(FRAME);
        let count = all - states;
        let mut f = Frames {
            base: start + states * FRAME,
            count,
            state: start,
            ..Self::EMPTY
        };
        // SAFETY: the caller's; `states` frames have room for `count` bytes.
        unsafe { reach(start).write_bytes(0, count as usize) };
        let mut at = 0;
        while at < count {
            let fits = (count - at).ilog2() as usize;
            let order = (if at == 0 {
                ORDERS - 1
            } else {
                at.trailing_zeros() as usize
            })
            .min(fits)
            .min(ORDERS - 1);
            f.push(at, order, reach);
            at += 1 << order;
        }
        f.left = count;
        f.least = count;
        f
    }

    /// Frames not given out.
    pub(crate) fn left(&self) -> u64 {
        self.left
    }

    /// How many frames the largest block has. 0: none is left.
    pub(crate) fn largest(&self) -> u64 {
        let order = self.free.iter().rposition(|&first| first != NONE);
        order.map_or(0, |order| 1 << order)
    }

    /// The fewest that were left at any time.
    pub(crate) fn least(&self) -> u64 {
        self.least
    }

    fn state(&self, index: u64, reach: Reach) -> u8 {
        assert!(index < self.count);
        // SAFETY: `new` was given this memory, and the byte is one of the `count` there.
        unsafe { reach(self.state + index).read() }
    }

    fn set_state(&self, index: u64, state: u8, reach: Reach) {
        assert!(index < self.count);
        // SAFETY: as in `state`.
        unsafe { reach(self.state + index).write(state) };
    }

    /// The links in free block `index`: the next, and the one before.
    fn links(&self, index: u64, reach: Reach) -> [u64; 2] {
        assert!(index < self.count);
        // SAFETY: the frame is ours by `new`, free, and aligned.
        unsafe { reach(self.base + index * FRAME).cast::<[u64; 2]>().read() }
    }

    fn set_links(&self, index: u64, links: [u64; 2], reach: Reach) {
        assert!(index < self.count);
        // SAFETY: as in `links`.
        unsafe {
            reach(self.base + index * FRAME)
                .cast::<[u64; 2]>()
                .write(links)
        };
    }

    fn push(&mut self, index: u64, order: usize, reach: Reach) {
        let next = self.free[order];
        self.set_links(index, [next, NONE], reach);
        if next != NONE {
            self.set_links(next, [self.links(next, reach)[0], index], reach);
        }
        self.set_state(index, FREE | order as u8, reach);
        self.free[order] = index;
    }

    fn unlink(&mut self, index: u64, order: usize, reach: Reach) {
        let [next, before] = self.links(index, reach);
        if before == NONE {
            self.free[order] = next;
        } else {
            self.set_links(before, [next, self.links(before, reach)[1]], reach);
        }
        if next != NONE {
            self.set_links(next, [self.links(next, reach)[0], before], reach);
        }
        self.set_state(index, 0, reach);
    }

    /// The physical address of 2^`order` frames. They hold what was there before. Blocks are aligned to their size
    /// from `base`, not from 0.
    pub(crate) fn take(&mut self, order: usize, reach: Reach) -> Option<u64> {
        let at = self.cut(order, reach)?;
        self.least = self.least.min(self.left);
        Some(at)
    }

    fn cut(&mut self, order: usize, reach: Reach) -> Option<u64> {
        let from = (order..ORDERS).find(|&o| self.free[o] != NONE)?;
        let index = self.free[from];
        self.unlink(index, from, reach);
        for o in (order..from).rev() {
            self.push(index + (1 << o), o, reach);
        }
        self.left -= 1 << order;
        Some(self.base + index * FRAME)
    }

    /// The physical address of so many frames, any number. They hold what was there before, and are aligned to the next power of
    /// two from `base`.
    ///
    /// Where such a piece was before, small ones may have what was left of its block for long. So a hole of its size comes first: else each
    /// piece would break up one more block, until none is whole.
    pub(crate) fn take_some(&mut self, count: u64, reach: Reach) -> Option<u64> {
        let all = count.checked_next_power_of_two()?;
        if let Some(at) = self.take_hole(count, all, reach) {
            self.least = self.least.min(self.left);
            return Some(at);
        }
        let at = self.cut(all.ilog2() as usize, reach)?;
        for (first, order) in blocks(count..all) {
            self.give(at + first * FRAME, order, reach);
        }
        self.least = self.least.min(self.left);
        Some(at)
    }

    /// The first `count` frames of a block of `all` whose last ones are in use. It looks at a few blocks only.
    fn take_hole(&mut self, count: u64, all: u64, reach: Reach) -> Option<u64> {
        const LOOKS: usize = 32;
        // The first half is free then, and what is free of the other one begins right behind it.
        let order = all.ilog2().checked_sub(1)?;
        let mut next = *self.free.get(order as usize)?;
        for _ in 0..LOOKS {
            if next == NONE || count == all {
                return None;
            }
            let index = next;
            next = self.links(index, reach)[0];
            if !index.is_multiple_of(all) {
                continue;
            }
            let mut end = 0;
            while end < count && index + end < self.count {
                let state = self.state(index + end, reach);
                if state & FREE == 0 {
                    break;
                }
                end += 1 << (state & !FREE);
            }
            if end < count {
                continue;
            }
            let mut from = 0;
            while from < end {
                let order = (self.state(index + from, reach) & !FREE) as usize;
                self.unlink(index + from, order, reach);
                from += 1 << order;
            }
            self.left -= end;
            let at = self.base + index * FRAME;
            for (first, order) in blocks(count..end) {
                self.give(at + first * FRAME, order, reach);
            }
            return Some(at);
        }
        None
    }

    /// Takes back what `take_some` gave for the same number.
    pub(crate) fn give_some(&mut self, at: u64, count: u64, reach: Reach) {
        for (first, order) in blocks(0..count) {
            self.give(at + first * FRAME, order, reach);
        }
    }

    /// Takes back what `take` gave with the same order, or a part of that.
    pub(crate) fn give(&mut self, at: u64, order: usize, reach: Reach) {
        let mut index = (at - self.base) / FRAME;
        assert!(
            at >= self.base && index + (1 << order) <= self.count,
            "a frame that is not ours: {at:#x}"
        );
        assert!(self.state(index, reach) == 0, "given back twice: {at:#x}");
        self.left += 1 << order;
        let mut order = order;
        while order + 1 < ORDERS {
            let other = index ^ (1 << order);
            if other + (1 << order) > self.count || self.state(other, reach) != FREE | order as u8 {
                break;
            }
            self.unlink(other, order, reach);
            index &= !(1 << order);
            order += 1;
        }
        self.push(index, order, reach);
    }
}

/// The largest blocks that make up a part of one: where each begins, and its order.
fn blocks(mut part: Range<u64>) -> impl Iterator<Item = (u64, usize)> {
    core::iter::from_fn(move || {
        let left = part.end - part.start;
        let order = left.checked_ilog2()?.min(part.start.trailing_zeros());
        let first = part.start;
        part.start += 1 << order;
        Some((first, order as usize))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reach(a: u64) -> *mut u8 {
        a as *mut u8
    }

    /// Takes and gives blocks at random: none overlap, all come back, and the whole joins up again.
    #[test]
    fn blocks_never_overlap_and_join_again() {
        for frames in [2u64, 3, 700, 5000] {
            let memory = vec![0u8; ((frames + 1) * FRAME) as usize];
            let start = (memory.as_ptr() as u64).next_multiple_of(FRAME);
            // SAFETY: the frames lie inside `memory`.
            let mut f = unsafe { Frames::new(start, start + frames * FRAME, reach) };
            let all = f.left();
            let mut least = all;
            let mut owner = vec![0u32; frames as usize];
            let mut held: Vec<(u64, u64)> = vec![];
            let mut seed = 1u64;
            let mut random = |n: u64| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (seed >> 33) % n
            };
            for step in 1..20_000u32 {
                if random(5) < 3 || held.is_empty() {
                    let count = 1 + random(40);
                    let Some(at) = f.take_some(count, reach) else {
                        continue;
                    };
                    let first = ((at - start) / FRAME) as usize;
                    for o in &mut owner[first..first + count as usize] {
                        assert_eq!(*o, 0);
                        *o = step;
                    }
                    held.push((at, count));
                } else {
                    let (at, count) = held.swap_remove(random(held.len() as u64) as usize);
                    let first = ((at - start) / FRAME) as usize;
                    owner[first..first + count as usize].fill(0);
                    // SAFETY: the block is this test's until the next line.
                    unsafe { reach(at).write_bytes(0xff, (FRAME * count) as usize) };
                    f.give_some(at, count, reach);
                }
                assert_eq!(f.left(), all - held.iter().map(|h| h.1).sum::<u64>());
                least = least.min(f.left());
                assert_eq!(f.least(), least);
            }
            for (at, count) in held {
                f.give_some(at, count, reach);
            }
            assert_eq!(f.largest(), 1 << all.ilog2(), "{frames} frames");
            let mut largest = 0;
            while f.take(all.ilog2() as usize, reach).is_some() {
                largest += 1;
            }
            assert_eq!(largest, 1, "{frames} frames");
        }
    }

    /// Pieces of eleven frames come and go, and what is left of their blocks goes to single frames that stay. As many pieces as there were find
    /// room again, in the same frames.
    #[test]
    fn a_piece_finds_the_hole_of_one_before_it() {
        const ALL: u64 = 1024;
        let memory = vec![0u8; ((ALL + 2) * FRAME) as usize];
        let start = (memory.as_ptr() as u64).next_multiple_of(FRAME);
        // SAFETY: the frames lie inside `memory`.
        let mut f = unsafe { Frames::new(start, start + (ALL + 1) * FRAME, reach) };
        let mut held: Vec<u64> = core::iter::from_fn(|| f.take_some(11, reach)).collect();
        assert_eq!(held.len() as u64, ALL / 16);
        while f.take(0, reach).is_some() {}
        for _ in 0..3 {
            held.iter().for_each(|&at| f.give_some(at, 11, reach));
            assert_eq!(f.largest(), 8);
            let mut again: Vec<u64> = core::iter::from_fn(|| f.take_some(11, reach)).collect();
            again.sort_unstable();
            held.sort_unstable();
            assert_eq!(again, held);
        }
        // And a smaller one leaves the rest of a hole for others.
        f.give_some(held[0], 11, reach);
        assert_eq!(f.take_some(9, reach), Some(held[0]));
        assert_eq!(f.left(), 2);
    }

    #[test]
    #[should_panic(expected = "given back twice")]
    fn a_free_block_is_not_taken_back() {
        let memory = vec![0u8; 64 * FRAME as usize];
        let start = (memory.as_ptr() as u64).next_multiple_of(FRAME);
        // SAFETY: the frames lie inside `memory`.
        let mut f = unsafe { Frames::new(start, start + 60 * FRAME, reach) };
        let a = f.take(0, reach).unwrap();
        f.give(a, 0, reach);
        f.give(a, 0, reach);
    }
}
