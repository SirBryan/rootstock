//! Which of ARM's tables somebody has written since they were compared with the x86 ones.
//!
//! A kernel does a `TLBI` of all for one CPU at most switches between programs, for tables of which nearly none
//! has changed. So each page of the ARM system's memory that has tables of the last level is **kept**: a vCPU
//! that keeps it has no mapping in use by which it could write there. What an ARM CPU does to it faults, once, and is
//! then known before it is done:
//!
//! 1. **Each page has one word** that all vCPUs share: how many of them keep it, and how often one has stopped
//!    to. A vCPU that is about to write to one that it keeps, by a mapping or by hand, first stops to keep it, with one
//!    locked addition to that word. So whoever sees what it wrote, or anything that it did later, sees another
//!    word: x86 keeps the order of stores.
//! 2. **A table of ours remembers** which of ARM's it was compared with, and that word as it was before the first
//!    entry was read, if all vCPUs kept the page. While the word is the same, nobody has written there. An
//!    entry that is made later is read from the same table, or the table of ours forgets what it remembers.
//!    ARM's tables above the last level are kept too where the high half goes by them ([`places`](super::places)). A program's are
//!    walked each time, and there are few.
//! 3. **A vCPU keeps a page** only when it has no mapping in the tables in use that writes there, nor its TLB.
//!    The mappings that are [`WITHHELD`] stand for one that ARM lets write. Those that write to a page which the vCPU
//!    is [to keep](Watch::is_wanted) are listed, and at its next `TLBI` of all they are withheld again. The tables that
//!    are not in use are gone through before they are used.
//! 4. **Whoever finds a table the same several times** says so in a log, which each vCPU reads now and then,
//!    as it costs a look at all its mappings. A page that is written again and again is no table, or a busy one: nobody
//!    keeps it until it is asked for once more.
//!
//! **Devices** are not seen when they write. A table that something leads to is written by a CPU alone. What a device has
//! written before that is no matter: nothing here has been compared with it.
use super::{
    ABOUT, ADDRESS, ARM_GLOBAL, HIGH, Hardware, LARGE, LARGE_BITS, LOW, NoFrame, PAGE_BITS,
    PART_OF, PRESENT, SEEN, SPLIT, STATE, Shadow, TOP, USED, USER, View, WORDS, WRITE, is_high,
    ones, size,
};
use crate::walk::LastTable;

/// Ours, in an x86 entry: ARM lets it be written, and the CPU is to ask first.
pub(super) const WITHHELD: u64 = 1 << 10;

/// In a page's word: how many vCPUs keep it. Above that is how often one has stopped to.
const KEEPERS: u64 = 0xff;
const STOPPED: u64 = KEEPERS + 1;

/// Entries of the log of pages that are worth it. It may lose some: they are asked for again.
const WANTED: usize = 4096;
/// Shared words: how many were asked for, and the last ones, each one more than the page's number.
pub(super) const SHARED: usize = 1 + WANTED;
/// Mappings that write to pages that are to be kept.
const OPEN: usize = 16;
/// Pages that one access by hand may write.
pub(super) const IN_ONE: usize = 2;
/// The address of an access by hand.
const BY_HAND: u64 = u64::MAX;
/// Pages, and bits of a word, in 2 MiB.
const PAGES: usize = 1 << (LARGE_BITS - PAGE_BITS);
const BITS: usize = u64::BITS as usize;

/// A vCPU's words about `pages` pages: a bit for each that it is to keep, one for each that it does, and one for
/// each 2 MiB with any of the first.
pub(super) const fn words(pages: usize) -> usize {
    2 * (pages / BITS) + (pages / PAGES).div_ceil(BITS)
}

/// A mapping that may write, or an access by hand that has.
#[derive(Clone, Copy, Debug)]
struct Open {
    va: u64,
    page: u32,
    pages: u32,
}

