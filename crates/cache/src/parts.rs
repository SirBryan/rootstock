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

#[cfg(test)]
mod tests {
    extern crate std;

    use core::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::lock::Line;

    /// Each of the two writes its own.
    struct Come([Line<AtomicU64>; 2]);

    impl Come {
        /// Waits until the other has come as often. Whoever waits for long leaves its CPU to that one.
        fn meet(&self, me: usize) {
            let n = self.0[me].0.fetch_add(1, Ordering::SeqCst) + 1;
            let mut turns = 0u32;
            while self.0[1 - me].0.load(Ordering::SeqCst) < n {
                turns += 1;
                if turns.is_multiple_of(10_000) {
                    std::thread::yield_now();
                } else {
                    core::hint::spin_loop();
                }
            }
        }
    }

    /// Some cycles, others in each round: the two are never at the start at the same time.
    fn delay(round: u64) {
        (0..round % 16 * 16).for_each(|n| {
            core::hint::black_box(n);
        });
    }

    /// On two real CPUs, as it is their store buffers that this is about. One writes an entry and then looks for code, and the
    /// other brings the first code there and then walks. Without the fence in `have_none`, x86 lets the look go before the write.
    #[test]
    fn a_tlbi_finds_the_first_code_or_who_brings_it_finds_the_new_entry() {
        const VA: RangeInclusive<u64> = 5 << PART..=5 << PART;
        let parts = Parts::default();
        // The entry, and another one beside it.
        let entries = Line([const { AtomicU64::new(0) }; 2]);
        let come = Come([const { Line(AtomicU64::new(0)) }; 2]);
        let (had_none, is_last) = (AtomicBool::new(false), AtomicBool::new(false));
        let (mut rounds, mut missed) = (0, 0);
        let end = Instant::now() + Duration::from_secs(1);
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
        assert_eq!(missed, 0, "of {rounds} times neither found the other");
    }
}
