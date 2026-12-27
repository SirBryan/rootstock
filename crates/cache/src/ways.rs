//! Which ways the conditional branches of a page have taken: of those that stay in a unit by its [stops](crate::stops), and of the rest
//! by its exits: each notes when a vCPU comes to it for the first time, and is linked then.

use alloc::boxed::Box;
use core::ops::Bound;

use unit::Words;
use unit::notes::{Notes, Ways, is_conditional};

use crate::area::Entries;
use crate::links::{displacement_of, word_of};
use crate::placed::Placed;
use crate::stops::Stop;
use crate::x86::INT3;
use crate::{Cache, Inner, Key, level};
use image::Notes as UnitNotes;

/// The next word, and where a branch leads.
const SIDES: [usize; 2] = [ON, JUMPED];
const ON: usize = 0;
const JUMPED: usize = 1;

/// What the units of a page say of the ways on from its conditional branches.
struct Seen {
    /// It is an exit that a vCPU has come to.
    came: [Words; 2],
    /// It is an exit that none has come to.
    unused: [Words; 2],
    /// Some unit doesn't say.
    unknown: [Words; 2],
    /// It stays in the unit, which has a stop where it leads and has run since it got them.
    inside: [Words; 2],
    /// The exits of the unit that is looked at.
    exits: [Words; 2],
    /// Its stops, and those that no vCPU has come to, in any unit.
    stops: Words,
    left: Words,
    /// Those that one has come to.
    passed: Words,
}

/// Where a conditional branch leads if it jumps.
pub(crate) fn target(at: u32, word: u32) -> Option<u32> {
    // TBZ and TBNZ, or the others.
    let bits = if word >> 25 & 0x3f == 0x1b { 14 } else { 19 };
    let distance = (word << (32 - bits - 5)).cast_signed() >> (32 - bits);
    u32::try_from(at.cast_signed() + distance).ok()
}

/// The words that it goes on with, by [`SIDES`].
fn sides_of(at: u32, word: u32) -> [Option<u32>; 2] {
    [Some(at + 1), target(at, word)]
}

impl Seen {
    const NOTHING: Seen = Seen {
        came: [Words::NONE; 2],
        unused: [Words::NONE; 2],
        unknown: [Words::NONE; 2],
        inside: [Words::NONE; 2],
        exits: [Words::NONE; 2],
        stops: Words::NONE,
        left: Words::NONE,
        passed: Words::NONE,
    };

    /// Adds what a unit says. `stops` are its own, each with whether it is there still.
    fn add(
        &mut self,
        words: &[u32],
        notes: &UnitNotes<'_>,
        exits: impl Iterator<Item = Exit>,
        stops: impl Iterator<Item = (u32, bool)>,
    ) {
        self.exits = [Words::NONE; 2];
        self.stops = Words::NONE;
        let mut has_run = false;
        for (host, is_there) in stops {
            has_run |= !is_there;
            if let Some(row) = notes.side.locate(host) {
                self.stops.add(row.word);
                let to = if is_there {
                    &mut self.left
                } else {
                    &mut self.passed
                };
                to.add(row.word);
            }
        }
        let sides = |word: u32| {
            let its = words.get(word as usize).copied();
            let its = its.filter(|&its| is_conditional(its));
            its.map_or([None; 2], |its| sides_of(word, its))
        };
        for Exit { host, to, came } in exits {
            let (Some(row), Ok(to)) = (notes.side.locate(host), u32::try_from(to)) else {
                continue;
            };
            // Of instructions that are one row, the last is the branch.
            let word = row.word + u32::from(row.len) - 1;
            let sides = sides(word);
            for side in SIDES.into_iter().filter(|&side| sides[side] == Some(to)) {
                self.exits[side].add(word);
                let seen = match came {
                    Some(true) => &mut self.came,
                    Some(false) => &mut self.unused,
                    None => &mut self.unknown,
                };
                seen[side].add(word);
            }
        }
        for row in notes.side.rows() {
            let word = row.word + u32::from(row.len) - 1;
            for (side, to) in sides(word).into_iter().enumerate() {
                let Some(to) = to.filter(|_| !self.exits[side].has(word)) else {
                    continue;
                };
                // That a vCPU came to an exit may be longer ago than the stops are there.
                let seen = if has_run && self.stops.has(to) {
                    &mut self.inside
                } else {
                    &mut self.unknown
                };
                seen[side].add(word);
            }
        }
    }

