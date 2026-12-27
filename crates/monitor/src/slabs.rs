//! Blocks of up to two frames: a slab, one frame or a few, is cut into blocks of one size. It goes back once all of them
//! are free, so memory that was used in small pieces is there again for large ones.
//!
//! Like `frames` it keeps physical addresses, and reaches the memory through `reach`.
use crate::frames::{FRAME, Reach};

const NONE: u32 = u32::MAX;
/// No block after this one, or in this slab, is free.
const END: u16 = u16::MAX;
/// In place of the number of used blocks: this is a further frame of the slab whose first one is `before`.
const FURTHER: u16 = u16::MAX;

/// What is known of a slab, at its first frame. A free block begins with the number of the next one.
#[derive(Clone, Copy)]
#[repr(C)]
struct Slab {
    /// The next slab and the one before of those that have a free block.
    next: u32,
    before: u32,
    /// The first free block.
    first: u16,
    used: u16,
    /// Its frames, as a power of two.
    order: u32,
}

/// The slabs with blocks of one size.
pub(crate) struct Slabs {
    /// A multiple of 16, up to two frames.
    size: u64,
    /// The physical address of the first frame there is, and of a [`Slab`] for each.
    start: u64,
    table: u64,
    /// The first slab with a free block.
    open: u32,
}

impl Slabs {
    pub(crate) const fn new(size: u64) -> Slabs {
        Slabs {
            size,
            start: 0,
            table: 0,
            open: NONE,
        }
    }

    /// How many frames, as a power of two, are best cut at once: so many that little is left over.
    pub(crate) const fn order(&self) -> usize {
        const LARGE: u64 = 512;
        if FRAME.is_multiple_of(self.size) || self.size <= LARGE {
            0
        } else if self.size <= FRAME / 4 {
            2
        } else {
            4
        }
    }

    /// The same where there is no such run of frames: a block has to fit.
    pub(crate) const fn least(&self) -> usize {
        (self.size > FRAME) as usize
    }

    /// The bytes of the table for that many frames.
    pub(crate) const fn table_len(frames: u64) -> u64 {
        frames * size_of::<Slab>() as u64
    }

    /// # Safety
    /// All frames given to [`Slabs::add`] begin at `start` or behind it, and `table` has [`Slabs::table_len`] bytes for them.
    /// `reach` works on both. The table is for `Slabs` alone, which may share it, as each uses what is about its own frames.
    pub(crate) unsafe fn init(&mut self, start: u64, table: u64) {
        (self.start, self.table) = (start, table);
    }

    fn slab(&self, index: u32, reach: Reach) -> *mut Slab {
        reach(self.table)
            .cast::<Slab>()
            .wrapping_add(index as usize)
    }

    fn get(&self, index: u32, reach: Reach) -> Slab {
        // SAFETY: by `init` the table has the frame, which is ours, and `add` has written it.
        unsafe { self.slab(index, reach).read() }
    }

    fn set(&self, index: u32, slab: Slab, reach: Reach) {
        // SAFETY: as in `get`.
        unsafe { self.slab(index, reach).write(slab) };
    }

    fn block(&self, index: u32, block: u16) -> u64 {
        self.start + u64::from(index) * FRAME + u64::from(block) * self.size
    }

    /// Puts a slab before all others that have a free block.
    fn link(&mut self, index: u32, slab: &mut Slab, reach: Reach) {
        (slab.next, slab.before) = (self.open, NONE);
        if self.open != NONE {
            let next = self.get(self.open, reach);
            let next = Slab {
                before: index,
                ..next
            };
            self.set(self.open, next, reach);
        }
        self.open = index;
    }

    fn unlink(&mut self, slab: Slab, reach: Reach) {
        if slab.before == NONE {
            self.open = slab.next;
        } else {
            let before = self.get(slab.before, reach);
            let before = Slab {
                next: slab.next,
                ..before
            };
            self.set(slab.before, before, reach);
        }
        if slab.next != NONE {
            let next = self.get(slab.next, reach);
            let next = Slab {
                before: slab.before,
                ..next
            };
            self.set(slab.next, next, reach);
        }
    }

    /// The physical address of a block, aligned to its size if that is a power of two, but no more than to a frame, or else to 16 bytes. None: another
    /// slab is needed.
    pub(crate) fn take(&mut self, reach: Reach) -> Option<u64> {
        let index = self.open;
        if index == NONE {
            return None;
        }
        let mut slab = self.get(index, reach);
        let at = self.block(index, slab.first);
        // SAFETY: the block is free, so it is ours and has the number of the next.
        slab.first = unsafe { reach(at).cast::<u16>().read() };
        slab.used += 1;
        if slab.first == END {
            self.unlink(slab, reach);
        }
        self.set(index, slab, reach);
        Some(at)
    }

