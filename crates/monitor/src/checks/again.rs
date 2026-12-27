//! Units that are made a second time, and compared.
//!
//! A new one is, at once: [`Twice`]. One that is there may be of the translation file, where all that one run has made of a page is one
//! unit. Its parts lie one behind the other as they were made, and each ended where one before it began. So each part is
//! made again from the words that the page has now, and [compared](compare). Which units an earlier start knew of, nobody knows
//! any more, nor what it read of memory. Where the instructions lie elsewhere for that, nothing is said; the rest has to be
//! the same to the byte.
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use runtime::{Hints, Host, Peek, Reach, Translate, Undone};
use state::{Cpu, Vcpu};
use unit::{Ctx, Reloc, Row, Unit, Words};

use super::LINES;
use crate::host;
use crate::log::log;

/// What comes of a part that is made again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Came {
    Same,
    /// Its instructions lie elsewhere, or memory has said something else.
    Elsewhere,
    /// It is another one from this byte of the unit on.
    Other(u32),
}

/// Parts begin at multiples of this, with `int3` in between.
const GRAIN: u32 = 64;

/// The parts of a unit, as they were made: the word that each was asked for, and where it begins.
fn parts(all: &Unit) -> Vec<(u32, u32)> {
    let begins = |host: u32| {
        let before = &all.code[..host as usize];
        host == 0 || host.is_multiple_of(GRAIN) && before.ends_with(&[0xcc; 2])
    };
    let entries = all.entries.iter().filter(|entry| begins(entry.host));
    let mut parts: Vec<_> = entries.map(|entry| (entry.word, entry.host)).collect();
    parts.sort_unstable_by_key(|&(_, host)| host);
    parts
}

/// Makes the parts of a unit again. `known` are the words of its page that somebody has asked for, `tagged` those that have met tags.
pub(crate) fn make(
    all: &Unit,
    (words, ctx): (&[u32], Ctx),
    (known, tagged): (&Words, &[u16]),
    peek: &mut dyn Peek,
) -> Vec<Came> {
    let parts = parts(all);
    let mut before = Words::NONE;
    let made = parts.iter().map(|&(word, host)| {
        // Those of a page without units before, and of one with some.
        let mut others = known.clone();
        for &(later, _) in parts.iter().filter(|part| part.1 >= host) {
            others.0[later as usize / 64] &= !(1 << (later % 64));
        }
        let tries = [
            (before.clone(), tagged),
            (others.clone(), tagged),
            (before.clone(), &[]),
            (others, &[]),
        ];
        before.add(word);
        let mut came = Came::Elsewhere;
        for (ends, tagged) in tries {
            let hints = Hints {
                tagged,
                ends: &ends,
                ways: None,
            };
            let mut notes = Notes {
                peek: &mut *peek,
                all: Vec::new(),
            };
            let mut part = Unit::default();
            host::translator().translate(words, word, ctx, &hints, &mut notes, &mut part);
            match compare(&part, all, host) {
                Came::Same => return Came::Same,
                Came::Other(at) if notes.all.is_empty() => came = Came::Other(at),
                Came::Other(_) | Came::Elsewhere => {}
            }
        }
        came
    });
    made.collect()
}

/// Whether a unit is the part of another that begins at `base`.
fn compare(part: &Unit, all: &Unit, base: u32) -> Came {
    let first = all.side.partition_point(|row| row.host < base);
    let rows = &all.side[first..];
    let map = |unit: &Unit, row: &Row| row.map.index().and_then(|at| unit.maps.get(at)).cloned();
    let is_there = |(its, row): (&Row, &Row)| {
        let as_its = Row {
            host: its.host + base,
            map: row.map,
            ..*its
        };
        as_its == *row && map(part, its) == map(all, row)
    };
    let end = base + part.code.len() as u32;
    let is_all = rows.len() >= part.side.len() && part.side.iter().zip(rows).all(is_there);
    let is_end = rows.get(part.side.len()).is_none_or(|row| row.host >= end);
    if !is_all || !is_end || end as usize > all.code.len() {
        return Came::Elsewhere;
    }

    let mut code = part.code.clone();
    for exit in &part.exits {
        // A branch to another part goes straight there.
        let its = all.exits.iter().find(|its| its.host == base + exit.host);
        let to = match its {
            Some(its) if its.target == exit.target => continue,
            Some(_) => None,
            None => {
                let mut entries = all.entries.iter();
                entries.find(|entry| i64::from(entry.word) * 4 == exit.target)
            }
        };
        let Some(to) = to else {
            return Came::Other(base + exit.host);
        };
        let distance = to.host.wrapping_sub(base + exit.host + 5);
        code[exit.host as usize + 1..][..4].copy_from_slice(&distance.to_le_bytes());
    }
    let there = &all.code[base as usize..end as usize];
    if let Some(at) = code.iter().zip(there).position(|(its, there)| its != there) {
        return Came::Other(base + at as u32);
    }
    let is_there = |reloc: &Reloc| all.relocs.contains(&moved(*reloc, base));
    let missing = part.relocs.iter().find(|&reloc| !is_there(reloc));
    missing.map_or(Came::Same, |_| Came::Other(base))
}

