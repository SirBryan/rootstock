//! Units that are made a second time, and compared.
//!
//! A new one is, at once: [`Twice`]. One that is there may be of the translation file, where all that one run has made of a page is one
//! unit. Its parts lie one behind the other as they were made, and each ended where one before it began. So each part is
//! made again from the words that the page has now, and [compared](compare). What was known of the page as this start made one is
//! [written down](MADE), and with the same hints it has to be the same to the byte. The page may have had other words elsewhere then, and it
//! may be known as another page. What an earlier start knew, nobody knows any more, nor
//! what it read of memory: such a part is made with what it may have known. If it is another one then, that is no fault yet, but such parts are
//! counted and told of, as nobody has looked at them: [`Came::Unknown`].
//!
//! Where the heap has little left nothing is made a second time, and the list goes. From then on nobody knows of all units what they were made
//! with, and one that comes out as another is counted among those too.
//!
//! Of a unit whose parts all came the same, the words it was made from and its entries have to be those of its parts, or more.
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Bound::{Excluded, Unbounded};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use cache::store::PageDigest;
use runtime::{Hints, Host, Peek, Reach, Translate, Undone};
use state::{Cpu, Vcpu};
use unit::{Ctx, Reloc, Row, Unit, Words};

use super::LINES;
use crate::host;
use crate::lock::Lock;
use crate::log::log;
use crate::store;

/// What comes of a part that is made again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Came {
    Same,
    /// Its instructions lie elsewhere.
    Elsewhere,
    /// They are the same, but not the code, from this byte of the unit on. It may be right: it was made by a table or a pointer that may
    /// say something else now, if that is true, or by an earlier start.
    Unknown(u32, bool),
    /// It is another one from this byte of the unit on.
    Other(u32),
    /// All parts are the same, but one of them is made from this word, and the unit doesn't say so.
    Word(u32),
    /// The same, but the unit isn't entered at this word, or at an older part.
    Entry(u32),
}

/// What was known of a page as a unit of it was made: [`Hints`], as lists.
#[derive(Clone, PartialEq, Eq)]
struct Known {
    tagged: Vec<u16>,
    ends: Vec<u16>,
    splits: Vec<u16>,
    ways: Option<[Vec<u16>; 2]>,
}

impl Known {
    fn of(hints: &Hints<'_>) -> Known {
        let list = |words: &Words| {
            let all = (0..Words::MOST as u32).filter(|&word| words.has(word));
            all.map(|word| word as u16).collect::<Vec<_>>()
        };
        Known {
            tagged: hints.tagged.to_vec(),
            ends: list(hints.ends),
            splits: list(hints.splits),
            ways: hints.ways.map(|ways| ways.map(list)),
        }
    }
}

fn words(list: &[u16]) -> Words {
    let mut words = Words::NONE;
    list.iter().for_each(|&word| words.add(word.into()));
    words
}

/// By the page's words, the context and the word that a unit was asked for: each way that it was made.
type Made = BTreeMap<(PageDigest, Ctx, u32), Vec<Known>>;

/// The units that this start has made. When there are [`MOST`], or the heap has little left, all go.
static MADE: Lock<Made> = Lock::new(BTreeMap::new());
const MOST: usize = 1 << 14;

/// Whether nothing has gone from there yet.
static ARE_ALL: AtomicBool = AtomicBool::new(true);

fn forget(made: &mut Made) {
    made.clear();
    ARE_ALL.store(false, Ordering::Relaxed);
}

/// The next page behind `last`, of whatever words, for which a unit was made that was asked for at this word.
fn next(last: Option<PageDigest>, ctx: Ctx, word: u32) -> Option<(PageDigest, Vec<Known>)> {
    let made = MADE.lock();
    let from = last.map_or(Unbounded, |last| Excluded((last, ctx, word)));
    let mut others = made.range((from, Unbounded));
    let (key, known) = others.find(|(key, _)| (key.1, key.2) == (ctx, word))?;
    Some((key.0, known.clone()))
}

/// Parts begin at multiples of this, with `int3` in between.
const GRAIN: u32 = 64;

