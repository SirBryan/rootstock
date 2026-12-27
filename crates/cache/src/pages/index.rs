//! Which pages of code there are with some key. A key may have many, and nobody takes a lock: neither whoever looks,
//! which is a hot path, nor whoever adds or removes one.
//!
//! What is there for a page is one word, which never moves: so whoever looks finds each that was there all the time that he
//! looked. The word has some bits of the key beside the number, and those of another key may be the same. So the record
//! that the number leads to is asked whether it is the one.

use alloc::boxed::Box;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use super::Number;
use crate::orders::step;

/// So many lines there are from the start at most, for as many keys as there may be pages.
const LINES: u32 = 1 << 14;
/// As many bytes of code as a line's pages have, or more: a page has some 16 KiB.
const EACH: u32 = 1 << 16;
/// Words in a line.
const WORDS: usize = 14;
/// Nothing, as a number has its lowest bit set here.
const EMPTY: u32 = 0;
/// The bits of a word that are the number's.
const NUMBER: u32 = Number::MOST.ilog2() + 1;

#[repr(align(64))]
struct Line {
    /// The line that goes on, if these were all taken once. It stays, as there will be as many again.
    next: AtomicPtr<Line>,
    words: [AtomicU32; WORDS],
}

const _: () = assert!(size_of::<Line>() == 64);

impl Line {
    const fn new() -> Line {
        Line {
            next: AtomicPtr::new(ptr::null_mut()),
            words: [const { AtomicU32::new(EMPTY) }; WORDS],
        }
    }

    fn next(&self) -> Option<&Line> {
        let next = self.next.load(Ordering::Acquire);
        // SAFETY: `grow` made it of a box, which stays as long as this line and is lent to nobody mutably.
        unsafe { next.as_ref() }
    }

    /// The line behind this one, which is the last.
    fn grow(&self) -> &Line {
        let made = Box::into_raw(Box::new(Line::new()));
        let (none, order) = (ptr::null_mut(), Ordering::AcqRel);
        let there = self
            .next
            .compare_exchange(none, made, order, Ordering::Acquire);
        let next = there.map_or_else(
            |there| {
                // SAFETY: somebody else was quicker, and nobody has seen this one.
                drop(unsafe { Box::from_raw(made) });
                there
            },
            |_| made,
        );
        // SAFETY: as in `next`.
        unsafe { &*next }
    }
}

pub(crate) struct Index(Box<[Line]>);

impl Index {
    /// For the pages that so many bytes of code are made from.
    pub(crate) fn new(code: u32) -> Index {
        let lines = (code / EACH).clamp(4, LINES).next_power_of_two();
        Index((0..lines).map(|_| Line::new()).collect())
    }

    /// The bytes that it takes, without the lines that came later.
    pub(crate) fn bytes(&self) -> usize {
        size_of_val(&*self.0)
    }

    /// The first line for a key, and what a word there has besides the number.
    fn at(&self, key: u64) -> (&Line, u32) {
        let mixed = key.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mixed = (mixed ^ mixed >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93);
        let line = mixed >> (u64::BITS - self.0.len().ilog2());
        (&self.0[line as usize], (mixed as u32) << NUMBER)
    }

    fn lines(first: &Line) -> impl Iterator<Item = &Line> {
        core::iter::successors(Some(first), |line| line.next())
    }

    /// All pages with this key, and maybe some of others. One that is added or removed meanwhile may be among them or not.
    pub(crate) fn each(&self, key: u64, mut each: impl FnMut(Number)) {
        let (first, tag) = self.at(key);
        for line in Index::lines(first) {
            step();
            for word in &line.words {
                // What its record had before is seen with it.
                let word = word.load(Ordering::Acquire);
                if word != EMPTY && word >> NUMBER == tag >> NUMBER {
                    each(Number((word & ((1 << NUMBER) - 1)) >> 1));
                }
            }
        }
    }

    pub(crate) fn add(&self, key: u64, Number(number): Number) {
        let (mut line, tag) = self.at(key);
        let new = tag | number << 1 | 1;
        loop {
            step();
            for word in &line.words {
                let is_free = word.load(Ordering::Relaxed) == EMPTY;
                let (done, not) = (Ordering::SeqCst, Ordering::Relaxed);
                if is_free && word.compare_exchange(EMPTY, new, done, not).is_ok() {
                    return;
                }
            }
            line = line.next().unwrap_or_else(|| line.grow());
        }
    }

    /// Removes what was added for a page by this key. Nobody else does so at the same time.
    pub(crate) fn remove(&self, key: u64, Number(number): Number) {
        let (first, tag) = self.at(key);
        let its = tag | number << 1 | 1;
        let mut words = Index::lines(first).flat_map(|line| &line.words);
        let word = words.find(|word| word.load(Ordering::Relaxed) == its);
        assert!(word.is_some(), "a page was not in an index");
        if let Some(word) = word {
            step();
            word.store(EMPTY, Ordering::SeqCst);
        }
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        for line in &mut self.0 {
            let mut next = core::mem::replace(line.next.get_mut(), ptr::null_mut());
            while !next.is_null() {
                // SAFETY: `grow` made it of a box, and nobody has the index any more.
                let mut line = unsafe { Box::from_raw(next) };
                next = core::mem::replace(line.next.get_mut(), ptr::null_mut());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use alloc::vec::Vec;
    use core::sync::atomic::AtomicBool;

    use super::*;

    fn all(index: &Index, key: u64) -> Vec<u32> {
        let mut found = Vec::new();
        index.each(key, |number| found.push(number.0));
        found
    }

    #[test]
    fn a_key_may_have_more_pages_than_a_line_has_words() {
        let index = Index::new(1 << 24);
        for number in 0..100 {
            index.add(7, Number(number));
        }
        index.add(8, Number(Number::MOST - 1));
        assert_eq!(all(&index, 7), (0..100).collect::<Vec<_>>());
        assert_eq!(all(&index, 8), [Number::MOST - 1]);
        for number in 1..99 {
            index.remove(7, Number(number));
        }
        assert_eq!(all(&index, 7), [0, 99]);
        index.add(7, Number(200));
        assert_eq!(all(&index, 7), [0, 200, 99], "in the first free word");
    }

    #[test]
    fn what_stays_is_found_while_others_come_and_go() {
        let index = Index::new(1 << 24);
        let done = AtomicBool::new(false);
        // Among the others, so that some that go are before it and some behind.
        for number in 0..50 {
            index.add(7, Number(number));
        }
        std::thread::scope(|scope| {
            for thread in 0..2 {
                let (index, done) = (&index, &done);
                scope.spawn(move || {
                    for round in 0..2000 {
                        let base = 100 + thread * 100 + round % 7;
                        (base..base + 40).for_each(|number| index.add(7, Number(number)));
                        (base..base + 40).for_each(|number| index.remove(7, Number(number)));
                    }
                    done.store(true, Ordering::Relaxed);
                });
            }
            while !done.load(Ordering::Relaxed) {
                let found = all(&index, 7);
                assert!((0..50).all(|number| found.iter().filter(|&&n| n == number).count() == 1));
                assert!(
                    found
                        .iter()
                        .all(|&number| number < 50 || (100..300).contains(&number))
                );
            }
        });
        assert_eq!(all(&index, 7), (0..50).collect::<Vec<_>>());
    }
}
