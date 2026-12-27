//! Which vCPU may run which page of code: a page has a number, and each vCPU a byte for each number.
//! It is not 0 once that vCPU has found the page by a walk of its own tables, until a `TLBI` or a drop takes it back.
//! The gate in front of every entry that is reached from elsewhere asks for it.
//!
//! Bytes are written with the lock of what their vCPU has found, and read by all others without it. So a mark is set before
//! its vCPU goes to the page, and whoever takes one waits, as after every drop, until all were quiet.

use alloc::boxed::Box;
use alloc::collections::BinaryHeap;
use core::cmp::Reverse;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::orders::step;

/// How many pages can have a number.
pub const MARKS: usize = 1 << 17;

/// One vCPU's, for each number.
pub type MarkSet = [AtomicU8; MARKS];

/// The marks of every vCPU, for those that read them.
#[derive(Clone)]
pub(crate) struct Marks(Box<[&'static MarkSet]>);

impl Marks {
    /// `None` where pages have no marks.
    pub(crate) fn new(sets: Box<[&'static MarkSet]>) -> Marks {
        Marks(sets)
    }

    pub(crate) fn cpus(&self) -> usize {
        self.0.len()
    }

    /// Whether vCPU `cpu` has found the page.
    pub(crate) fn has(&self, cpu: usize, number: u32) -> bool {
        step();
        self.0[cpu][number as usize].load(Ordering::SeqCst) != 0
    }

    /// It has, just now. True if it had not before.
    pub(crate) fn set(&self, cpu: usize, number: u32) -> bool {
        let mark = &self.0[cpu][number as usize];
        if mark.load(Ordering::Relaxed) != 0 {
            return false;
        }
        step();
        mark.store(1, Ordering::Release);
        true
    }

    /// Takes the mark of one vCPU. True if there was one.
    pub(crate) fn take(&self, cpu: usize, number: u32) -> bool {
        let mark = &self.0[cpu][number as usize];
        let had = mark.load(Ordering::Relaxed) != 0;
        if had {
            step();
            mark.store(0, Ordering::Release);
        }
        had
    }
}

/// The numbers that no page has.
pub(crate) struct Numbers {
    /// From here on none was ever given out.
    next: u32,
    given_back: BinaryHeap<Reverse<u32>>,
}

impl Numbers {
    pub(crate) const fn new() -> Numbers {
        Numbers {
            next: 0,
            given_back: BinaryHeap::new(),
        }
    }

    /// The lowest, so that marks lie in few pages of memory.
    pub(crate) fn take(&mut self) -> Option<u32> {
        if let Some(Reverse(number)) = self.given_back.pop() {
            return Some(number);
        }
        let number = self.next;
        self.next += u32::from(self.left() > 0);
        ((number as usize) < MARKS).then_some(number)
    }

    /// Nobody can go by its marks any more, and there are none.
    pub(crate) fn give(&mut self, number: u32) {
        self.given_back.push(Reverse(number));
    }

    /// How many there are.
    pub(crate) fn left(&self) -> usize {
        MARKS - self.next as usize + self.given_back.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lowest_number_goes_first_and_there_are_no_more_than_marks() {
        let mut numbers = Numbers::new();
        assert_eq!([0, 1, 2].map(|_| numbers.take()), [0, 1, 2].map(Some));
        numbers.give(1);
        numbers.give(0);
        assert_eq!([0, 1, 3].map(|_| numbers.take()), [0, 1, 3].map(Some));
        for _ in 4..MARKS {
            assert!(numbers.take().is_some());
        }
        assert_eq!((numbers.left(), numbers.take()), (0, None));
        numbers.give(7);
        assert_eq!((numbers.take(), numbers.take()), (Some(7), None));
    }
}
