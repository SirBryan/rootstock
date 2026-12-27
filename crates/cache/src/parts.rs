//! How much code there is at which addresses, read without the cache's lock.
//!
//! Most `TLBI`s by address are for data. Under the lock, each would hold up every vCPU that has to find code just then, and
//! find nothing. So for each 32 MiB of addresses there is a count of the pages of code there, and of what was dropped there and
//! may still be run, and another one for each page, as a program has its data right beside its code. Where one of them is 0, nobody
//! can have found code, and there is nobody to wait for.
//!
//! **They are raised before the walk that lets anybody into the page.** A kernel writes its table, and then the count is read;
//! the walk comes after the count was raised. So one of the two sees the other: the count is there, or the walk is by the new
//! table. A larger mapping than a page is for pages that a `TLBI` doesn't name. Whoever finds one, and nobody had noted before
//! that there is any in these 32 MiB, notes it and walks once more. From then on the count for all of these says it alone. If the
//! mapping is even larger, every `TLBI` takes the lock.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::RangeInclusive;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering, fence};

use crate::orders::step;
use crate::placed::Chunked;
use crate::{Asked, Look, PAGE, Walks};

/// The bits of an address inside of one part.
pub(crate) const PART: u32 = 25;

/// Parts with one place count together. macOS has code in some hundred.
const PLACES: usize = 1 << 13;

/// A range of more parts than this isn't looked up.
const FEW: u64 = 8;
/// Nor by its pages one of more pages.
const FEW_PAGES: u64 = 64;

/// Pages with one place count together. There may be some ten thousand pages of code, many of them at the addresses of others.
const PAGES: usize = 1 << 17;

/// Beside the count of a part: some page of it was found by a mapping larger than a page.
const LARGER: u32 = 1 << 31;

#[derive(Clone)]
pub(crate) struct Parts(Arc<Counts>);

struct Counts {
    /// With [`LARGER`].
    parts: Box<[AtomicU32]>,
    pages: Chunked<AtomicU32>,
    /// What `pages` takes.
    bytes: AtomicUsize,
    has_wider: AtomicBool,
}

impl Default for Parts {
    fn default() -> Parts {
        Parts(Arc::new(Counts {
            parts: (0..PLACES).map(|_| AtomicU32::new(0)).collect(),
            pages: Chunked::new(PAGES, || AtomicU32::new(0)),
            bytes: AtomicUsize::new(0),
            has_wider: AtomicBool::new(false),
        }))
    }
}

/// The place of a number among so many.
const fn place(of: u64, places: usize) -> u64 {
    of.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (u64::BITS - places.ilog2())
}

/// That of a page's address.
const fn page(va: u64) -> u32 {
    place(va / PAGE, PAGES) as u32
}

impl Parts {
    fn of(&self, part: u64) -> &AtomicU32 {
        &self.0.parts[place(part, PLACES) as usize]
    }

