//! From which of ARM's tables this vCPU has the global pages of the low half: macOS's libraries, which all programs have.
//!
//! A `TLBI` by address for one ASID takes them from every address space, wherever it touches them. macOS does one over gigabytes
//! at least once for each program that ends, and nothing of the libraries has changed then. To go through all that dozens of
//! spaces have of them, drop it, and fill it again is dear, so a vCPU asks first whether it can matter to the others: **a `TLBI`
//! for one ASID means nothing to other spaces where nobody has written to ARM's tables since all that they have there was read.**
//! From the tables above the last level it takes nothing of another ASID's.
//!
//! 1. For each 32 MiB, what one ARM table of the last level is for, this vCPU knows that table, and for each 4 KiB of it the
//!    [word](super::watch) that says when it was written. The word was read before any global entry that some space has from
//!    there, and is of use only if all vCPUs kept the page then.
//! 2. An entry is read, or read again behind a barrier, after its 32 MiB have come to be known. If they are not, for one of
//!    these reasons, each `TLBI` is for all: a second ARM table is for the same addresses, or a table is not in pages of 16 KiB.
//! 3. A `TLBI` that is for all has the entries go from each space before that is used again. So the words are read anew just before
//!    that is said.
//!
//! This is on the way of each `TLBI`: it reads some words for each 32 MiB of libraries that it touches.
use alloc::boxed::Box;

use super::{Hardware, PIECE_BITS, PIECES, many, watch::Watch};

/// What one ARM table of the last level is for, in pages of 16 KiB.
const LAST_LEVEL: u64 = 1 << PIECE_BITS;

/// So many times 32 MiB with global pages are known, of any place. macOS's libraries have some 160. Beyond that, each `TLBI`
/// that touches a global page is for all.
const PLACES: usize = 512;
/// A table of the last level in pages of 4 KiB, and how much one of these is for.
const QUARTERS: usize = 4;
const QUARTER: u64 = LAST_LEVEL / QUARTERS as u64;
/// What was asked for may have been lost, or given up.
const AGAIN: u8 = 63;
/// A `TLBI` becomes at most so many that are for all.
pub(super) const PARTS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Table {
    /// All that there was from here goes.
    None,
    /// Where it is in ARM's physical memory.
    One(u64),
    Several,
}

#[derive(Clone, Copy, Debug)]
struct Place {
    /// Its first address.
    va: u64,
    table: Table,
    words: [u64; QUARTERS],
    /// How many `TLBI`s are to come until this vCPU says again that a page is worth it to be kept.
    asked: [u8; QUARTERS],
}

#[derive(Debug)]
pub(super) struct Origins {
    places: Box<[Place; PLACES]>,
    count: usize,
    /// By [`super::pieces`]: one more than the number of the place.
    numbers: Box<[u16; PIECES]>,
    /// Some global page is of no place.
    is_beyond: bool,
    /// Some page of ARM's tables that a `TLBI` was about isn't kept by all.
    pub(super) is_open: bool,
}

/// First and last addresses.
type Part = (u64, u64);

/// Parts of a range, in order: the last one has all that there is no room for.
#[derive(Clone, Copy, Debug)]
pub(super) struct Parts {
    parts: [Part; PARTS],
    count: usize,
}

impl Parts {
    const NONE: Parts = Parts {
        parts: [(0, 0); PARTS],
        count: 0,
    };

    pub(super) fn iter(&self) -> impl Iterator<Item = Part> + use<> {
        self.parts.into_iter().take(self.count)
    }

    fn add(&mut self, part: Part) {
        let last = self.count.checked_sub(1).map(|n| &mut self.parts[n]);
        match last {
            Some(last) if last.1.wrapping_add(1) == part.0 || self.count == PARTS => {
                *last = (last.0.min(part.0), last.1.max(part.1));
            }
            _ => {
                self.parts[self.count] = part;
                self.count += 1;
            }
        }
    }
}

impl Origins {
    pub(super) fn new() -> Origins {
        Origins {
            places: many(Place {
                va: 0,
                table: Table::None,
                words: [0; QUARTERS],
                asked: [0; QUARTERS],
            }),
            count: 0,
            numbers: many(0),
            is_beyond: false,
            is_open: false,
        }
    }

    /// No space has anything any more.
    pub(super) fn forget(&mut self) {
        for place in &self.places[..self.count] {
            self.numbers[(place.va / LAST_LEVEL) as usize % PIECES] = 0;
        }
        self.count = 0;
        self.is_beyond = false;
    }