    /// Cuts 2^`order` more frames.
    ///
    /// # Safety
    /// Nobody else uses it until [`Slabs::give`] says so.
    pub(crate) unsafe fn add(&mut self, frames: u64, order: usize, reach: Reach) {
        let index = ((frames - self.start) / FRAME) as u32;
        let blocks = ((FRAME << order) / self.size) as u16;
        for block in 0..blocks {
            let next = if block + 1 < blocks { block + 1 } else { END };
            // SAFETY: the caller's; the block is in these frames, and has 16 bytes or more.
            unsafe { reach(self.block(index, block)).cast::<u16>().write(next) };
        }
        let mut slab = Slab {
            next: NONE,
            before: NONE,
            first: 0,
            used: 0,
            order: order as u32,
        };
        let further = Slab {
            before: index,
            used: FURTHER,
            ..slab
        };
        for n in 1..1 << order {
            self.set(index + n, further, reach);
        }
        self.link(index, &mut slab, reach);
        self.set(index, slab, reach);
    }

    /// Takes back what [`Slabs::take`] gave. Its slab is returned, the address and the order, if nothing in it is used any
    /// more, unless no other one has a free block: the next `take` would want it again.
    ///
    /// # Safety
    /// Nobody uses the block any more.
    pub(crate) unsafe fn give(&mut self, at: u64, reach: Reach) -> Option<(u64, usize)> {
        let mut index = ((at - self.start) / FRAME) as u32;
        let mut slab = self.get(index, reach);
        if slab.used == FURTHER {
            index = slab.before;
            slab = self.get(index, reach);
        }
        assert!(slab.used > 0, "given back twice: {at:#x}");
        // SAFETY: the caller's.
        unsafe { reach(at).cast::<u16>().write(slab.first) };
        let was_full = slab.first == END;
        slab.first = ((at - self.block(index, 0)) / self.size) as u16;
        slab.used -= 1;
        if was_full {
            self.link(index, &mut slab, reach);
        }
        self.set(index, slab, reach);
        let alone = slab.next == NONE && slab.before == NONE;
        if slab.used > 0 || alone {
            return None;
        }
        self.unlink(slab, reach);
        Some((self.block(index, 0), slab.order as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::Frames;
    use crate::sizes::{self, CLASSES};

    fn reach(a: u64) -> *mut u8 {
        a as *mut u8
    }

    /// Blocks of all sizes come and go at random: none overlap, each is aligned, and once all are back so are the
    /// frames, but for one slab of each size.
    #[test]
    fn small_blocks_never_overlap_and_their_frames_come_back() {
        const COUNT: u64 = 3000;
        let table = vec![0u32; Slabs::table_len(COUNT) as usize / 4];
        let memory = vec![0u8; ((COUNT + 1) * FRAME) as usize];
        let start = (memory.as_ptr() as u64).next_multiple_of(FRAME);
        // SAFETY: the frames lie inside `memory`.
        let mut frames = unsafe { Frames::new(start, start + COUNT * FRAME, reach) };
        let all = frames.left();
        let mut every: [_; CLASSES] =
            core::array::from_fn(|class| Slabs::new(sizes::size(class) as u64));
        for slabs in &mut every {
            // SAFETY: `frames` gives none from before `start`, and the table is long enough.
            unsafe { slabs.init(start, table.as_ptr() as u64) };
        }
        let mut seed = 1u64;
        let mut random = |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let mut held: Vec<(u64, usize, u8)> = vec![];
        for step in 0..60_000 {
            // It fills up and empties again, three times.
            let fills = step / 10_000 % 2 == 0;
            if held.is_empty() || random(10) < if fills { 7 } else { 3 } {
                let class = random(CLASSES);
                let (slabs, size) = (&mut every[class], sizes::size(class));
                let block = slabs.take(reach).or_else(|| {
                    // Now and then there is no run of frames.
                    let few = random(4) == 0;
                    let order = if few { slabs.least() } else { slabs.order() };
                    let at = frames.take(order, reach)?;
                    // SAFETY: they were just taken.
                    unsafe { slabs.add(at, order, reach) };
                    slabs.take(reach)
                });
                let Some(at) = block else {
                    continue;
                };
                let align = if size.is_power_of_two() {
                    size.min(FRAME as usize)
                } else {
                    16
                };
                assert_eq!(at % align as u64, 0);
                let mark = step as u8;
                // SAFETY: the block is this test's until it goes back.
                unsafe { reach(at).write_bytes(mark, size) };
                held.push((at, class, mark));
            } else {
                let (at, class, mark) = held.swap_remove(random(held.len()));
                // SAFETY: as above.
                let bytes = unsafe { core::slice::from_raw_parts(reach(at), sizes::size(class)) };
                assert!(bytes.iter().all(|byte| *byte == mark), "{at:#x}");
                // SAFETY: this was its last use.
                if let Some((slab, order)) = unsafe { every[class].give(at, reach) } {
                    frames.give(slab, order, reach);
                }
            }
        }
        for (at, class, _) in held {
            // SAFETY: nobody uses it any more.
            if let Some((slab, order)) = unsafe { every[class].give(at, reach) } {
                frames.give(slab, order, reach);
            }
        }
        let rest = every.iter().map(|slabs| 1 << slabs.order()).sum::<u64>();
        assert!(frames.left() >= all - rest);
    }
}