#[derive(Debug)]
pub(super) struct Watch {
    /// Where the vCPU's bits begin, the pages' words, and the shared log.
    bits: usize,
    states: usize,
    log: usize,
    pages: usize,
    cpus: u64,
    settled: u32,
    open: [Open; OPEN],
    count: usize,
    /// Pages that were written between the last two `TLBI`s of all.
    before: [u32; OPEN],
    /// Up to where the log is read, and how many `TLBI`s of all are to come before the next look.
    read: u64,
    left: u32,
    /// How often [`Shadow::keep_for_others`] left it at that.
    waited: u32,
    /// How often mappings were looked through. A set that was not used since holds some that it shouldn't.
    pub(super) looks: u64,
}

impl Watch {
    pub(super) fn new(shape: &super::Shape, cpu: usize) -> Watch {
        assert!(shape.pages.is_multiple_of(PAGES) && shape.pages < u32::MAX as usize);
        assert!(shape.settled > 0);
        Watch {
            bits: shape.about(cpu) + ABOUT * shape.frames,
            states: shape.states(),
            log: shape.cpu(shape.cpus, 0),
            pages: shape.pages,
            cpus: shape.cpus as u64,
            settled: shape.settled,
            open: [Open {
                va: BY_HAND,
                page: 0,
                pages: 0,
            }; OPEN],
            count: 0,
            before: [u32::MAX; OPEN],
            read: 0,
            left: 0,
            waited: 0,
            looks: 0,
        }
    }

    /// The page that has the entry for `va` of ARM's table `of`.
    pub(super) fn page_of<H: Hardware>(&self, h: &H, of: &LastTable, va: u64) -> Option<usize> {
        h.page(h.guest_physical(of.place(of.index(va))))
    }

    /// A page's word, 0 for `usize::MAX`.
    pub(super) fn state<H: Hardware>(&self, h: &H, page: usize) -> u64 {
        if page == usize::MAX {
            0
        } else {
            h.load(self.states + page)
        }
    }

    /// Whether nobody has written to a page since its word was `state`.
    pub(super) fn is_unwritten<H: Hardware>(&self, h: &H, page: usize, state: u64) -> bool {
        state & KEEPERS == self.cpus && self.state(h, page) == state
    }

    /// What to remember of a page whose word was `state` before all that was made from it was compared, and that was `same`.
    /// `old` is what was remembered. If not all keep it, that is how often it was the same.
    pub(super) fn found<H: Hardware>(
        &self,
        h: &H,
        page: usize,
        (state, old): (u64, u64),
        same: bool,
    ) -> u64 {
        /// No page has as many keepers.
        const TIMES: u64 = KEEPERS;
        if page == usize::MAX {
            return 0;
        }
        if state & KEEPERS == self.cpus {
            return state;
        }
        if !same {
            return 0;
        }
        let times = if old & KEEPERS == TIMES {
            (old >> 8) + 1
        } else {
            1
        };
        if times < u64::from(self.settled) {
            return times << 8 | TIMES;
        }
        self.ask(h, page);
        0
    }

    fn wanted(&self, page: usize) -> (usize, u64) {
        (self.bits + page / BITS, 1 << (page % BITS))
    }

    fn kept(&self, page: usize) -> (usize, u64) {
        (self.bits + (self.pages + page) / BITS, 1 << (page % BITS))
    }

    fn large(&self, page: usize) -> (usize, u64) {
        let piece = page / PAGES;
        (
            self.bits + 2 * (self.pages / BITS) + piece / BITS,
            1 << (piece % BITS),
        )
    }

    /// Whether this vCPU is to keep any page of the 2 MiB around physical `at`.
    pub(super) fn is_near<H: Hardware>(&self, h: &H, at: u64) -> bool {
        h.page(at).is_some_and(|page| is_set(h, self.large(page)))
    }

    /// Whether an entry is for a page that this vCPU is to keep. One of 2 MiB counts as a whole.
    pub(super) fn is_wanted<H: Hardware>(&self, h: &H, entry: u64) -> bool {
        let Some(page) = h.page(entry & ADDRESS) else {
            return false;
        };
        is_set(h, self.large(page)) && (size(entry) == LARGE_BITS || is_set(h, self.wanted(page)))
    }