    /// Whether no vCPU has gone on from a word by this way, which leads `to` there.
    fn is_never(&self, word: u32, side: usize, to: u32) -> bool {
        let is_inside = self.inside[side].has(word);
        !self.came[side].has(word)
            && !self.unknown[side].has(word)
            && (is_inside || self.unused[side].has(word))
            && (!is_inside || self.left.has(to) && !self.passed.has(to))
    }

    /// Whether one has.
    fn has_run(&self, word: u32, side: usize, to: u32) -> bool {
        self.came[side].has(word) || self.inside[side].has(word) && self.passed.has(to)
    }

    /// Adds the ways that have run to `to`. Whether one is new.
    fn tell(&self, words: &[u32], to: &mut Notes) -> bool {
        let mut is_new = false;
        let branches = (0u32..)
            .zip(words)
            .filter(|&(_, &word)| is_conditional(word));
        for (n, (at, &word)) in branches.enumerate() {
            let [Some(on), Some(jumped)] = sides_of(at, word) else {
                continue;
            };
            let sides = [(ON, on), (JUMPED, jumped)];
            let never = sides.map(|(side, to)| self.is_never(at, side, to));
            let ran = sides.map(|(side, to)| self.has_run(at, side, to));
            let known = to.ways(n).unwrap_or_default();
            let known = [known.on, known.jumped];
            // Of one that ran alone somebody has to say that the other one didn't.
            let is_told = |side: usize, other: usize| {
                !ran[side] || ran[other] || never[other] || known[side] || known[other]
            };
            if is_told(ON, JUMPED) && is_told(JUMPED, ON) {
                let ways = Ways {
                    on: ran[ON],
                    jumped: ran[JUMPED],
                };
                is_new |= to.went(n, ways);
            }
        }
        is_new
    }
}

/// Where the jump of an exit is in its unit's code, the word it leads to, and whether a vCPU has come to it, if that is known.
#[derive(Clone, Copy)]
struct Exit {
    host: u32,
    to: i32,
    came: Option<bool>,
}

impl Cache {
    /// The next page with units behind this one, in an order of the cache's own: for whoever goes over all of them, a page at a time.
    /// `None`: that was the last.
    #[must_use]
    pub fn next_page(&self, after: Option<&Key>) -> Option<Key> {
        let from = after.map_or(Bound::Unbounded, |&key| Bound::Excluded(key));
        let inner = self.inner.lock();
        let mut behind = inner.pages.range((from, Bound::Unbounded));
        behind.next().map(|(&key, _)| key)
    }

    /// Adds to `to` which ways the conditional branches of a page have taken, as far as its units say. `words` are the page's.
    /// Whether one is new. `breathe` is called every few microseconds, with no lock held.
    pub fn ways(
        &self,
        key: &Key,
        words: &[u32],
        to: &mut Notes,
        breathe: &mut impl FnMut(),
    ) -> bool {
        /// So many units at one hold of the lock.
        const AT_ONCE: usize = 4;
        // Too large for the stack of a monitor.
        let mut seen = Box::new(Seen::NOTHING);
        let slots = self.slots_of(key);
        for slots in slots.chunks(AT_ONCE) {
            breathe();
            let inner = self.inner.lock();
            for &slot in slots {
                inner.see(key, slot, words, &self.codes[level(key.ctx)], &mut seen);
            }
        }
        breathe();
        seen.tell(words, to)
    }
}

impl Inner {
    /// The unit in a slot, if it is of that page and can be found.
    pub(crate) fn found(&self, key: &Key, slot: u32) -> Option<&Placed> {
        let unit = self.placed.get(slot).filter(|unit| unit.key == *key)?;
        self.slots[slot].live.then_some(unit)
    }

    fn see(&self, key: &Key, slot: u32, words: &[u32], code: &Entries, seen: &mut Seen) {
        let Some(unit) = self.found(key, slot) else {
            return;
        };
        let level = level(key.ctx);
        let area = &self.code[level].area;
        let exits = self.own_exits(slot).map(|exit| Exit {
            host: displacement_of(area, exit) - unit.at,
            to: word_of(area, exit),
            came: self.has_come(level, exit),
        });
        let stops = self.stops.of(slot).unwrap_or_default();
        let is_there = |stop: &Stop| (stop.host(), code.byte(unit.at + stop.host()) == INT3);
        seen.add(words, &unit.notes(), exits, stops.iter().map(is_there));
    }
}
