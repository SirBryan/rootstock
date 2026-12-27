//! From which of ARM's tables this vCPU has the global pages of the low half: macOS's libraries, which all programs have.
//!
//! A `TLBI` by address for one ASID takes them from every address space, wherever it touches them. macOS does one over gigabytes
//! at least once for each program that ends, and nothing of the libraries has changed then. To go through all that dozens of
//! spaces have of them, drop it, and fill it again is dear, so a vCPU asks first whether it can matter to the others: **a `TLBI`
//! for one ASID means nothing to other spaces where nobody has written to ARM's tables since all that they have there was read.**
//! What leads to that table may have changed for others too. So each space that has pages of it walks there again, once for each
//! 32 MiB that such `TLBI`s named: the one in use at once, any other before it is used again.
//!
//! 1. For each 32 MiB, what one ARM table of the last level is for, this vCPU knows that table, and for each 4 KiB of it the
//!    [word](super::watch) that says when it was written. Rights that the tables above take away are part of which table it is. The word was read before any global entry that some space has from
//!    there, and is of use only if all vCPUs kept the page then.
//! 2. An entry is read, or read again behind a barrier, after its 32 MiB have come to be known. If they are not, for one of
//!    these reasons, each `TLBI` is for all: a second ARM table is for the same addresses, or a table is not in pages of 16 KiB.
//! 3. A `TLBI` that is for all has the entries go from each space before that is used again. So the words are read anew just before
//!    that is said.
//! 4. macOS writes to some of these tables all the time, mostly to entries that nobody has yet. So this vCPU keeps **each entry that
//!    it has given to some space**, and compares these with ARM's where a word has changed. What is still there is no matter, as an
//!    ARM CPU may walk its tables again right behind the `TLBI`. The others hear of the rest alone. An entry is given only after ARM's
//!    was read again behind a barrier, and one that comes while a space may have another one for the same page counts as changed.
//!
//! This is on the way of each `TLBI`: it reads some words for each 32 MiB of libraries that it touches, and the entries given of each
//! 8 MiB that were written. The entries of 32 MiB take 16 KiB, which stay once there were any: 2.6 MiB for each vCPU with macOS.
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::{ADDRESS, Hardware, PIECE_BITS, PIECES, many, ones, watch::Watch};

/// What one ARM table of the last level is for, in pages of 16 KiB.
pub(super) const LAST_LEVEL: u64 = 1 << PIECE_BITS;

