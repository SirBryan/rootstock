//! How much code there is at which addresses, read without the cache's lock.
//!
//! Most `TLBI`s by address are for data. Under the lock, each would hold up every vCPU that has to find code just then, and
//! find nothing. So for each 32 MiB of addresses there is a count of the pages of code there, and of what was dropped there and
//! may still be run. Where it is 0, nobody can have found code, and there is nobody to wait for.
//!
//! **It is raised before the walk that lets anybody into the page.** A kernel writes its table, and then the count is read;
//! the walk comes after the count was raised. So one of the two sees the other: the count is there, or the walk is by the new
//! table. A larger mapping than 32 MiB is for pages that a `TLBI` doesn't name. Whoever finds one, and nobody had noted before
//! that there is any, notes it and walks once more. From then on every `TLBI` takes the lock.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::ops::RangeInclusive;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering, fence};

use crate::Asked;
use crate::orders::step;

/// The bits of an address inside of one part.
pub(crate) const PART: u32 = 25;

/// Parts with one place count together. macOS has code in some hundred.
const PLACES: usize = 1 << 13;

/// A range of more parts than this isn't looked up.
const FEW: u64 = 8;

#[derive(Clone)]
pub(crate) struct Parts(Arc<Counts>);

struct Counts {
    pages: Box<[AtomicU32]>,
    has_wider: AtomicBool,
}

impl Default for Parts {
    fn default() -> Parts {
        Parts(Arc::new(Counts {
            pages: (0..PLACES).map(|_| AtomicU32::new(0)).collect(),
            has_wider: AtomicBool::new(false),
        }))
    }
}

impl Parts {
    fn of(&self, part: u64) -> &AtomicU32 {
        let hash = part.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (u64::BITS - PLACES.ilog2());
        &self.0.pages[hash as usize]
    }

    /// One more at this address, under the lock.
    pub(crate) fn add(&self, va: u64) {
        step();
        self.of(va >> PART).fetch_add(1, Ordering::SeqCst);
    }

    /// One less, that nobody can be in any more.
    pub(crate) fn take(&self, va: u64) {
        step();
        let before = self.of(va >> PART).fetch_sub(1, Ordering::SeqCst);
        assert!(before != 0, "more code went than came");
    }

    /// A vCPU's walk to some pages, by `look`. If it finds the first mapping of more than a part, it is done again.
    pub(crate) fn walk(&self, pages: &mut [Asked], look: &mut dyn FnMut(&mut [Asked])) {
        loop {
            step();
            // Before the walk: whoever sees it set later than a `TLBI` that saw it unset walks by the new tables.
            let was_known = self.0.has_wider.load(Ordering::SeqCst);
            look(pages);
            let mut found = pages.iter().filter_map(|page| page.found);
            if was_known || !found.any(|mapping| mapping.bits > PART) {
                return;
            }
            step();
            self.0.has_wider.store(true, Ordering::SeqCst);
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
        !self.0.has_wider.load(Ordering::SeqCst)
            && (first..=last).all(|part| self.of(part).load(Ordering::SeqCst) == 0)
    }
}
