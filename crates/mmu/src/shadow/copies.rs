//! What ARM's tables of the last level said when this vCPU last compared them with its own: a copy of each 4 KiB that was
//! compared again and again.
//!
//! A program's own tables are written from one time it runs to the next, a few of them each time, and mostly for pages that nobody has yet. To find
//! that nothing else has changed took a look at each x86 entry and at ARM's beside it: some 200 of the CPU's lines for 4 KiB of ARM's, and a
//! calculation for each. With a copy it is 64 lines against 64.
//!
//! **What a copy says of an entry is true for ours**: whatever this vCPU has mapped by an entry of ARM's is right for the word in the copy, or the
//! copy says [`UNKNOWN`]. So:
//!
//! 1. A fill makes the word unknown, as the entry that it read may be another one than the copy has. So it is for each page that comes beside it.
//! 2. A word that is not ARM's any more is looked at: if ours is still right for ARM's, or there is none, the copy gets it.
//! 3. Entries of ours that go leave the copy as it is, also where all of a set go: it speaks of nothing then, and what comes there is unknown.
//! 4. What a word means is said by the tables above it too, so a copy of one table is of no use for another one, even with the same words.
//!
//! The high half has them as well, as one more set. A kernel writes to some of its tables all the time.
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use regret::Bound;

use super::{LINE, WORDS, many, ones};
use crate::walk::LastTable;

/// So many copies a vCPU has, 4 KiB each, and so many of them one set.
const MOST: usize = 128;
const OF_A_SET: usize = 16;
/// The word of an entry that nothing is known of. No entry looks so, as a [table](LastTable) gives them without the bits that say nothing.
const UNKNOWN: u64 = !0;
/// Places for pieces that were compared once.
const ONCE: usize = 64;

/// A piece of ARM's table of the last level, 512 entries, and whose it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    set: usize,
    /// Its first address, and the table as [`LastTable::packed`].
    va: u64,
    of: u64,
    /// The address bits of an entry.
    page: u32,
}

#[derive(Debug)]
pub(super) struct Copies {
    /// The vCPU's.
    cpu: usize,
    words: Vec<u64>,
    /// What each is of, and when it was used last.
    of: Box<[Option<(Piece, u64)>; MOST]>,
    /// Which ones each set has.
    sets: Vec<Vec<u8>>,
    /// Pieces that were compared once and when, each at a place that its address gives it.
    once: Box<[Option<(Piece, u64)>; ONCE]>,
    /// How many comparisons there were.
    clock: u64,
}

impl Copies {
    pub(super) fn new(cpu: usize, sets: usize) -> Copies {
        Copies {
            cpu,
            words: vec![0; MOST * WORDS],
            of: many(None),
            sets: (0..sets).map(|_| Vec::with_capacity(OF_A_SET)).collect(),
            once: many(None),
            clock: 0,
        }
    }

    /// A comparison begins.
    pub(super) fn begin(&mut self) {
        self.clock += 1;
    }

    fn find(&self, set: usize, va: u64) -> Option<usize> {
        let mut all = self.sets[set].iter().map(|&copy| usize::from(copy));
        all.find(|&copy| {
            self.of[copy].is_some_and(|(piece, _)| (piece.va ^ va) >> (piece.page + 9) == 0)
        })
    }

    /// The name of a piece, for whoever counts.
    fn named(&self, piece: &Piece) -> u64 {
        regret::hash(&[self.cpu as u64, piece.set as u64, piece.va, piece.of])
    }

    fn give_up(&mut self, copy: usize) {
        if let Some((piece, _)) = self.of[copy].take() {
            self.sets[piece.set].retain(|&other| usize::from(other) != copy);
        }
    }

    /// An entry of the set comes for these addresses. `false`: there is no copy of its piece.
    pub(super) fn filled(&mut self, set: usize, (va, bits): (u64, u32)) -> bool {
        let Some(copy) = self.find(set, va) else {
            return false;
        };
        let Some((piece, _)) = self.of[copy] else {
            return false;
        };
        let first = (va >> piece.page) as usize % WORDS;
        let last = first + (1 << bits.saturating_sub(piece.page));
        self.words[copy * WORDS + first..copy * WORDS + last.min(WORDS)].fill(UNKNOWN);
        true
    }

