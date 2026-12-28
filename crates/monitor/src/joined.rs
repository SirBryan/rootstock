//! Large pieces of the heap whose frames don't lie together.
//!
//! A heap that is nearly full may have as many frames as somebody asks for, but not in one block, and much of what asks can't do without:
//! the lists of the translator, a page's entries. Then single frames are mapped one behind the other, at addresses that are for nothing
//! else. So a large request fails only where the memory is gone, which is what [`left`](crate::heap::left) tells.
//!
//! What this takes care of is what a CPU remembers. Any vCPU may have the translation of such an address in its TLB, also of one that it
//! never used, for as long as it likes, and the mappings are global, so that a change of tables leaves them there. What counts is
//! that a vCPU has emptied its whole TLB, the global ones too. A piece that is given back is taken out of the table at
//! once, but its addresses are for nobody before every vCPU has done so since: [`Flushes`] says when.
//!
//! Its frames are there for others at once. They are used by other addresses then, and nobody uses the old ones, so it doesn't matter who
//! could still reach a frame by them: a CPU may read there ahead of time, which changes nothing, as all of it is ordinary memory. If the frames
//! waited too, a heap would be out of memory whenever the host lets one vCPU stand for a few seconds.
//! So whoever uses a piece that has been given back may find somebody else's data, as with any other block.
//!
//! The memory is in pages of 4 KiB, which cost more to find than the heap's own. Nothing hot is there in a heap that has large blocks.
use core::sync::atomic::{AtomicU64, Ordering::*, fence};

use crate::frames::{Frames, Reach};
use crate::lock::step;

/// 64 MiB, 64 times the largest piece that anybody asks for: a batch for the translation file.
pub(crate) const PAGES: u64 = 1 << 14;
/// Of its page tables, one behind the other. They are there from the start, or mapping a piece might need memory itself.
pub(crate) const TABLES: u64 = PAGES / 512;
const _: () = assert!(PAGES.is_multiple_of(512));

/// So many pages wait before all vCPUs are asked to empty their TLBs. They cost nothing but addresses, and the TLBs cost everybody time.
const MANY: u64 = PAGES / 4;

const PRESENT: u64 = 1;
/// Of an entry that is not present: the address waits. The first one of a piece has its [`Note`] too.
const WAITS: u64 = 1 << 1;
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;

/// Of a vCPU that has not come yet, and may never do, that has left, or that there is none of. Nobody waits for it, so nobody has to know how many
/// there are.
const AWAY: u64 = u64::MAX;

/// Which vCPUs have emptied their TLBs since something was taken out of the table.
pub(crate) struct Flushes<const CPUS: usize> {
    /// Goes up each time that somebody asks for it.
    asked: AtomicU64,
    /// What `asked` was before a vCPU last emptied its TLB, or [`AWAY`]. Only that vCPU writes its own.
    done: [AtomicU64; CPUS],
}

impl<const CPUS: usize> Flushes<CPUS> {
    pub(crate) const fn new() -> Flushes<CPUS> {
        Flushes {
            asked: AtomicU64::new(0),
            done: [const { AtomicU64::new(AWAY) }; CPUS],
        }
    }

    /// Asks every vCPU to empty its TLB, and gives the number to know that by. What was taken out of the table before is in none of them
    /// once [all have passed](Flushes::have_passed).
    ///
    /// The rule for a vCPU that [comes](Flushes::come) meanwhile: here the entries go first, then there is a full fence, and only then does
    /// anybody look at who has come. There it says so first, then there is a full fence, and only then does it empty its TLB. So whoever
    /// looks and doesn't see it knows that the TLB is emptied later than the entries went.
    fn ask(&self) -> u64 {
        step();
        // The fence: no CPU looks at anything before a write like this, or leaves one before it for later.
        self.asked.fetch_add(1, SeqCst) + 1
    }

    /// vCPU `cpu`, the one that calls, is about to use pieces for the first time. Nobody has waited for it, so its TLB may have any entry
    /// that ever was, and is emptied with `flush`. By the rule of [`Flushes::ask`] that is after it has said that it is there. It is there
    /// then, whether it sleeps or the host has no CPU for it, until it [leaves](Flushes::leave).
    pub(crate) fn come(&self, cpu: usize, flush: impl FnOnce()) {
        step();
        self.done[cpu].store(0, SeqCst);
        fence(SeqCst);
        step();
        let asked = self.asked.load(SeqCst);
        step();
        flush();
        step();
        self.done[cpu].store(asked, SeqCst);
    }

    /// vCPU `cpu`, the one that calls, uses no pieces before it [comes](Flushes::come) again, so nobody waits for it.
    pub(crate) fn leave(&self, cpu: usize) {
        step();
        self.done[cpu].store(AWAY, SeqCst);
    }

    /// Has vCPU `cpu`, the one that calls, empty its TLB with `flush` if somebody has asked. Whether it did.
    #[inline(always)]
    pub(crate) fn pass(&self, cpu: usize, flush: impl FnOnce()) -> bool {
        step();
        let asked = self.asked.load(SeqCst);
        if self.done[cpu].load(Relaxed) == asked {
            return false;
        }
        // The number was read before, so what it stands for was out of the table by now.
        step();
        flush();
        step();
        self.done[cpu].store(asked, SeqCst);
        true
    }

    fn have_passed(&self, number: u64) -> bool {
        self.done.iter().all(|done| {
            step();
            done.load(SeqCst) >= number
        })
    }
}

/// Pieces that were given back: a list through the first entry of each, which has a [`Note`].
#[derive(Clone, Copy)]
struct Waiting {
    /// The first page of the first one plus 1, or 0.
    first: u64,
    pages: u64,
}

