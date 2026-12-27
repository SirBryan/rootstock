//! Units as the cache keeps them and as the translation file has them: one run of bytes each.
//!
//! | Part | Contents |
//! |---|---|
//! | Length | of all that follows, 4 bytes |
//! | Notes | their length and then what is kept beside the code: [`Notes`] |
//! | Entries | a word and where its code is |
//! | Ways out | where the branch is in the code, with the top bit for [`Exit::in_rax`], and the ARM word it goes to, counted from the page's first |
//! | Relocations | the places that depend on where the code lies, or on its page's address |
//! | Words | those it was made from, unless they are left out: the digest in the notes does as well to compare |
//! | Code | the rest |
//!
//! So a unit of the file gets into the cache by copying its code and its notes, and by one pass over the ways out and
//! the relocations. Nothing in it depends on a space or on where the page is. What one run made of a page is one unit in
//! the file, with all the entries, and with branches between them that go straight there.
//!
//! Numbers are little-endian, and lists have their length in front.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use unit::{CALL, EntryPoint, Exit, JCC, JMP, Malformed, Reloc, Row, Stub, Unit};

use crate::maps::Maps;
use crate::reader::{Reader, Short, list, number, pair};
use crate::side::Side;
use crate::source::Source;
use crate::{PAGE, maps, side, source};

/// A unit as bytes, checked. Copies share them, and so do the units of one record of the file.
#[derive(Clone, Debug)]
pub struct Image {
    bytes: Arc<Vec<u8>>,
    at: u32,
}

/// The parts of an [`Image`].
#[derive(Clone, Copy)]
pub(crate) struct View<'a> {
    pub(crate) notes: &'a [u8],
    entries: &'a [[u8; 8]],
    exits: &'a [[u8; 8]],
    relocs: &'a [[u8; 13]],
    words: &'a [[u8; 4]],
    pub(crate) code: &'a [u8],
}

/// A branch of a unit to a word of its page, or of another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Way {
    /// The last byte of its opcode. The displacement is behind it.
    pub(crate) host: u32,
    /// Counted from the page's first word.
    pub(crate) word: i32,
    /// [`Exit::in_rax`].
    pub(crate) in_rax: bool,
}

impl Image {
    /// Packs a unit. `words` are its page's, and stay with it.
    ///
    /// # Errors
    ///
    /// The unit is none that can be placed.
    pub fn new(unit: &Unit, words: &[u32]) -> Result<Image, Malformed> {
        let mut bytes = Vec::new();
        write(&mut bytes, unit, words, true)?;
        // What it had to spare would stay.
        bytes.shrink_to_fit();
        Ok(Image {
            bytes: Arc::new(bytes),
            at: 0,
        })
    }

    /// The units of a record. It ends at what is none, and one that can't be placed is left out.
    pub(crate) fn all_of(record: &Arc<Vec<u8>>) -> impl Iterator<Item = Image> {
        let mut rest = Reader(record);
        core::iter::from_fn(move || {
            let at = u32::try_from(record.len() - rest.0.len()).ok()?;
            let len = rest.u32().ok()? as usize;
            let view = View::read(rest.bytes(len).ok()?).ok()?;
            Some(view.check().is_ok().then(|| Image {
                bytes: record.clone(),
                at,
            }))
        })
        .flatten()
    }

    pub(crate) fn view(&self) -> View<'_> {
        let mut read = Reader(&self.bytes[self.at as usize..]);
        let view = read
            .u32()
            .and_then(|len| read.bytes(len as usize))
            .and_then(View::read);
        match view {
            Ok(view) => view,
            Err(Short) => unreachable!("a unit that was checked can't be read"),
        }
    }

    /// Where the code of a word begins, if the unit can be entered there.
    #[must_use]
    pub fn entry(&self, word: u32) -> Option<u32> {
        let entries = self.view().entries;
        let at = entries.binary_search_by_key(&word, |entry| number(entry, 0));
        at.ok().map(|at| number(&entries[at], 4))
    }

    /// The words that it can be entered at.
    pub fn entries(&self) -> impl Iterator<Item = u32> {
        self.view().entries().map(|entry| entry.word)
    }

    /// Whether `words`, a page's, are at their places what it was made from.
    #[must_use]
    pub fn is_of(&self, words: &[u32]) -> bool {
        self.view().notes().source.is_of(words)
    }

    /// The unit again.
    #[must_use]
    pub fn unit(&self) -> Unit {
        unpack(&self.view())
    }

    /// Whether it was made from this word of its page, among others.
    pub(crate) fn uses(&self, word: u32) -> bool {
        self.view().notes().source.uses(word)
    }

    /// Whether it is this very one.
    pub(crate) fn is(&self, other: &Image) -> bool {
        self.at == other.at && Arc::ptr_eq(&self.bytes, &other.bytes)
    }

    /// All that it shares with others.
    pub(crate) fn record(&self) -> &Arc<Vec<u8>> {
        &self.bytes
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        let bytes = &self.bytes[self.at as usize..];
        &bytes[..4 + number(bytes, 0) as usize]
    }
}