/// So many times 32 MiB with global pages are known, of any place. macOS's libraries have some 160. Beyond that, each `TLBI`
/// that touches a global page is for all.
const PLACES: usize = 512;
/// A table of the last level in pages of 4 KiB, and how much one of these is for.
const QUARTERS: usize = 4;
const QUARTER: u64 = LAST_LEVEL / QUARTERS as u64;
/// What an entry of it is for.
const PAGE_BITS: u32 = 14;
/// The entries of a table of the last level, in lines of the CPU's caches.
const ENTRIES: usize = 2048;
const LINE: usize = 8;
/// Spaces may have different ones.
const DIFFERENT: u64 = !0;
/// What was asked for may have been lost, or given up.
const AGAIN: u8 = 63;
/// A `TLBI` becomes at most so many that are for all.
pub(super) const PARTS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Table {
    /// All that there was from here goes.
    None,
    /// [`LastTable::packed`](crate::walk::LastTable::packed): where it is in ARM's physical memory, and what those above it take away.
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

/// The entries of one table that some space may have. A line that isn't in use holds anything.
#[derive(Clone, Debug)]
struct Given {
    entries: Box<[u64; ENTRIES]>,
    /// The lines in use, a bit each.
    lines: [u64; QUARTERS],
}

impl Given {
    fn add(&mut self, index: usize, entry: u64) {
        let (line, start) = (index / LINE, index / LINE * LINE);
        let (lines, bit) = (&mut self.lines[line / 64], 1 << (line % 64));
        if *lines & bit == 0 {
            *lines |= bit;
            self.entries[start..start + LINE].fill(0);
        }
        let place = &mut self.entries[index];
        *place = if *place == 0 || *place == entry {
            entry
        } else {
            DIFFERENT
        };
    }

    /// Calls `with` for each entry between two of a quarter that is not what `read` says now, and forgets it.
    fn changed(
        &mut self,
        (first, last): (usize, usize),
        read: impl Fn(usize) -> u64,
        mut with: impl FnMut(usize),
    ) {
        let lines = self.lines[first / LINE / 64];
        for line in ones(lines).map(|line| first / LINE / 64 * 64 + line) {
            let all = (line * LINE).max(first)..(line * LINE + LINE).min(last + 1);
            for index in all {
                let entry = self.entries[index];
                if entry != 0 && (entry == DIFFERENT || entry != read(index)) {
                    self.entries[index] = 0;
                    with(index);
                }
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Origins {
    places: Box<[Place; PLACES]>,
    /// For each of the places that there have been. A page is mapped far more often than one of these comes.
    given: Vec<Given>,
    count: usize,
    /// For each place the number of the last `TLBI` for one ASID that was about it while its table was known, and how many there have been. They lie close
    /// together, as all are looked at when a space is used again.
    named: Box<[u64; PLACES]>,
    pub(super) times: u64,
    /// By [`super::pieces`]: one more than the number of the place.
    numbers: Box<[u16; PIECES]>,
    /// Some global page is of no place.
    is_beyond: bool,
    /// Some page of ARM's tables that a `TLBI` was about isn't kept by all.
    pub(super) is_open: bool,
}

/// First and last addresses.
type Part = (u64, u64);

/// Parts of a range. Where there are too many, those that lie nearest to each other are one with what is between them.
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
        if let Some(last) = self.count.checked_sub(1).map(|n| &mut self.parts[n])
            && last.1.wrapping_add(1) == part.0
        {
            last.1 = part.1;
            return;
        }
        if self.count == PARTS {
            // What more is named by having this one and the next as one.
            let more = |n: usize| {
                let (one, next) = (self.parts[n], self.parts[n + 1]);
                (one.0.max(next.0)).saturating_sub(one.1.min(next.1))
            };
            let at = (0..PARTS - 1).min_by_key(|&n| more(n)).unwrap_or(0);
            let next = self.parts[at + 1];
            let one = &mut self.parts[at];
            *one = (one.0.min(next.0), one.1.max(next.1));
            self.parts.copy_within(at + 2.., at + 1);
            self.count -= 1;
        }
        self.parts[self.count] = part;
        self.count += 1;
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
            given: Vec::new(),
            count: 0,
            named: many(0),
            times: 0,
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

    /// A global page at `va` comes into the tables in use, from ARM's table of the last level that [`Table::One`] says, or from anything else.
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
            if self.given.len() == self.count {
                self.given.push(Given {
                    entries: many(0),
                    lines: [0; QUARTERS],
                });
            }
            self.count += 1;
            *number = self.count as u16;
        }
        let at = usize::from(*number) - 1;
        let place = &mut self.places[at];
        if place.va != va {
            self.is_beyond = true;
            return;
        }
        match (place.table, table) {
            (Table::One(known), Some(table)) if known == table => (),
            (Table::None, Some(table)) => {
                place.table = Table::One(table);
                place.words = words(h, watch, table & ADDRESS);
                self.given[at].lines = [0; QUARTERS];
            }
            _ => place.table = Table::Several,
        }
    }

    /// The tables in use have got a page at `va` by the entry at `at` of this `table` of ARM's, and were told so [before](Origins::add).
    pub(super) fn give(&mut self, va: u64, table: u64, (at, entry): (u64, u64)) {
        let number = usize::from(self.numbers[(va / LAST_LEVEL) as usize % PIECES]);
        if let Some(number) = number.checked_sub(1)
            && self.places[number].va == va & !(LAST_LEVEL - 1)
            && self.places[number].table == Table::One(table)
        {
            self.given[number].add((at - (table & ADDRESS)) as usize / 8, entry);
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
        self.times += 1;
        let few = (part.1 / LAST_LEVEL - part.0 / LAST_LEVEL) < self.count as u64;
        if few {
            for number in part.0 / LAST_LEVEL..=part.1 / LAST_LEVEL {
                let at = usize::from(self.numbers[number as usize % PIECES]);
                if let Some(at) = at.checked_sub(1)
                    && self.places[at].va == number * LAST_LEVEL
                {
                    if self.places[at].is_known() {
                        self.named[at] = self.times;
                    }
                    let given = &mut self.given[at];
                    *is_open |= self.places[at].ask(h, watch, part, (given, &mut parts));
                }
            }
        } else {
            let places = self.places[..self.count].iter_mut().zip(&mut self.given);
            for ((place, given), named) in places.zip(self.named.iter_mut()) {
                if common((place.va, place.va + (LAST_LEVEL - 1)), part).is_some() {
                    if place.is_known() {
                        *named = self.times;
                    }
                    *is_open |= place.ask(h, watch, part, (given, &mut parts));
                }
            }
        }
        parts
    }

    /// The 32 MiB that a `TLBI` for one ASID was about since there had been so many, and which table a space that has pages there has
    /// them from. `None`: there are two by now.
    pub(super) fn named(&self, since: u64) -> impl Iterator<Item = (u64, Option<u64>)> {
        let places = self.places[..self.count].iter().zip(self.named.iter());
        let named = places.filter(move |&(_, &named)| named > since);
        named.map(|(place, _)| {
            let table = match place.table {
                Table::One(table) => Some(table),
                Table::None | Table::Several => None,
            };
            (place.va, table)
        })
    }
}

impl Place {
    /// Or a `TLBI` for one ASID is for all here.
    fn is_known(&self) -> bool {
        matches!(self.table, Table::One(_))
    }

    /// Whether some page of its table isn't kept by all.
    fn ask<H: Hardware>(
        &mut self,
        h: &H,
        watch: &Watch,
        part: Part,
        (given, parts): (&mut Given, &mut Parts),
    ) -> bool {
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
        let table = table & ADDRESS;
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
            let index = |va: u64| ((va - self.va) >> PAGE_BITS) as usize;
            let read = |index: usize| h.read(table + index as u64 * 8).unwrap_or(0);
            given.changed((index(here.0), index(here.1)), read, |index| {
                let page = self.va + ((index as u64) << PAGE_BITS);
                parts.add((page, page + ((1 << PAGE_BITS) - 1)));
            });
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
    fn parts_near_each_other_become_one_where_there_is_no_room() {
        let mut parts = Parts::NONE;
        for n in 0..10 {
            parts.add((n * 10, n * 10 + 9));
        }
        assert!(parts.iter().eq([(0, 99)]), "side by side they are one");
        // Two far apart, and between them more than there is room for.
        parts.add((1 << 30, (1 << 30) + 9));
        let near = |n: u64| (1 << 40) + n * 100;
        for n in 0..PARTS as u64 + 4 {
            parts.add((near(n), near(n) + 9));
        }
        parts.add((1 << 45, (1 << 45) + 9));
        assert_eq!(parts.iter().count(), PARTS);
        let has = |va: u64| parts.iter().any(|(first, last)| first <= va && va <= last);
        assert!((0..PARTS as u64 + 4).all(|n| has(near(n)) && has(near(n) + 9)));
        for part in [(0, 99), (1 << 30, (1 << 30) + 9), (1 << 45, (1 << 45) + 9)] {
            assert!(parts.iter().any(|one| one == part), "{part:?}");
        }
        let named: u64 = parts.iter().map(|(first, last)| last - first + 1).sum();
        assert!(named < 5000, "{named}");
    }
}
