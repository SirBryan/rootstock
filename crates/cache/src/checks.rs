//! What a vCPU may enter, for a monitor that compares it with ARM's tables: the feature `checks`.

use alloc::vec::Vec;

use crate::runs::Runs;
use crate::{Cache, Key, MARKS};

/// Some pages of a run whose mark a vCPU has, as the gates read it.
#[derive(Debug)]
pub struct Marked {
    pub number: u32,
    /// EL0 has found them by global mappings, for all programs.
    pub is_common: bool,
    pub pages: Vec<Key>,
}

/// Where the last look has ended: a run's number, and how many of its pages have been seen.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    number: u32,
    seen: usize,
}

impl Place {
    pub const FIRST: Place = Place { number: 0, seen: 0 };
}

/// How many pages one look gives, and how many numbers it goes through for them.
const PAGES: usize = 32;
const NUMBERS: usize = 2048;

impl Cache {
    /// The next pages, in the order of the runs' numbers and round again, that gates let vCPU `cpu` into at a level.
    pub fn marked(&self, cpu: usize, el1: bool, place: &mut Place) -> Option<Marked> {
        let runs = self.runs.as_ref()?;
        for _ in 0..NUMBERS {
            let Place { number, seen } = *place;
            let marked = Some(()).filter(|()| runs.marks.has(cpu, number));
            let marked = marked.and_then(|()| runs.pages_of(number, el1, seen, PAGES));
            if let Some((is_common, pages)) = marked
                && !pages.is_empty()
            {
                place.seen += pages.len();
                return Some(Marked {
                    number,
                    is_common,
                    pages,
                });
            }
            *place = Place {
                number: (number + 1) % MARKS as u32,
                seen: 0,
            };
        }
        None
    }

    /// Whether gates let vCPU `cpu` into the page now, as one of the run with that number.
    #[must_use]
    pub fn lets_in(&self, cpu: usize, number: u32, key: &Key) -> bool {
        (self.runs.as_ref()).is_some_and(|runs| runs.has_page(number, key) && runs.has(cpu, number))
    }

    /// Whether vCPU `cpu`, which is in no translated code, has lost the mark of a page without a moment for it: it would go on there
    /// by its return stack, and nobody would wait for it.
    ///
    /// Whoever takes a mark counts the moment only behind that, but with one of these three locks held all the time. So with
    /// all of them here, either both have been done or none.
    #[must_use]
    pub fn has_lost(&self, cpu: usize, key: &Key) -> bool {
        let Some(runs) = &self.runs else {
            return false;
        };
        let inner = self.inner.lock();
        let number = inner.number(key);
        let has = |runs: &Runs, number| runs.holding(cpu, number, || runs.has(cpu, number));
        let has = number.is_some_and(|number| has(runs, number));
        !has && self.is_quiet_since_all(cpu)
    }

    /// Whether vCPU `cpu` has been quiet since every drop that there was.
    #[must_use]
    pub fn is_quiet_since_all(&self, cpu: usize) -> bool {
        self.moments.is_quiet_since_all(cpu)
    }
}