/// Adds a unit to `bytes`, with its words if `kept`.
pub(crate) fn write(
    bytes: &mut Vec<u8>,
    unit: &Unit,
    words: &[u32],
    kept: bool,
) -> Result<(), Malformed> {
    unit.check()?;
    let most = words.len().min(PAGE as usize / 4);
    let ends = |range: &Range<u32>| range.end as usize <= most;
    if !unit.used.iter().all(ends) {
        return Err(Malformed::Used);
    }
    let exits = unit.exits.iter().map(|exit| {
        let word = (exit.target % 4 == 0).then_some(exit.target / 4);
        let word = word.and_then(|word| i32::try_from(word).ok());
        Ok(way(exit, word.ok_or(Malformed::Exits)?))
    });
    let exits = exits.collect::<Result<Vec<_>, _>>()?;

    bytes.reserve(unit.code.len() + 4 * unit.side.len() + 16 * unit.relocs.len() + 256);
    let start = bytes.len();
    bytes.extend([0; 8]);
    source::pack(bytes, unit, words);
    side::pack(bytes, &unit.side);
    maps::pack(bytes, &unit.maps);
    let pcs = unit.relocs.iter().filter_map(|reloc| match reloc {
        Reloc::GuestPc { at, .. } => Some(at.to_le_bytes()),
        _ => None,
    });
    let pcs: Vec<_> = pcs.collect();
    list(bytes, pcs.into_iter());
    fill(bytes, start + 4);

    list(
        bytes,
        unit.entries
            .iter()
            .map(|entry| pair(entry.word, entry.host)),
    );
    list(bytes, exits.into_iter());
    list(bytes, unit.relocs.iter().map(|&reloc| reloc_code(reloc)));
    let used = unit.used.iter().filter(|_| kept);
    let used: Vec<_> = used
        .flat_map(|range| &words[range.start as usize..range.end as usize])
        .map(|word| word.to_le_bytes())
        .collect();
    list(bytes, used.into_iter());
    bytes.extend(&unit.code);
    fill(bytes, start);
    debug_assert!(
        is_exact(unit, words, &bytes[start + 4..]),
        "a unit's bytes say something else"
    );
    Ok(())
}

/// Writes at `at` how many bytes there are behind these 4.
fn fill(bytes: &mut [u8], at: usize) {
    let len = (bytes.len() - at - 4) as u32;
    bytes[at..at + 4].copy_from_slice(&len.to_le_bytes());
}

/// In the place of a way out: the unit has its address in `rax`. No code is so long that it needs the bit.
const IN_RAX: u32 = 1 << 31;

fn way(exit: &Exit, word: i32) -> [u8; 8] {
    let in_rax = if exit.in_rax { IN_RAX } else { 0 };
    pair(exit.host | in_rax, word.cast_unsigned())
}

fn way_of(bytes: [u8; 8]) -> Way {
    Way {
        host: number(&bytes, 0) & !IN_RAX,
        word: number(&bytes, 4).cast_signed(),
        in_rax: number(&bytes, 0) & IN_RAX != 0,
    }
}