/// How often a unit was not made again as there was no memory for it, on all vCPUs.
static WITHOUT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn went_without() {
    WITHOUT.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn without() -> u64 {
    WITHOUT.load(Ordering::Relaxed)
}

/// The parts of a unit, as they were made: the word that each was asked for, and where it begins. `None`: there is no memory for them.
fn parts(all: &Unit) -> Option<Vec<(u32, u32)>> {
    let begins = |host: u32| {
        let before = &all.code[..host as usize];
        host == 0 || host.is_multiple_of(GRAIN) && before.ends_with(&[0xcc; 2])
    };
    let entries = all.entries.iter().filter(|entry| begins(entry.host));
    let mut parts = Vec::new();
    parts.try_reserve_exact(entries.clone().count()).ok()?;
    parts.extend(entries.map(|entry| (entry.word, entry.host)));
    parts.sort_unstable_by_key(|&(_, host)| host);
    Some(parts)
}

/// Makes the parts of a unit again. `now` are the words of its page that somebody has asked for, `tagged` those that have met tags.
/// `None`: there is no memory for as many.
pub(crate) fn make(
    all: &Unit,
    (page, ctx): (&[u32], Ctx),
    (now, tagged): (&Words, &[u16]),
    peek: &mut dyn Peek,
) -> Option<Vec<Came>> {
    let parts = parts(all)?;
    let mut came = Vec::new();
    // And what may be wrong with the whole.
    came.try_reserve_exact(parts.len() + 2).ok()?;
    let digest = PageDigest::of(page);
    let mut before = Words::NONE;
    let (mut used, mut entries) = (Words::NONE, BTreeMap::new());
    came.extend(parts.iter().map(|&(word, host)| {
        let mut again = |hints: &Hints<'_>| {
            let mut notes = Notes {
                peek: &mut *peek,
                all: Vec::new(),
            };
            let mut part = Unit::default();
            host::translator().translate(page, word, ctx, hints, &mut notes, &mut part);
            match compare(&part, all, host) {
                Came::Other(at) if !notes.all.is_empty() => Came::Unknown(at, true),
                Came::Same => {
                    part.used
                        .iter()
                        .cloned()
                        .flatten()
                        .for_each(|word| used.add(word));
                    entries.extend(part.entries.iter().map(|its| (its.word, host + its.host)));
                    Came::Same
                }
                came => came,
            }
        };
        let mut again_as = |known: &Known| {
            let (ends, splits) = (words(&known.ends), words(&known.splits));
            let ways = known.ways.as_ref();
            let ways = ways.map(|ways| [words(&ways[0]), words(&ways[1])]);
            again(&Hints {
                tagged: &known.tagged,
                ends: &ends,
                splits: &splits,
                ways: ways.as_ref().map(|[on, to]| [on, to]),
            })
        };
        let known = MADE.lock().get(&(digest, ctx, word)).cloned();
        let mut came = Came::Elsewhere;
        for known in known.iter().flatten() {
            match again_as(known) {
                Came::Same => return Came::Same,
                other if came == Came::Elsewhere => came = other,
                _ => {}
            }
        }
        if let Came::Other(at) = came {
            // The page may have had other words where this unit has none, when it was made.
            let mut last = None;
            while let Some((page, known)) = next(last, ctx, word) {
                if known.iter().any(|known| again_as(known) == Came::Same) {
                    return Came::Same;
                }
                last = Some(page);
            }
            if !ARE_ALL.load(Ordering::Relaxed) {
                came = Came::Unknown(at, false);
            }
        }
        // It may be an earlier start's: those of a page without units before, and of one with some.
        let mut others = now.clone();
        for &(later, _) in parts.iter().filter(|part| part.1 >= host) {
            others.0[later as usize / 64] &= !(1 << (later % 64));
        }
        let tries = [
            (&before, tagged),
            (&others, tagged),
            (&before, &[]),
            (&others, &[]),
        ];
        let mut is_same = false;
        for (ends, tagged) in tries {
            let hints = Hints {
                tagged,
                ends,
                splits: &Words::NONE,
                ways: None,
            };
            match again(&hints) {
                Came::Same => {
                    is_same = true;
                    break;
                }
                Came::Other(at) if came == Came::Elsewhere => came = Came::Unknown(at, false),
                other @ Came::Unknown(..) if came == Came::Elsewhere => came = other,
                _ => {}
            }
        }
        before.add(word);
        if is_same { Came::Same } else { came }
    }));
    if came.iter().all(|came| *came == Came::Same) {
        // Of a part that isn't entered where it begins any more, nobody knows, so the unit may have more words, and entries further behind.
        let word = (0..page.len() as u32).find(|&word| used.has(word) && !all.uses(word));
        let is_there = |(&word, &host): (&u32, &u32)| {
            let mut its = all.entries.iter();
            its.any(|entry| entry.word == word && entry.host >= host)
        };
        let entry = entries.iter().find(|&(word, host)| !is_there((word, host)));
        came.extend(word.map(Came::Word));
        came.extend(entry.map(|(&word, _)| Came::Entry(word)));
    }
    Some(came)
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
        // A page with a unit at each word has long lists.
        if !store::has_room_to_spare() {
            forget(&mut MADE.lock());
            went_without();
            return self.0.translate(words, entry, ctx, hints, peek, out);
        }
        let mut notes = Notes {
            peek,
            all: Vec::new(),
        };
        if !self.0.translate(words, entry, ctx, hints, &mut notes, out) {
            return false;
        }
        let mut made = MADE.lock();
        if made.len() == MOST {
            forget(&mut made);
        }
        let ways = made.entry((PageDigest::of(words), ctx, entry)).or_default();
        let known = Known::of(hints);
        if !ways.contains(&known) {
            ways.push(known);
        }
        drop(made);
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