fn moved(reloc: Reloc, by: u32) -> Reloc {
    match reloc {
        Reloc::GuestPc { at, add } => Reloc::GuestPc { at: at + by, add },
        Reloc::Stub { at, id } => Reloc::Stub { at: at + by, id },
        Reloc::Known { at, id } => Reloc::Known { at: at + by, id },
        Reloc::Site { at } => Reloc::Site { at: at + by },
    }
}

/// A translator whose units are made twice, and compared.
pub(crate) struct Twice<'a, T>(pub(crate) &'a mut T);

/// What a translator has read of memory.
enum Peeked {
    Bytes(i64, bool, Vec<u8>),
    Pointer(i64, Option<i64>),
}

/// Writes down what memory answers.
struct Notes<'a> {
    peek: &'a mut dyn Peek,
    all: Vec<Peeked>,
}

impl Peek for Notes<'_> {
    fn read(&mut self, at: i64, to: &mut [u8]) -> bool {
        let read = self.peek.read(at, to);
        self.all.push(Peeked::Bytes(at, read, to.to_vec()));
        read
    }

    fn pointer(&mut self, at: i64) -> Option<i64> {
        let pointer = self.peek.pointer(at);
        self.all.push(Peeked::Pointer(at, pointer));
        pointer
    }
}

/// Answers the same again.
struct Again(alloc::vec::IntoIter<Peeked>);

impl Peek for Again {
    fn read(&mut self, at: i64, to: &mut [u8]) -> bool {
        match self.0.next() {
            Some(Peeked::Bytes(its, read, bytes)) if its == at && bytes.len() == to.len() => {
                to.copy_from_slice(&bytes);
                read
            }
            _ => false,
        }
    }

    fn pointer(&mut self, at: i64) -> Option<i64> {
        match self.0.next() {
            Some(Peeked::Pointer(its, pointer)) if its == at => pointer,
            _ => None,
        }
    }
}

/// Units that came out otherwise the second time.
static OTHERWISE: AtomicU64 = AtomicU64::new(0);

impl<T: Translate> Translate for Twice<'_, T> {
    fn translate(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        hints: &Hints<'_>,
        peek: &mut dyn Peek,
        out: &mut Unit,
    ) -> bool {
        let mut notes = Notes {
            peek,
            all: Vec::new(),
        };
        if !self.0.translate(words, entry, ctx, hints, &mut notes, out) {
            return false;
        }
        let mut again = Again(notes.all.into_iter());
        let mut unit = Unit::default();
        host::translator().translate(words, entry, ctx, hints, &mut again, &mut unit);
        if unit != *out && OTHERWISE.fetch_add(1, Ordering::Relaxed) < LINES {
            let at = out.code.iter().zip(&unit.code).position(|(a, b)| a != b);
            log!(
                "checks: WRONG: the unit of word {entry} for {ctx:x?} is another the second time, from byte {at:?} on"
            );
        }
        true
    }

    fn goes_on(&self, word: u32, ctx: Ctx) -> bool {
        self.0.goes_on(word, ctx)
    }

    fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32) {
        self.0.operate(number, cpu, word);
    }

    fn access(
        &mut self,
        number: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), Undone> {
        self.0.access(number, vcpu, word, host)
    }

    fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
        self.0.reach(vcpu, word)
    }
}