    /// Stops to keep some pages, side by side: they are about to be written.
    fn stop<H: Hardware>(&self, h: &H, page: usize, pages: usize) {
        for page in self.which(h, (page, pages), Watch::kept) {
            set(h, self.kept(page), false);
            h.add(self.states + page, STOPPED - 1);
        }
    }

    /// The pages among some, side by side, whose bit is 1.
    fn which<'a, H: Hardware>(
        &'a self,
        h: &'a H,
        (page, pages): (usize, usize),
        bit: fn(&Watch, usize) -> (usize, u64),
    ) -> impl Iterator<Item = usize> + 'a {
        let (first, last) = (page / BITS, (page + pages - 1) / BITS);
        (first..=last).flat_map(move |word| {
            let bits = h.load(bit(self, word * BITS).0);
            ones(bits)
                .map(move |n| word * BITS + n)
                .filter(move |n| (page..page + pages).contains(n))
        })
    }

    /// Lets go of a page for good.
    fn forget<H: Hardware>(&self, h: &H, page: usize) {
        set(h, self.wanted(page), false);
        let whole = (page / PAGES * PAGES, PAGES);
        if self.which(h, whole, Watch::wanted).next().is_none() {
            set(h, self.large(page), false);
        }
    }

    /// Whether the list has room for so many more.
    pub(super) fn has_room(&self, more: usize) -> bool {
        self.count + more <= OPEN
    }

    /// An entry for `va` is about to be there that writes to what this vCPU is to keep. The list has room.
    pub(super) fn open<H: Hardware>(&mut self, h: &H, va: u64, entry: u64) {
        if let Some(page) = h.page(entry & ADDRESS) {
            let pages = 1 << (size(entry) - PAGE_BITS);
            self.stop(h, page, pages);
            self.list(Open {
                va,
                page: page as u32,
                pages: pages as u32,
            });
        }
    }

    fn list(&mut self, new: Open) {
        self.open[self.count] = new;
        self.count += 1;
    }

    /// Whether nobody can have written to a page unseen since its word was this.
    pub(super) fn is_kept_by_all(&self, word: u64) -> bool {
        word & KEEPERS == self.cpus
    }

    /// Says that a page is worth it.
    pub(super) fn ask<H: Hardware>(&self, h: &H, page: usize) {
        if page == usize::MAX {
            return;
        }
        let number = h.add(self.log, 1);
        h.store(self.log + 1 + number as usize % WANTED, page as u64 + 1);
    }
}

fn is_set<H: Hardware>(h: &H, (word, bit): (usize, u64)) -> bool {
    h.load(word) & bit != 0
}

fn set<H: Hardware>(h: &H, (word, bit): (usize, u64), to: bool) {
    let old = h.load(word);
    h.store(word, if to { old | bit } else { old & !bit });
}

/// An entry that writes, as one that asks first.
pub(super) fn withheld(entry: u64) -> u64 {
    entry & !WRITE | WITHHELD
}

/// What ARM lets be done by an entry.
pub(super) fn allowed(entry: u64) -> u64 {
    let write = if entry & WITHHELD != 0 { WRITE } else { 0 };
    entry & !WITHHELD | write
}

/// What a table of the last level was compared with, or is about to be.
pub(super) struct Compared {
    /// Where the table's words about that are.
    at: usize,
    says: u64,
    page: usize,
    state: u64,
}

impl Compared {
    /// Before the first entry is read. `None`: nobody has written to `of`, ARM's table, since `table` was compared with it, and all
    /// is as it was. The table is for the 2 MiB at `va`.
    pub(super) fn begin<H: Hardware>(
        h: &H,
        watch: &Watch,
        view: &View,
        (table, va): (usize, u64),
        of: &LastTable,
    ) -> Option<Compared> {
        let at = view.about + ABOUT * table;
        let page = watch.page_of(h, of, va).unwrap_or(usize::MAX);
        let (says, state) = (of.packed(), watch.state(h, page));
        let known = h.load(at + SEEN) == says && h.load(at + STATE) == state;
        (!known || state & KEEPERS != watch.cpus).then_some(Compared {
            at,
            says,
            page,
            state,
        })
    }