impl<'a> View<'a> {
    fn read(bytes: &'a [u8]) -> Result<View<'a>, Short> {
        let mut read = Reader(bytes);
        let len = read.u32()? as usize;
        Ok(View {
            notes: read.bytes(len)?,
            entries: read.list()?,
            exits: read.list()?,
            relocs: read.list()?,
            words: read.list()?,
            code: read.0,
        })
    }

    /// Checks all that placing the unit relies on. Its rows are read only where a vCPU leaves it, each within the bytes.
    fn check(&self) -> Result<(), Malformed> {
        let len = u32::try_from(self.code.len()).unwrap_or(u32::MAX);
        if len == 0 || len > i32::MAX as u32 {
            return Err(Malformed::Code);
        }
        let inside = |at: u32, size: u32| at.checked_add(size).is_some_and(|end| end <= len);
        let notes = Notes::read(self.notes).map_err(|Short| Malformed::Side)?;
        let need = |holds: bool, or: Malformed| if holds { Ok(()) } else { Err(or) };
        need(notes.source.is_sound(PAGE as u32 / 4), Malformed::Used)?;
        need(notes.side.is_sound(notes.maps.count()), Malformed::Side)?;
        let pcs = notes.pcs.iter().map(|at| number(at, 0));
        let mut relocs = self.relocs();
        let own = relocs.clone().flatten().filter_map(|reloc| match reloc {
            Reloc::GuestPc { at, .. } => Some(at),
            _ => None,
        });
        need(pcs.eq(own), Malformed::Relocs)?;
        let sized = |reloc: Option<Reloc>| match reloc {
            Some(Reloc::GuestPc { at, .. }) => inside(at, 8),
            Some(Reloc::Stub { at, .. } | Reloc::Known { at, .. } | Reloc::Region { at, .. }) => {
                inside(at, 4)
            }
            None => false,
        };
        need(relocs.all(sized), Malformed::Relocs)?;

        let entries = self.entries();
        let good = |entry: EntryPoint| inside(entry.host, 1) && notes.source.uses(entry.word);
        let sorted = self.entries.is_sorted_by_key(|entry| number(entry, 0));
        let twice = |two: &[[u8; 8]; 2]| number(&two[0], 0) == number(&two[1], 0);
        let sorted = sorted && !self.entries.array_windows().any(twice);
        need(
            sorted && !self.entries.is_empty() && entries.clone().all(good),
            Malformed::Entries,
        )?;

        let is_branch = |at: u32| match self.code[at as usize] {
            JMP | CALL => true,
            0x80..=0x8f => at > 0 && self.code[at as usize - 1] == JCC,
            _ => false,
        };
        let good = |way: Way| inside(way.host, 5) && way.host % 4 == 3 && is_branch(way.host);
        need(self.exits().all(good), Malformed::Exits)?;
        let count = notes.source.ranges().map(|(start, end)| end - start);
        need(
            self.words.is_empty() || self.words.len() == count.sum::<u32>() as usize,
            Malformed::Used,
        )
    }

    pub(crate) fn entries(&self) -> impl ExactSizeIterator<Item = EntryPoint> + Clone + use<'a> {
        self.entries.iter().map(|entry| EntryPoint {
            word: number(entry, 0),
            host: number(entry, 4),
        })
    }

    pub(crate) fn exits(&self) -> impl ExactSizeIterator<Item = Way> + Clone + use<'a> {
        self.exits.iter().map(|&way| way_of(way))
    }

    /// `None` for one that means nothing.
    pub(crate) fn relocs(&self) -> impl Iterator<Item = Option<Reloc>> + Clone + use<'a> {
        self.relocs.iter().map(|&reloc| reloc_of(reloc))
    }

    pub(crate) fn notes(&self) -> Notes<'a> {
        Notes::of(self.notes)
    }

    /// The words it was made from and their places in the page, if it has them.
    pub(crate) fn words(&self) -> impl Iterator<Item = (u32, u32)> + use<'a> {
        let ranges = self.notes().source.ranges();
        let places = ranges.flat_map(|(start, end)| start..end);
        places.zip(self.words.iter().map(|word| u32::from_le_bytes(*word)))
    }

    /// Whether it has its words.
    pub(crate) fn has_words(&self) -> bool {
        !self.words.is_empty()
    }
}

/// What is kept about a unit beside its code: the words it was made from, its rows, their register maps, and where the
/// code has an ARM address, in 8 bytes that go with its page's.
#[derive(Clone, Copy)]
pub(crate) struct Notes<'a> {
    pub(crate) source: Source<'a>,
    pub(crate) side: Side<'a>,
    pub(crate) maps: Maps<'a>,
    pub(crate) pcs: &'a [[u8; 4]],
}