    /// The copy of the piece with `va`, whose entries are about to be compared. `None`: it was not compared before, or the set has too many.
    pub(super) fn of(&mut self, set: usize, table: &LastTable, va: u64) -> Option<&mut [u64]> {
        let page = table.page_bits();
        let piece = Piece {
            set,
            va: va >> (page + 9) << (page + 9),
            of: table.packed(),
            page,
        };
        let copy = match self.find(set, va) {
            Some(copy) if self.of[copy].is_some_and(|(old, _)| old == piece) => copy,
            Some(copy) => {
                self.give_up(copy);
                return None;
            }
            None => {
                let once = &mut self.once[(va >> (page + 9)) as usize % ONCE];
                let before = once.replace((piece, self.clock));
                if before.is_none_or(|(old, when)| old != piece || when == self.clock) {
                    return None;
                }
                let used = |copy: &usize| self.of[*copy].map_or(0, |(_, used)| used);
                let its = self.sets[set].iter().map(|&copy| usize::from(copy));
                let copy = if self.sets[set].len() == OF_A_SET {
                    its.min_by_key(used)
                } else {
                    (0..MOST).min_by_key(used)
                }?;
                if let Some((old, _)) = &self.of[copy] {
                    regret::thrown(Bound::Copies, self.named(old));
                }
                regret::needed(Bound::Copies, self.named(&piece)).cost(0);
                self.give_up(copy);
                self.sets[set].push(copy as u8);
                self.words[copy * WORDS..][..WORDS].fill(UNKNOWN);
                copy
            }
        };
        self.of[copy] = Some((piece, self.clock));
        Some(&mut self.words[copy * WORDS..][..WORDS])
    }
}

/// The entries that aren't as the copy has them, of one line of ARM's: a bit for each.
pub(super) fn others(arms: &[u64; LINE], known: &[u64]) -> impl Iterator<Item = usize> + use<> {
    let bits = arms.iter().zip(known).enumerate();
    ones(bits.fold(0, |all, (n, (arm, known))| {
        all | u64::from(arm != known) << n
    }))
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::collections::HashMap;

    use super::*;
    use crate::walk::{Tables, Walker};
    use crate::{Regime, Registers};

    /// Every table leads to one table of the last level, and the walk to that says which.
    struct Same;
    impl Tables for Same {
        fn read(&self, at: u64) -> Option<u64> {
            Some(at >> 16 << 16 | 3)
        }
    }

    /// The programs of the simulated machine have little memory. Here there are more pieces than copies, all in all and in one set.
    #[test]
    fn a_copy_has_what_was_written_last_of_all_that_has_not_come_since() {
        const SETS: usize = 12;
        const PIECES: usize = 24;
        for (granule, page) in [(0, 12), (2, 14), (1, 16)] {
            let mut state = 1_u64;
            let mut below = |n: usize| {
                state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                (state >> 33) as usize % n
            };
            let regime = |table: usize| {
                Regime::new(&Registers {
                    sctlr: 1,
                    tcr: 17 | granule << 14 | 1 << 23,
                    ttbr0: (table as u64 + 1) << 16,
                    pa_bits: 40,
                    ..Registers::default()
                })
                .unwrap()
            };
            let regimes = [regime(0), regime(1)];
            let mut copies = Copies::new(0, SETS);
            // By set and piece: the table, and what its copy got.
            let mut written: HashMap<(usize, usize), (usize, Vec<u64>)> = HashMap::new();
            let (mut known, mut anew) = (0, 0);
            for round in 0..60_000 {
                // One program has more than the others.
                let set = if below(3) == 0 { 0 } else { below(SETS) };
                let piece = below(if set == 0 { PIECES } else { 12 });
                let start = (piece as u64) << (page + 9);
                if below(2) == 0 {
                    let bits = [0, 0, 4][below(3)];
                    let first = below(WORDS) >> bits << bits;
                    let come = first..first + (1 << bits);
                    let there = copies.filled(set, (start + ((first as u64) << page), page + bits));
                    if let Some((_, words)) = written.get_mut(&(set, piece)) {
                        words[come].fill(UNKNOWN);
                    } else {
                        assert!(!there, "there was never a copy of it");
                    }
                    continue;
                }
                let table = usize::from(below(20) == 0);
                let of = Walker::new(&Same, &regimes[table]).last_table(start, false);
                copies.begin();
                let Some(words) = copies.of(set, &of.unwrap(), start) else {
                    continue;
                };
                let is_new = words.iter().all(|&word| word == UNKNOWN);
                match written.get(&(set, piece)) {
                    Some((of, before)) if *of == table && !is_new => {
                        assert_eq!(words, before, "{page}: round {round}, {set}, {piece}");
                        known += 1;
                    }
                    _ => {
                        assert!(is_new, "{page}: round {round}, {set}, {piece}");
                        anew += 1;
                    }
                }
                words.fill(round);
                written.insert((set, piece), (table, words.to_vec()));
            }
            assert!(known > 1000 && anew > 1000, "{known} {anew}");
        }
    }
}