impl Waiting {
    const NONE: Waiting = Waiting { first: 0, pages: 0 };
}

/// What the first entry of a piece that waits says. No CPU looks at the bits of one that is not present.
struct Note {
    /// The first page of the next piece in the list plus 1, or 0.
    next: u64,
    /// Pages of this one.
    count: u64,
}

impl Note {
    const NEXT: u32 = 12;
    const COUNT: u32 = 32;
    const MASK: u64 = 0xffff;
    const FITS: () = assert!(PAGES < Note::MASK);

    fn entry(&self) -> u64 {
        const { Note::FITS };
        self.count << Note::COUNT | self.next << Note::NEXT | WAITS
    }

    fn of(entry: u64) -> Note {
        Note {
            next: entry >> Note::NEXT & Note::MASK,
            count: entry >> Note::COUNT & Note::MASK,
        }
    }
}

/// The table of all pieces.
pub(crate) struct Pieces {
    /// The physical address of the page tables. 0: not there yet.
    tables: u64,
    /// The page to look for room from.
    next: u64,
    /// Pages in use.
    used: u64,
    /// What nobody has asked the vCPUs for yet, and what they have been asked for, by this number.
    new: Waiting,
    asked: Waiting,
    number: u64,
}

impl Pieces {
    pub(crate) const NONE: Pieces = Pieces {
        tables: 0,
        next: 0,
        used: 0,
        new: Waiting::NONE,
        asked: Waiting::NONE,
        number: 0,
    };

    /// # Safety
    /// [`TABLES`] empty frames lie at `tables`, which nobody else writes to.
    pub(crate) const unsafe fn new(tables: u64) -> Pieces {
        Pieces {
            tables,
            ..Pieces::NONE
        }
    }

    /// Pages in use.
    pub(crate) const fn used(&self) -> u64 {
        self.used
    }

    /// Pages that wait.
    pub(crate) const fn waiting(&self) -> u64 {
        self.new.pages + self.asked.pages
    }

    fn entry(&self, page: u64, reach: Reach) -> &AtomicU64 {
        assert!(self.tables != 0 && page < PAGES);
        let at = reach(self.tables + page * 8);
        // SAFETY: an entry of our tables, by `new`. CPUs read it by themselves, so all accesses are atomic.
        unsafe { AtomicU64::from_ptr(at.cast()) }
    }

    /// The first of so many pages that are for nobody.
    fn room(&self, count: u64, reach: Reach) -> Option<u64> {
        let mut free = 0;
        for n in 0..PAGES + count {
            let page = (self.next + n) % PAGES;
            if page == 0 {
                free = 0;
            }
            let is_free = self.entry(page, reach).load(Relaxed) == 0;
            free = if is_free { free + 1 } else { 0 };
            if free == count {
                return Some(page + 1 - count);
            }
        }
        None
    }

    /// Maps `count` frames, one behind the other, and gives the first page. `None`: there are not as many, or no addresses for them.
    /// `flags` are of an entry.
    pub(crate) fn take(
        &mut self,
        count: u64,
        flags: u64,
        frames: &mut Frames,
        reach: Reach,
    ) -> Option<u64> {
        if self.tables == 0 || count == 0 || frames.left() < count {
            return None;
        }
        let first = self.room(count, reach)?;
        for page in first..first + count {
            let frame = frames.take(0, reach);
            assert!(frame.is_some(), "a heap that has fewer frames than it says");
            let entry = self.entry(page, reach);
            step();
            entry.store(frame.unwrap_or(0) | flags | PRESENT, Release);
        }
        self.next = (first + count) % PAGES;
        self.used += count;
        Some(first)
    }

    /// The frame behind a page of a piece that is in use.
    pub(crate) fn frame(&self, page: u64, reach: Reach) -> u64 {
        let entry = self.entry(page, reach).load(Relaxed);
        assert!(entry & PRESENT != 0, "page {page} of no piece");
        entry & ADDRESS
    }

    /// Takes a piece out of the table and gives its frames back. Its addresses wait.
    /// `frames` stay locked meanwhile, so nobody has one of them while the table still leads there.
    pub(crate) fn give(&mut self, first: u64, count: u64, frames: &mut Frames, reach: Reach) {
        let note = Note {
            next: self.new.first,
            count,
        };
        for page in first..first + count {
            let frame = self.frame(page, reach);
            step();
            let waits = if page == first { note.entry() } else { WAITS };
            self.entry(page, reach).store(waits, SeqCst);
            frames.give(frame, 0, reach);
        }
        self.new.first = first + 1;
        self.new.pages += count;
        self.used -= count;
    }

    /// Has the addresses for others that no TLB has any more. Then asks for the rest, if that is much, or if somebody needs it.
    /// Whether it did: the vCPUs are to pass soon.
    pub(crate) fn settle<const CPUS: usize>(
        &mut self,
        flushes: &Flushes<CPUS>,
        is_needed: bool,
        reach: Reach,
    ) -> bool {
        if self.asked.first != 0 {
            if !flushes.have_passed(self.number) {
                return false;
            }
            let mut next = self.asked.first;
            while let Some(first) = next.checked_sub(1) {
                let note = Note::of(self.entry(first, reach).load(Relaxed));
                for page in first..first + note.count {
                    self.entry(page, reach).store(0, Relaxed);
                }
                next = note.next;
            }
            self.asked = Waiting::NONE;
        }
        let is_due = self.new.pages >= MANY || is_needed && self.new.pages != 0;
        if is_due {
            self.asked = core::mem::replace(&mut self.new, Waiting::NONE);
            self.number = flushes.ask();
        }
        is_due
    }
}

#[cfg(test)]
mod tests;