impl<'a> Notes<'a> {
    fn read(bytes: &'a [u8]) -> Result<Notes<'a>, Short> {
        let mut read = Reader(bytes);
        Ok(Notes {
            source: Source::read(&mut read)?,
            side: Side::read(&mut read)?,
            maps: Maps::read(&mut read)?,
            pcs: read.list()?,
        })
    }

    /// The notes of a unit that was checked.
    pub(crate) fn of(bytes: &'a [u8]) -> Notes<'a> {
        match Notes::read(bytes) {
            Ok(notes) => notes,
            Err(Short) => unreachable!("a unit that was checked has no notes"),
        }
    }
}

/// What an allocation takes by the monitor's allocator: up to 8192 bytes it has eight sizes between one power of two and the
/// next, and above that powers of two.
pub(crate) fn block<T: ?Sized>(of: &T) -> usize {
    match size_of_val(of) {
        0 => 0,
        bytes @ 1..=128 => bytes.next_multiple_of(16),
        bytes @ ..=8192 => bytes.next_multiple_of(1 << ((bytes - 1).ilog2() - 3)),
        bytes => bytes.next_power_of_two(),
    }
}

/// Whether what is kept about a unit's rows says what the translator did: a wrong answer would only show as
/// wrong registers after a rare fault.
fn is_exact(unit: &Unit, words: &[u32], bytes: &[u8]) -> bool {
    let Ok(view) = View::read(bytes) else {
        return false;
    };
    let Notes {
        source, side, maps, ..
    } = view.notes();
    let rows = &unit.side;
    let word = |row: &Row| {
        let kept = source.word(row.word);
        kept.is_none_or(|kept| words.get(row.word as usize) == Some(&kept))
    };
    let ends = rows.iter().skip(1).map(|row| row.host - 1);
    view.check().is_ok()
        && side.rows().eq(rows.iter().copied())
        && rows.iter().zip(rows.iter().skip(1)).all(|(row, next)| {
            side.behind(row.host) == Some(*next) && side.locate(row.host) == Some(*row)
        })
        && ends
            .zip(rows)
            .all(|(end, row)| side.locate(end) == Some(*row))
        && maps.all().eq(unit.maps.iter().cloned())
        && rows.iter().all(word)
}

/// The unit again.
pub(crate) fn unpack(view: &View<'_>) -> Unit {
    let notes = view.notes();
    Unit {
        code: view.code.into(),
        used: notes
            .source
            .ranges()
            .map(|(start, end)| start..end)
            .collect(),
        entries: view.entries().collect(),
        side: notes.side.rows().collect(),
        maps: notes.maps.all().collect(),
        exits: view
            .exits()
            .map(|way| Exit {
                host: way.host,
                target: i64::from(way.word) * 4,
                in_rax: way.in_rax,
            })
            .collect(),
        relocs: view.relocs().flatten().collect(),
    }
}

fn reloc_code(reloc: Reloc) -> [u8; 13] {
    let (tag, at, value): (u8, u32, i64) = match reloc {
        Reloc::GuestPc { at, add } => (0, at, add),
        Reloc::Known { at, id } => (1, at, id.into()),
        Reloc::Stub { at, id } => (2, at, stub_code(id).into()),
        Reloc::Region { at, add } => (3, at, add.into()),
    };
    let mut bytes = [tag; 13];
    bytes[1..5].copy_from_slice(&at.to_le_bytes());
    bytes[5..].copy_from_slice(&value.to_le_bytes());
    bytes
}

fn reloc_of(bytes: [u8; 13]) -> Option<Reloc> {
    let at = number(&bytes, 1);
    let value = i64::from(number(&bytes, 9).cast_signed()) << 32 | i64::from(number(&bytes, 5));
    Some(match bytes[0] {
        0 => Reloc::GuestPc { at, add: value },
        1 => Reloc::Known {
            at,
            id: value.try_into().ok()?,
        },
        2 => Reloc::Stub {
            at,
            id: stub_of(value.try_into().ok()?)?,
        },
        3 => Reloc::Region {
            at,
            add: value.try_into().ok()?,
        },
        _ => return None,
    })
}

/// The stubs without a number, by their code. A new one goes to the end.
pub(crate) const STUBS: [Stub; 21] = [
    Stub::Lookup,
    Stub::Link,
    Stub::Svc,
    Stub::Hvc,
    Stub::Brk,
    Stub::Undefined,
    Stub::Eret,
    Stub::SysRead,
    Stub::SysWrite,
    Stub::Tlbi,
    Stub::Ic,
    Stub::Dc,
    Stub::At,
    Stub::DsbIsh,
    Stub::Wfi,
    Stub::Wfe,
    Stub::Sev,
    Stub::Yield,
    Stub::FloatTrapped,
    Stub::Walk,
    Stub::Moved,
];
const OP: u32 = 1 << 16;
const MEM: u32 = 2 << 16;

fn stub_code(stub: Stub) -> u32 {
    match stub {
        Stub::Lookup => 0,
        Stub::Link => 1,
        Stub::Svc => 2,
        Stub::Hvc => 3,
        Stub::Brk => 4,
        Stub::Undefined => 5,
        Stub::Eret => 6,
        Stub::SysRead => 7,
        Stub::SysWrite => 8,
        Stub::Tlbi => 9,
        Stub::Ic => 10,
        Stub::Dc => 11,
        Stub::At => 12,
        Stub::DsbIsh => 13,
        Stub::Wfi => 14,
        Stub::Wfe => 15,
        Stub::Sev => 16,
        Stub::Yield => 17,
        Stub::FloatTrapped => 18,
        Stub::Walk => 19,
        Stub::Moved => 20,
        Stub::Op(number) => OP | u32::from(number),
        Stub::Mem(number) => MEM | u32::from(number),
    }
}

fn stub_of(code: u32) -> Option<Stub> {
    let number = code as u16;
    match code & !0xffff {
        0 => STUBS.get(code as usize).copied(),
        OP => Some(Stub::Op(number)),
        MEM => Some(Stub::Mem(number)),
        _ => None,
    }
}