    /// All its entries are `same` as ARM's.
    pub(super) fn end<H: Hardware>(self, h: &H, watch: &Watch, same: bool) {
        let is_other = h.load(self.at + SEEN) != self.says;
        let old = if is_other { 0 } else { h.load(self.at + STATE) };
        let state = if same {
            watch.found(h, self.page, (self.state, old), true)
        } else {
            0
        };
        h.store(self.at + STATE, state);
        h.store(self.at + SEEN, if state == 0 { 0 } else { self.says });
    }
}

impl Shadow {
    /// A `TLBI` of all for this vCPU alone begins: what was written since the last one is kept again, and more pages
    /// now and then.
    pub(super) fn watch_again<H: Hardware>(&mut self, h: &H) {
        self.keep_again(h, true);
        if let Some(left) = self.watch.left.checked_sub(1) {
            self.watch.left = left;
            return;
        }
        self.watch.left = self.watch.settled - 1;
        self.keep_more(h);
    }

    /// The set in use is about to give way to another, or the vCPU to sleep: keeps again what was written, if the last `TLBI`s would
    /// have [had use](super::origins) for it, and what others have asked for since. That costs a look at all mappings, so it waits
    /// until there is more, or it has waited long.
    pub(super) fn keep_for_others<H: Hardware>(&mut self, h: &H) {
        const MORE: u64 = 32;
        const LONG: u32 = 64;
        if !core::mem::take(&mut self.origins.is_open) {
            return;
        }
        self.keep_again(h, false);
        let more = h.load(self.watch.log) - self.watch.read;
        self.watch.waited += 1;
        if more >= MORE || more != 0 && self.watch.waited >= LONG {
            self.watch.waited = 0;
            self.keep_more(h);
        }
    }

    /// No mapping in use writes any more to a page that this vCPU is to keep, so it does. `all`: a `TLBI` of all
    /// has begun, and pages that were written after the one before too are given up.
    pub(super) fn keep_again<H: Hardware>(&mut self, h: &H, all: bool) {
        let open = self.watch.open;
        let open = &open[..self.watch.count];
        self.watch.count = 0;
        let view = self.view(h);
        for &Open { va, .. } in open.iter().filter(|open| open.va != BY_HAND) {
            let mut found = false;
            view.visit(
                h,
                (self.root_of(va), TOP),
                0,
                (va, va),
                &mut |word, entry, _| {
                    if entry & WRITE != 0 && self.watch.is_wanted(h, entry) {
                        h.store(word, withheld(entry));
                        found = true;
                    }
                },
            );
            if found {
                h.forget(va);
            }
        }
        let (mut now, mut count) = ([u32::MAX; OPEN], 0);
        let watch = &self.watch;
        for &Open { page, pages, .. } in open {
            for page in watch.which(h, (page as usize, pages as usize), Watch::wanted) {
                if is_set(h, watch.kept(page)) {
                    continue;
                }
                if all && watch.before.contains(&(page as u32)) {
                    watch.forget(h, page);
                    continue;
                }
                set(h, watch.kept(page), true);
                h.add(watch.states + page, 1);
                if let Some(place) = now.get_mut(count) {
                    *place = page as u32;
                    count += 1;
                }
            }
        }
        if all {
            self.watch.before = now;
        }
    }

    /// Keeps the pages that somebody has asked for.
    fn keep_more<H: Hardware>(&mut self, h: &H) {
        let head = h.load(self.watch.log);
        let from = self.watch.read.max(head.saturating_sub(WANTED as u64));
        self.watch.read = head;
        let log = self.watch.log + 1;
        let asked = || {
            (from..head).filter_map(move |number| {
                let page = h.load(log + number as usize % WANTED);
                page.checked_sub(1).map(|page| page as usize)
            })
        };
        let mut more = false;
        for page in asked() {
            if !is_set(h, self.watch.wanted(page)) {
                set(h, self.watch.wanted(page), true);
                set(h, self.watch.large(page), true);
                more = true;
            }
        }
        if more {
            self.watch.looks += 1;
            let set_in_use = self.now;
            self.withhold(h, self.high_root, HIGH);
            self.withhold_low(h, set_in_use);
            h.forget_all();
        }
        // Others may have written over the log meanwhile. What was lost there is asked for again.
        for page in asked() {
            if is_set(h, self.watch.wanted(page)) && !is_set(h, self.watch.kept(page)) {
                set(h, self.watch.kept(page), true);
                h.add(self.watch.states + page, 1);
            }
        }
    }