    /// One more at this address, under the lock.
    pub(crate) fn add(&self, va: u64) {
        let made = self.0.pages.make(page(va));
        if made != 0 {
            self.0.bytes.fetch_add(made, Ordering::Relaxed);
        }
        for count in self.at(va) {
            step();
            count.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// One less, that nobody can be in any more.
    pub(crate) fn take(&self, va: u64) {
        for count in self.at(va) {
            step();
            let before = count.fetch_sub(1, Ordering::SeqCst);
            assert!(before & !LARGER != 0, "more code went than came");
        }
    }

    /// The bytes that it takes beside those that it always has.
    pub(crate) fn bytes(&self) -> usize {
        self.0.bytes.load(Ordering::Relaxed)
    }

    /// Both counts for an address, as far as there are.
    fn at(&self, va: u64) -> impl Iterator<Item = &AtomicU32> {
        [Some(self.of(va >> PART)), self.0.pages.get(page(va))]
            .into_iter()
            .flatten()
    }

    /// The count for the part that these pages are in.
    fn around(&self, pages: &[Asked]) -> &AtomicU32 {
        let va = pages.first().map_or(0, |page| page.key.va_page);
        self.of(va >> PART)
    }

    /// A vCPU's walk to some pages, by `look`. If it finds the first mapping of more than a page in a part, or of more than that, it is
    /// done again.
    pub(crate) fn walk(&self, pages: &mut [Asked], mut look: impl FnMut(&mut [Asked])) {
        let part = |page: &Asked| page.key.va_page >> PART;
        let each = |one: &Asked, other: &Asked| part(one) == part(other);
        let is_noted = |pages: &[Asked]| self.around(pages).load(Ordering::SeqCst) & LARGER != 0;
        loop {
            step();
            // Before the walk: whoever sees it noted later than a `TLBI` that saw it was not walks by the new tables.
            let was_wider = self.0.has_wider.load(Ordering::SeqCst);
            let mut parts = pages.chunk_by(each);
            // Nearly always there is one, and nothing in the list.
            let first = parts.next().is_none_or(is_noted);
            let others: Vec<bool> = parts.map(is_noted).collect();
            look(pages);
            let mut is_new = false;
            let known = [first].into_iter().chain(others);
            for (pages, was_noted) in pages.chunk_by(each).zip(known) {
                let found = pages.iter().filter_map(|page| page.found);
                let largest = found.map(|mapping| mapping.bits).max().unwrap_or(0);
                if largest > PART && !was_wider {
                    step();
                    self.0.has_wider.store(true, Ordering::SeqCst);
                    is_new = true;
                } else if largest > PAGE.ilog2() && largest <= PART && !was_noted {
                    step();
                    self.around(pages).fetch_or(LARGER, Ordering::SeqCst);
                    is_new = true;
                }
            }
            if !is_new {
                return;
            }
        }
    }

    /// Whether a `TLBI` for these addresses has nothing to do with code. The tables were written before.
    pub(crate) fn have_none(&self, va: &RangeInclusive<u64>) -> bool {
        let (first, last) = (va.start() >> PART, va.end() >> PART);
        if last.wrapping_sub(first) >= FEW {
            return false;
        }
        fence(Ordering::SeqCst);
        step();
        if self.0.has_wider.load(Ordering::SeqCst) {
            return false;
        }
        let counts = (first..=last).map(|part| self.of(part).load(Ordering::SeqCst));
        let all = counts.fold(0, |all, count| all | count);
        if all & !LARGER == 0 {
            return true;
        }
        let (start, end) = (va.start() / PAGE, va.end() / PAGE);
        let is_zero = |count: &AtomicU32| count.load(Ordering::SeqCst) == 0;
        all & LARGER == 0
            && end - start < FEW_PAGES
            && (start..=end).all(|at| self.0.pages.get(page(at * PAGE)).is_none_or(is_zero))
    }
}

/// A vCPU's tables, where each [walk](Parts::walk) sees to it that a `TLBI` knows of what it finds.
pub(crate) struct Counted<'a>(pub(crate) &'a Parts, pub(crate) &'a mut dyn Walks);

impl Walks for Counted<'_> {
    fn look(&mut self, pages: &mut [Asked]) {
        self.0.walk(pages, |pages| self.1.look(pages));
    }

    fn compare(&mut self, looks: &mut [Look]) {
        // They say something of pages that were looked at before, and what they were found by is noted since then.
        step();
        self.1.compare(looks);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use core::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::lock::Line;
    use crate::tests::{Come, delay};

    /// On two real CPUs, as it is their store buffers that this is about. One writes an entry and then looks for code, and the
    /// other brings the first code there and then walks. Without the fence in `have_none`, x86 lets the look go before the write.
    #[test]
    fn a_tlbi_finds_the_first_code_or_who_brings_it_finds_the_new_entry() {
        for has_code_beside in [false, true] {
            find_the_other(has_code_beside);
        }
    }

    fn find_the_other(has_code_beside: bool) {
        const VA: RangeInclusive<u64> = 5 << PART..=5 << PART;
        let parts = Parts::default();
        if has_code_beside {
            parts.add(VA.start() + PAGE);
        }
        // The entry, and another one beside it.
        let entries = Line([const { AtomicU64::new(0) }; 2]);
        let come = Come::default();
        let (had_none, is_last) = (AtomicBool::new(false), AtomicBool::new(false));
        let (mut rounds, mut missed) = (0, 0);
        let end = Instant::now() + Duration::from_millis(500);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for round in 1.. {
                    come.meet(0);
                    // It has the count at hand, and its write takes as long as another CPU has the entry's line.
                    core::hint::black_box(parts.have_none(&VA));
                    come.meet(0);
                    delay(round);
                    // As the guest does, by a store like any other.
                    entries.0[0].store(round, Ordering::Relaxed);
                    let has_none = parts.have_none(&VA);
                    had_none.store(has_none, Ordering::Relaxed);
                    come.meet(0);
                    if is_last.load(Ordering::Relaxed) {
                        break;
                    }
                }
            });
            for round in 1.. {
                entries.0[1].store(round, Ordering::SeqCst);
                come.meet(1);
                is_last.store(Instant::now() > end, Ordering::Relaxed);
                come.meet(1);
                delay(round / 16);
                parts.add(*VA.start());
                let found = entries.0[0].load(Ordering::SeqCst);
                come.meet(1);
                missed += u64::from(had_none.load(Ordering::Relaxed) && found != round);
                parts.take(*VA.start());
                rounds = round;
                if is_last.load(Ordering::Relaxed) {
                    break;
                }
            }
        });
        assert_eq!(
            missed, 0,
            "of {rounds} times neither found the other, code beside: {has_code_beside}"
        );
    }
}
