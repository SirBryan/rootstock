//! Which vCPU may run which page of code: a page has a number, and each vCPU a byte for each number.
//! It is not 0 once that vCPU has found the page by a walk of its own tables, until a `TLBI` or a drop takes it back.
//! The gate in front of every entry that is reached from elsewhere asks for it.
//!
//! Bytes are written with the lock of what their vCPU has found, and read by all others without it. So a mark is set before
//! its vCPU goes to the page, and whoever takes one waits, as after every drop, until all were quiet.

use alloc::boxed::Box;
use alloc::vec;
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

/// The numbers, of runs or of pages, that none has.
pub(crate) struct Numbers {
    /// A bit for each, set while nobody has it: so it takes no more memory however many are given back.
    free: Box<[u64]>,
    /// No word before this one has a free number.
    first: usize,
}

impl Numbers {
    /// All below `most`, which 64 divides.
    pub(crate) fn new(most: usize) -> Numbers {
        assert!(most.is_multiple_of(64), "{most} numbers");
        Numbers {
            free: vec![u64::MAX; most / 64].into(),
            first: 0,
        }
    }

    /// The lowest, so that what they name lies in few pages of memory.
    pub(crate) fn take(&mut self) -> Option<u32> {
        let words = &mut self.free[self.first..];
        let next = words.iter().position(|&word| word != 0);
        self.first += next.unwrap_or(words.len());
        let word = self.free.get_mut(self.first)?;
        let bit = word.trailing_zeros();
        *word &= *word - 1;
        Some(self.first as u32 * u64::BITS + bit)
    }

    /// Nobody can go by its marks or its record any more, and nothing leads there.
    pub(crate) fn give(&mut self, number: u32) {
        let (word, bit) = ((number / u64::BITS) as usize, 1 << (number % u64::BITS));
        assert!(self.free[word] & bit == 0, "a number was given back twice");
        self.free[word] |= bit;
        self.first = self.first.min(word);
    }

    /// Has only so many left.
    #[cfg(test)]
    pub(crate) fn leave(&mut self, count: usize) {
        let mut left = count;
        for word in &mut self.free {
            while word.count_ones() as usize > left {
                *word &= *word - 1;
            }
            left -= word.count_ones() as usize;
        }
    }

    /// How many somebody has.
    #[cfg(all(test, not(feature = "orders")))]
    pub(crate) fn taken(&self) -> usize {
        self.free
            .iter()
            .map(|word| word.count_zeros() as usize)
            .sum()
    }

    /// Whether there is one.
    pub(crate) fn has_left(&self) -> bool {
        self.free[self.first..].iter().any(|&word| word != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lowest_number_goes_first_until_none_is_left() {
        let mut numbers = Numbers::new(MARKS);
        for number in 0..MARKS as u32 {
            assert!(numbers.has_left());
            assert_eq!(numbers.take(), Some(number));
        }
        assert_eq!((numbers.has_left(), numbers.take()), (false, None));
        for number in [70_000, 5, 64] {
            numbers.give(number);
        }
        let taken = [(); 4].map(|()| numbers.take());
        assert_eq!(taken, [Some(5), Some(64), Some(70_000), None]);
    }
}