    /// Withholds what a set shouldn't have, if pages came to be kept since it was used. The TLB has nothing of it
    /// then: it was emptied when they did.
    pub(super) fn withhold_low<H: Hardware>(&mut self, h: &H, set: usize) {
        if core::mem::replace(&mut self.sets[set].looks, self.watch.looks) != self.watch.looks {
            self.withhold(h, self.sets[set].root, LOW);
        }
    }

    fn withhold<H: Hardware>(&self, h: &H, root: usize, part: (u64, u64)) {
        self.view(h)
            .visit(h, (root, TOP), 0, part, &mut |word, entry, _| {
                if entry & WRITE != 0 && self.watch.is_wanted(h, entry) {
                    h.store(word, withheld(entry));
                }
            });
    }

    /// The entry in place of `old` for a store to `va` that is about to go through, where `new` writes to what this
    /// vCPU is to keep. The list has room.
    ///
    /// A block of 2 MiB is split then, if there is a frame for that: whatever else lies in it is written without a
    /// word, and the tables in it stay kept but for the one.
    pub(super) fn open<H: Hardware>(&mut self, h: &H, (old, new): (u64, u64), va: u64) -> u64 {
        let page = va & !((1 << PAGE_BITS) - 1);
        if size(new) == PAGE_BITS {
            self.watch.open(h, page, new);
            return new;
        }
        let split = if old & SPLIT != 0 && self.view(h).allowed(h, old) == new {
            old
        } else if let Ok(entry) = self.split(h, new, is_high(va)) {
            entry
        } else {
            self.watch.open(h, page, new);
            return new;
        };
        let word = self.word(self.view(h).next(split), (va >> PAGE_BITS) as usize % WORDS);
        let entry = allowed(h.load(word));
        if self.watch.is_wanted(h, entry) {
            self.watch.open(h, page, entry);
        }
        h.store(word, entry);
        split
    }

    /// A table with the pages of `entry`, one of 2 MiB: those that this vCPU is to keep are withheld.
    fn split<H: Hardware>(&mut self, h: &H, entry: u64, high: bool) -> Result<u64, NoFrame> {
        let table = self.take_for(h, high)?;
        let first = h.page(entry & ADDRESS).unwrap_or_default();
        for some in (0..PAGES).step_by(BITS) {
            let wanted = h.load(self.watch.wanted(first + some).0);
            for n in 0..BITS {
                let page = (entry & !LARGE) + (((some + n) as u64) << PAGE_BITS);
                let watched = wanted >> n & 1 != 0;
                let page = if watched { withheld(page) } else { page };
                h.store(self.word(table, some + n), page);
            }
        }
        h.store(self.filled(table), !0);
        let ours = PRESENT | WRITE | USER | USED | SPLIT;
        let same = entry & (ARM_GLOBAL | 63 << PART_OF);
        Ok(self.physical(h, table) | ours | same)
    }

    /// Whether a mapping of the low half may write to a page that this vCPU is to keep.
    pub(super) fn has_open_low(&self) -> bool {
        let open = &self.watch.open[..self.watch.count];
        open.iter().any(|open| !is_high(open.va))
    }

    /// The monitor is about to write to ARM physical `pa` by hand, a page of 4 KiB or a part of it: for the access that
    /// [`Shadow::by_hand_with`] runs, up to twice, as an access may cross into a second page. It makes no room in the list, as
    /// that would keep again what the same access is yet to write.
    pub fn writes<H: Hardware>(&mut self, h: &H, pa: u64) {
        let Some(page) = h.page(h.guest_physical(pa)) else {
            return;
        };
        if !is_set(h, self.watch.kept(page)) {
            return;
        }
        self.watch.stop(h, page, 1);
        self.watch.list(Open {
            va: BY_HAND,
            page: page as u32,
            pages: 1,
        });
    }
}