    /// A global page at `va` comes into the tables in use, from ARM's table of the last level at `table`, or from anything else.
    /// Before the page's entry is read for the last time.
    pub(super) fn add<H: Hardware>(&mut self, h: &H, watch: &Watch, va: u64, table: Option<u64>) {
        let va = va & !(LAST_LEVEL - 1);
        let number = &mut self.numbers[(va / LAST_LEVEL) as usize % PIECES];
        if *number == 0 {
            if self.count == PLACES {
                self.is_beyond = true;
                return;
            }
            self.places[self.count] = Place {
                va,
                table: Table::None,
                words: [0; QUARTERS],
                asked: [0; QUARTERS],
            };
            self.count += 1;
            *number = self.count as u16;
        }
        let place = &mut self.places[usize::from(*number) - 1];
        if place.va != va {
            self.is_beyond = true;
            return;
        }
        match (place.table, table) {
            (Table::One(known), Some(table)) if known == table => (),
            (Table::None, Some(table)) => {
                place.table = Table::One(table);
                place.words = words(h, watch, table);
            }
            _ => place.table = Table::Several,
        }
    }

    /// Where a `TLBI` for one ASID about `part` is for all others too. They are to drop their global pages there before they are used
    /// again, and the set in use at once: from now on that counts as done.
    pub(super) fn changed<H: Hardware>(&mut self, h: &H, watch: &Watch, part: Part) -> Parts {
        let mut parts = Parts::NONE;
        let is_open = &mut self.is_open;
        if self.is_beyond {
            parts.add(part);
            return parts;
        }
        let few = (part.1 / LAST_LEVEL - part.0 / LAST_LEVEL) < self.count as u64;
        if few {
            for number in part.0 / LAST_LEVEL..=part.1 / LAST_LEVEL {
                let at = usize::from(self.numbers[number as usize % PIECES]);
                if let Some(place) = at.checked_sub(1).map(|at| &mut self.places[at])
                    && place.va == number * LAST_LEVEL
                {
                    *is_open |= place.ask(h, watch, part, &mut parts);
                }
            }
        } else {
            for place in &mut self.places[..self.count] {
                *is_open |= place.ask(h, watch, part, &mut parts);
            }
        }
        parts
    }
}

impl Place {
    /// Whether some page of its table isn't kept by all.
    fn ask<H: Hardware>(&mut self, h: &H, watch: &Watch, part: Part, parts: &mut Parts) -> bool {
        let all = (self.va, self.va + (LAST_LEVEL - 1));
        let Some(here) = common(all, part) else {
            return false;
        };
        let Table::One(table) = self.table else {
            if self.table == Table::Several {
                parts.add(here);
                if here == all {
                    self.table = Table::None;
                }
            }
            return false;
        };
        let mut is_open = false;
        let now = words(h, watch, table);
        for (n, (known, now)) in self.words.iter_mut().zip(now).enumerate() {
            let first = self.va + n as u64 * QUARTER;
            let quarter = (first, first + (QUARTER - 1));
            let Some(here) = common(quarter, part) else {
                continue;
            };
            if watch.is_kept_by_all(*known) && *known == now {
                continue;
            }
            parts.add(here);
            if here == quarter {
                *known = now;
            }
            if !watch.is_kept_by_all(now) {
                is_open = true;
                let asked = &mut self.asked[n];
                *asked = if *asked == 0 {
                    watch.ask(h, page(h, table, n));
                    AGAIN
                } else {
                    *asked - 1
                };
            }
        }
        is_open
    }
}

/// What is in both.
fn common(one: Part, other: Part) -> Option<Part> {
    let (first, last) = (one.0.max(other.0), one.1.min(other.1));
    (first <= last).then_some((first, last))
}

/// The number of a table's page.
fn page<H: Hardware>(h: &H, table: u64, n: usize) -> usize {
    let at = h.guest_physical(table + n as u64 * (1 << 12));
    h.page(at).unwrap_or(usize::MAX)
}

fn words<H: Hardware>(h: &H, watch: &Watch, table: u64) -> [u64; QUARTERS] {
    core::array::from_fn(|n| watch.state(h, page(h, table, n)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_part_has_all_that_there_is_no_room_for() {
        let mut parts = Parts::NONE;
        for n in 0..10 {
            parts.add((n * 10, n * 10 + 9));
        }
        assert!(parts.iter().eq([(0, 99)]), "side by side they are one");
        for n in 1..=PARTS as u64 + 4 {
            parts.add((n * 1000, n * 1000 + 5));
        }
        assert_eq!(parts.iter().count(), PARTS);
        let last = PARTS as u64 - 1;
        let expected = (last * 1000, (PARTS as u64 + 4) * 1000 + 5);
        assert_eq!(parts.iter().last(), Some(expected));
    }
}
