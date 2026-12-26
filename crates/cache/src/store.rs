//! Units kept across starts (docs/interfaces.md, section 7), in a file beside the virtual machine's
//! disk that only the monitor reads and only ever grows.
//!
//! It is a row of batches, each written whole, at a multiple of [`ALIGN`]:
//!
//! | Part | Contents |
//! |---|---|
//! | Header | [`MAGIC`], the [`Identity`], the batch's length and number of records, a sum of these and the index |
//! | Index | For each record: the [`PageDigest`] of its ARM page, its context, its length, a sum of itself |
//! | Records | One after the other: the units made from a page in a context, each with its length and its words |
//!
//! So a start reads the indexes alone, and a record is read and checked when its page first runs. A unit
//! of it is unpacked when it is asked for.
//! A batch of another identity, one that is torn or damaged, and a damaged record are passed over:
//! their pages are translated again. An empty file is a store with nothing in it.
//!
//! The sums are to notice what disks and machines that stop do: zeros, an end that is missing, bytes of an
//! earlier file or of another record. So a record's place in its batch and the identity count in its sum. They
//! are no help against somebody who writes to the file on purpose, who could write a right SHA-256 as well.
//!
//! The digest of a page only says where to look. A unit is good for the words it was made from, and
//! those are compared.
//!
//! The file can turn into zeros between two reads of one byte, so every part is copied first, and only
//! the copy is checked and used.
//!
//! Numbers are little-endian, and nothing is padded but a batch's end.

mod kept;
mod sums;

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use unit::{
    Ctx, EntryPoint, Exit, FlagsAt, Home, HostFlags, MapId, RegisterMap, Reloc, Row, Stub, Unit,
};

pub use kept::{Kept, Room, Sink, Tally};
pub use sums::PageDigest;
use sums::sum;

/// A batch starts with this. Its last byte is the version of the form.
pub const MAGIC: [u8; 8] = *b"rootstk\x07";

/// Batches start at multiples of this. Whoever appends one to a file of another length, as a crash
/// may leave it, goes to the next multiple first.
pub const ALIGN: usize = 4096;

/// The file as it was at the start.
pub trait File: Sync {
    /// Its bytes. The number does not change.
    fn size(&self) -> usize;

    /// Copies the bytes from `at` on. False if they can't be had; what `to` holds then means nothing.
    fn read(&self, at: usize, to: &mut [u8]) -> bool;
}

/// What units were made by and for. Units of another identity are of no use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The translator's version.
    pub translator: u32,
    /// The register plan's number.
    pub plan: u32,
    /// The features of the host's CPU the code uses.
    pub host_features: u64,
    /// The features the guest's ID registers tell of.
    pub guest_features: u64,
}

/// Magic, identity, length, count.
const FIXED: usize = 8 + IDENTITY + 8 + 4;
const IDENTITY: usize = 24;
const HEADER: usize = FIXED + 8;
const INDEX_ROW: usize = 8 + 4 + 4 + 8;
/// The most records a batch has. So nobody makes room for more because of a damaged count.
const MOST_ROWS: usize = 1 << 16;

/// The most pages that a batch is made of, so that its index is less than 64 KiB: that is made in one piece.
const MOST_PAGES: usize = 900;

/// Units on their way to the store.
#[derive(Default)]
pub struct Batch {
    records: BTreeMap<(PageDigest, Ctx), Vec<u8>>,
    len: usize,
}

impl Batch {
    /// Adds a unit made from the page with this digest and these words. False, and nothing changes, if
    /// it uses words the page does not have, or is larger than the form allows.
    pub fn add(&mut self, page: PageDigest, ctx: Ctx, unit: &Unit, words: &[u32]) -> bool {
        pack(unit, words).is_some_and(|bytes| self.add_packed(page, ctx, &bytes))
    }

    /// The same with what [`pack`] made.
    pub(crate) fn add_packed(&mut self, page: PageDigest, ctx: Ctx, bytes: &[u8]) -> bool {
        let record = self.records.get(&(page, ctx)).map(Vec::len);
        let rows = self.records.len() + usize::from(record.is_none());
        let len = record.unwrap_or(0) + bytes.len();
        if rows > MOST_ROWS || u32::try_from(len).is_err() {
            return false;
        }
        let record = self.records.entry((page, ctx)).or_default();
        if record.try_reserve(bytes.len()).is_err() {
            return false;
        }
        record.extend(bytes);
        self.len += bytes.len();
        true
    }

    /// Takes records out until there are as many bytes as that, or as many pages as a batch has, or all.
    fn split(&mut self, bytes: usize) -> Batch {
        let mut part = Batch::default();
        while part.size() < bytes
            && part.records.len() < MOST_PAGES
            && let Some((page, record)) = self.records.pop_first()
        {
            self.len -= record.len();
            part.len += record.len();
            part.records.insert(page, record);
        }
        part
    }

    fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The bytes it takes in the file.
    #[must_use]
    pub fn size(&self) -> usize {
        (HEADER + self.records.len() * INDEX_ROW + self.len).next_multiple_of(ALIGN)
    }

    /// The bytes to append. None: there is no memory for them.
    #[must_use]
    pub fn bytes(&self, identity: &Identity) -> Option<Vec<u8>> {
        let size = self.size();
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).ok()?;
        let mut head = Vec::with_capacity(FIXED + self.records.len() * INDEX_ROW);
        head.extend(MAGIC);
        put_identity(&mut head, identity);
        head.extend((size as u64).to_le_bytes());
        head.extend((self.records.len() as u32).to_le_bytes());
        let mut place = place(&head[8..][..IDENTITY]);
        place = place.wrapping_add((HEADER + self.records.len() * INDEX_ROW) as u64);
        for ((page, ctx), record) in &self.records {
            head.extend(page.0.to_le_bytes());
            head.extend(ctx.0.to_le_bytes());
            head.extend((record.len() as u32).to_le_bytes());
            head.extend(sum(place, record).to_le_bytes());
            place = place.wrapping_add(record.len() as u64);
        }
        bytes.extend(&head[..FIXED]);
        bytes.extend(sum(0, &head).to_le_bytes());
        bytes.extend(&head[FIXED..]);
        self.records
            .values()
            .for_each(|record| bytes.extend(record));
        bytes.resize(size, 0);
        Some(bytes)
    }
}

/// A unit as a record holds it: the length of what follows, its words, then itself.
pub(crate) fn pack(unit: &Unit, words: &[u32]) -> Option<Vec<u8>> {
    let mut bytes = vec![0; LEN];
    let mut used = Vec::new();
    for range in &unit.used {
        used.extend(words.get(range.start as usize..range.end as usize)?);
    }
    put_list(&mut bytes, &used, |out, word: &u32| {
        out.extend(word.to_le_bytes())
    })?;
    put_unit(&mut bytes, unit)?;
    let len = u32::try_from(bytes.len() - LEN).ok()?;
    bytes[..LEN].copy_from_slice(&len.to_le_bytes());
    Some(bytes)
}

const LEN: usize = 4;

/// A unit in a record, unread but for this.
pub(crate) struct Packed {
    /// Where it starts.
    pub(crate) at: usize,
    /// The words it can be entered at.
    pub(crate) entries: Vec<u32>,
    /// A number for the words it was made from. Others have another, nearly always.
    pub(crate) made_from: u32,
}

/// The units of a record. It ends at what is none.
pub(crate) fn units(record: &[u8]) -> impl Iterator<Item = Packed> {
    let mut rest = Reader(record);
    core::iter::from_fn(move || {
        let at = record.len() - rest.0.len();
        let mut unit = Reader(rest.unit().ok()?);
        let words = unit.items(4).ok()?;
        let _code = unit.items(1).ok()?;
        let which = unit.items(8).ok()?;
        let word = |read: &mut Reader<'_>| {
            let word = read.u32()?;
            read.u32().map(|_| word)
        };
        let bytes = words.iter().chain(which);
        Some(Packed {
            at,
            entries: unit.list(8, word).ok()?,
            made_from: bytes.fold(0x811c_9dc5, |sum, &byte| {
                (sum ^ u32::from(byte)).wrapping_mul(0x0100_0193)
            }),
        })
    })
}

/// Whether the unit at `at` of a record was made from this word of its page, among others.
pub(crate) fn uses(record: &[u8], at: usize, word: u32) -> bool {
    let ranges = || {
        let mut read = Reader(Reader(record.get(at..)?).unit().ok()?);
        let (_words, _code) = (read.items(4).ok()?, read.items(1).ok()?);
        read.items(8).ok()
    };
    let ranges = ranges().unwrap_or_default().as_chunks::<4>().0;
    let ends = |pair: &[[u8; 4]; 2]| pair.map(u32::from_le_bytes);
    let mut ranges = ranges.as_chunks::<2>().0.iter().map(ends);
    ranges.any(|[start, end]| (start..end).contains(&word))
}

/// The unit at `at` of a record, if it is sound and made from these words.
pub(crate) fn unpack(record: &[u8], at: usize, words: &[u32]) -> Option<Unit> {
    let mut read = Reader(Reader(record.get(at..)?).unit().ok()?);
    let made_from = read.list(4, Reader::u32).ok()?;
    let unit = get_unit(&mut read).ok()?;
    (read.0.is_empty() && is_from(&unit, &made_from, words)).then_some(unit)
}

/// What the file had at the start.
pub struct Store {
    records: BTreeMap<(PageDigest, Ctx), Vec<Record>>,
    /// It has all that the file has for this identity.
    whole: bool,
}

struct Record {
    range: Range<usize>,
    /// What it adds up to at its place.
    sum: [u8; 8],
    place: u64,
}

impl Store {
    /// Reads the indexes of the batches with this identity, as far as they fit in some `most` bytes. What comes after
    /// that counts as not in the file.
    #[must_use]
    pub fn open(file: &dyn File, identity: &Identity, most: usize) -> Store {
        let mut store = Store {
            records: BTreeMap::new(),
            whole: true,
        };
        let mut left = most;
        let mut wanted = Vec::new();
        put_identity(&mut wanted, identity);
        let mut at = 0;
        while at < file.size() {
            let len = match Index::read(file, at) {
                Ok(index) => {
                    if index.identity == *wanted && store.whole {
                        store.whole = store.add(at, &index, &mut left);
                    }
                    index.len
                }
                Err(Short) => ALIGN,
            };
            at = at.saturating_add(len);
        }
        store
    }

    /// False: there was no room for all of them.
    fn add(&mut self, batch: usize, index: &Index, left: &mut usize) -> bool {
        /// What a page takes in the tree, whose nodes may be half empty, and a record in its list.
        const PAGE: usize = 128;
        const RECORD: usize = 64;
        let mut start = batch + HEADER + size_of_val(&*index.rows);
        let place = place(&index.identity).wrapping_sub(batch as u64);
        for row in &index.rows {
            let mut read = Reader(row);
            let fields = (read.array(), read.u32(), read.u32(), read.array());
            let (Ok(page), Ok(ctx), Ok(len), Ok(sum)) = fields else {
                return true;
            };
            let range = start..start + len as usize;
            start = range.end;
            let Some(rest) = left.checked_sub(PAGE + RECORD) else {
                return false;
            };
            *left = rest;
            let records = self
                .records
                .entry((PageDigest(u64::from_le_bytes(page)), Ctx(ctx)))
                .or_default();
            if records.try_reserve_exact(1).is_err() {
                return false;
            }
            let place = place.wrapping_add(range.start as u64);
            records.push(Record { range, sum, place });
        }
        true
    }

    /// Whether everything is in it that the file has for this identity.
    pub(crate) fn is_whole(&self) -> bool {
        self.whole
    }

    /// The records of the page with this digest, in this context. What is damaged is left out.
    pub(crate) fn records(
        &self,
        file: &dyn File,
        page: PageDigest,
        ctx: Ctx,
    ) -> impl DoubleEndedIterator<Item = Vec<u8>> {
        let records = self.records.get(&(page, ctx)).into_iter().flatten();
        records.filter_map(|record| {
            // Before there is room made for it: the end may be missing.
            if record.range.end > file.size() {
                return None;
            }
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(record.range.len()).ok()?;
            bytes.resize(record.range.len(), 0);
            let had = file.read(record.range.start, &mut bytes);
            (had && sum(record.place, &bytes).to_le_bytes() == record.sum).then_some(bytes)
        })
    }
}

/// Whether a unit is sound, and `made_from`, the words it uses, are what `words` has there.
fn is_from(unit: &Unit, made_from: &[u32], words: &[u32]) -> bool {
    let mut made_from = made_from.iter();
    let used = |range: &Range<u32>| {
        let these = words.get(range.start as usize..range.end as usize);
        these.is_some_and(|these| these.iter().all(|word| made_from.next() == Some(word)))
    };
    unit.check().is_ok() && unit.used.iter().all(used) && made_from.next().is_none()
}

/// A whole batch's index.
struct Index {
    identity: [u8; IDENTITY],
    /// The whole batch's.
    len: usize,
    rows: Vec<[u8; INDEX_ROW]>,
}

impl Index {
    /// The index of the batch at `at`, if there is one.
    fn read(file: &dyn File, at: usize) -> Result<Index, Short> {
        let mut head = vec![0; HEADER];
        let left = file.size() - at;
        if left < HEADER || !file.read(at, &mut head) {
            return Err(Short);
        }
        let mut read = Reader(&head);
        if read.array()? != MAGIC {
            return Err(Short);
        }
        let identity = read.array()?;
        let len = usize::try_from(u64::from_le_bytes(read.array()?)).map_err(|_| Short)?;
        let count = read.u32()? as usize;
        let written = read.array()?;
        if count > MOST_ROWS || count * INDEX_ROW > left - HEADER {
            return Err(Short);
        }
        let mut rows = Vec::new();
        rows.try_reserve_exact(count).map_err(|_| Short)?;
        rows.resize(count, [0; INDEX_ROW]);
        if !file.read(at + HEADER, rows.as_flattened_mut()) {
            return Err(Short);
        }
        head.truncate(FIXED);
        head.extend(rows.as_flattened());
        let sound = len >= HEADER + rows.as_flattened().len() && len.is_multiple_of(ALIGN);
        if !sound || sum(0, &head).to_le_bytes() != written {
            return Err(Short);
        }
        Ok(Index {
            identity,
            len,
            rows,
        })
    }
}

/// Where a batch's records count from for their sums. So one of another identity, which was there before, has another sum.
fn place(identity: &[u8]) -> u64 {
    sum(0, identity)
}

fn put_identity(out: &mut Vec<u8>, identity: &Identity) {
    out.extend(identity.translator.to_le_bytes());
    out.extend(identity.plan.to_le_bytes());
    out.extend(identity.host_features.to_le_bytes());
    out.extend(identity.guest_features.to_le_bytes());
}

/// A list is its length and then its items.
fn put_list<T>(out: &mut Vec<u8>, items: &[T], put: impl Fn(&mut Vec<u8>, &T)) -> Option<()> {
    out.extend(u32::try_from(items.len()).ok()?.to_le_bytes());
    items.iter().for_each(|item| put(out, item));
    Some(())
}

fn put_unit(out: &mut Vec<u8>, unit: &Unit) -> Option<()> {
    let two = |out: &mut Vec<u8>, a: u32, b: u32| {
        out.extend(a.to_le_bytes());
        out.extend(b.to_le_bytes());
    };
    put_list(out, &unit.code, |out, &byte| out.push(byte))?;
    put_list(out, &unit.used, |out, range| {
        two(out, range.start, range.end)
    })?;
    put_list(out, &unit.entries, |out, entry| {
        two(out, entry.word, entry.host)
    })?;
    put_rows(out, unit)?;
    put_list(out, &unit.maps, |out, map| {
        out.extend(map.x.iter().chain(&map.v).map(|&home| home_code(home)));
    })?;
    put_list(out, &unit.exits, |out, exit| {
        out.extend(exit.host.to_le_bytes());
        out.extend(exit.target.to_le_bytes());
    })?;
    put_list(out, &unit.relocs, |out, reloc| {
        let (tag, at, value) = reloc_code(*reloc);
        out.push(tag);
        out.extend(at.to_le_bytes());
        out.extend(value.to_le_bytes());
    })
}

fn get_unit(read: &mut Reader) -> Result<Unit, Short> {
    let code = read.u32()? as usize;
    let code = read.bytes(code)?.to_vec();
    let used = read.list(8, |read| Ok(read.u32()?..read.u32()?))?;
    let entries = read.list(8, |read| {
        Ok(EntryPoint {
            word: read.u32()?,
            host: read.u32()?,
        })
    })?;
    let side = get_rows(read, &used)?;
    Ok(Unit {
        code,
        used,
        entries,
        side,
        maps: read.list(64, |read| {
            let (x, v): ([u8; 32], [u8; 32]) = (read.array()?, read.array()?);
            Ok(RegisterMap {
                x: x.map(home_of),
                v: v.map(home_of),
            })
        })?,
        exits: read.list(12, |read| {
            Ok(Exit {
                host: read.u32()?,
                target: i64::from_le_bytes(read.array()?),
            })
        })?,
        relocs: read.list(13, |read| {
            let [tag] = read.array()?;
            reloc_of(tag, read.u32()?, i64::from_le_bytes(read.array()?)).ok_or(Short)
        })?,
    })
}

/// Rows make up most of a unit. One that follows the row before it, in the plan, takes three bytes:
/// host bytes since that row, its flags with its length, its commit. Any other is [`WHOLE`] and then
/// every field.
fn put_rows(out: &mut Vec<u8>, unit: &Unit) -> Option<()> {
    let mut next = (0, first_word(&unit.used));
    out.extend(u32::try_from(unit.side.len()).ok()?.to_le_bytes());
    for row in &unit.side {
        let (tag, value) = flags_code(row.flags);
        let step = row.host.checked_sub(next.0).filter(|&n| n < WHOLE.into());
        let follows = row.word == next.1 && row.map == MapId::PLAN && value == 0;
        let short = follows && row.len < 1 << (8 - TAG_BITS);
        match (step, u8::try_from(row.commit)) {
            (Some(step), Ok(commit)) if short => {
                out.extend([step as u8, row.len << TAG_BITS | tag, commit]);
            }
            _ => {
                out.push(WHOLE);
                out.extend(row.host.to_le_bytes());
                out.extend(row.word.to_le_bytes());
                out.extend([row.len, tag, value]);
                out.extend(row.map.0.to_le_bytes());
                out.extend(row.commit.to_le_bytes());
            }
        }
        next = (row.host, row.word.wrapping_add(row.len.into()));
    }
    Some(())
}

fn get_rows(read: &mut Reader, used: &[Range<u32>]) -> Result<Vec<Row>, Short> {
    let mut next = (0_u32, first_word(used));
    let count = read.u32()? as usize;
    if count > read.0.len() / 3 {
        return Err(Short);
    }
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let [step] = read.array()?;
        let row = if step == WHOLE {
            let (host, word) = (read.u32()?, read.u32()?);
            let [len, tag, value] = read.array()?;
            Row {
                host,
                word,
                len,
                flags: flags_of(tag, value).ok_or(Short)?,
                map: MapId(u16::from_le_bytes(read.array()?)),
                commit: u16::from_le_bytes(read.array()?),
            }
        } else {
            let [kind, commit] = read.array()?;
            Row {
                host: next.0.checked_add(step.into()).ok_or(Short)?,
                word: next.1,
                len: kind >> TAG_BITS,
                flags: flags_of(kind & ((1 << TAG_BITS) - 1), 0).ok_or(Short)?,
                map: MapId::PLAN,
                commit: commit.into(),
            }
        };
        next = (row.host, row.word.wrapping_add(row.len.into()));
        rows.push(row);
    }
    Ok(rows)
}

const WHOLE: u8 = u8::MAX;
const TAG_BITS: u32 = 3;

fn first_word(used: &[Range<u32>]) -> u32 {
    used.first().map_or(0, |range| range.start)
}

fn flags_code(flags: FlagsAt) -> (u8, u8) {
    match flags {
        FlagsAt::Saved => (0, 0),
        FlagsAt::Borrow => (1, 0),
        FlagsAt::Carry => (2, 0),
        FlagsAt::Logic => (3, 0),
        FlagsAt::FpCompare { swapped } => (4, swapped.into()),
        FlagsAt::SavedAnd(HostFlags(flags)) => (5, flags),
    }
}

fn flags_of(tag: u8, value: u8) -> Option<FlagsAt> {
    Some(match (tag, value) {
        (0, 0) => FlagsAt::Saved,
        (1, 0) => FlagsAt::Borrow,
        (2, 0) => FlagsAt::Carry,
        (3, 0) => FlagsAt::Logic,
        (4, 0 | 1) => FlagsAt::FpCompare {
            swapped: value == 1,
        },
        (5, flags) => FlagsAt::SavedAnd(HostFlags(flags)),
        _ => return None,
    })
}

/// No host has a register 255.
const SLOT: u8 = u8::MAX;
/// And none has one from here on: with the number of a vector register.
const SMALLEST: u8 = 0x80;

fn home_code(home: Home) -> u8 {
    match home {
        Home::Reg(number) => number,
        Home::Slot => SLOT,
        Home::Smallest(register) => SMALLEST | register,
    }
}

fn home_of(code: u8) -> Home {
    match code {
        SLOT => Home::Slot,
        SMALLEST.. => Home::Smallest(code & 31),
        _ => Home::Reg(code),
    }
}

fn reloc_code(reloc: Reloc) -> (u8, u32, i64) {
    match reloc {
        Reloc::GuestPc { at, add } => (0, at, add),
        Reloc::Known { at, id } => (1, at, id.into()),
        Reloc::Stub { at, id } => (2, at, stub_code(id).into()),
        Reloc::Region { at, add } => (3, at, add.into()),
    }
}

fn reloc_of(tag: u8, at: u32, value: i64) -> Option<Reloc> {
    Some(match tag {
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
const STUBS: [Stub; 20] = [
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

/// The bytes end too early, or hold a value that means nothing.
struct Short;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Result<&'a [u8], Short> {
        let (bytes, rest) = self.0.split_at_checked(len).ok_or(Short)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Short> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or(Short)?;
        self.0 = rest;
        Ok(*bytes)
    }

    fn u32(&mut self) -> Result<u32, Short> {
        self.array().map(u32::from_le_bytes)
    }

    /// What [`pack`] made, without its length.
    fn unit(&mut self) -> Result<&'a [u8], Short> {
        let len = self.u32()? as usize;
        self.bytes(len)
    }

    /// A list of items of `size` bytes. It takes no memory for more than the bytes can hold.
    fn list<T>(
        &mut self,
        size: usize,
        get: impl Fn(&mut Reader<'a>) -> Result<T, Short>,
    ) -> Result<Vec<T>, Short> {
        let mut items = Reader(self.items(size)?);
        let mut list = Vec::with_capacity(items.0.len() / size);
        while !items.0.is_empty() {
            list.push(get(&mut items)?);
        }
        Ok(list)
    }

    /// The bytes of such a list's items.
    fn items(&mut self, size: usize) -> Result<&'a [u8], Short> {
        let count = self.u32()? as usize;
        self.bytes(count.checked_mul(size).ok_or(Short)?)
    }
}

/// A file that is here already.
#[cfg(test)]
pub(crate) struct Bytes<'a>(pub(crate) &'a [u8]);

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::*;

    pub(super) const IDENTITY: Identity = Identity {
        translator: 1,
        plan: 2,
        host_features: 3,
        guest_features: 4,
    };

    /// The page that units are made from.
    pub(super) const WORDS: [u32; 16] = [7, 6, 5, 4, 3, 2, 1, 0, 8, 9, 10, 11, 12, 13, 14, 15];

    impl File for Bytes<'_> {
        fn size(&self) -> usize {
            self.0.len()
        }
        fn read(&self, at: usize, to: &mut [u8]) -> bool {
            let from = self.0.get(at..).and_then(|rest| rest.get(..to.len()));
            from.map(|from| to.copy_from_slice(from)).is_some()
        }
    }

    /// A file that turns into zeros after some reads.
    struct Failing<'a>(&'a [u8], AtomicUsize);

    impl File for Failing<'_> {
        fn size(&self) -> usize {
            self.0.len()
        }
        fn read(&self, at: usize, to: &mut [u8]) -> bool {
            for (at, to) in (at..).zip(to) {
                let left = self
                    .1
                    .try_update(Relaxed, Relaxed, |left| left.checked_sub(1));
                *to = if left.is_ok() { self.0[at] } else { 0 };
            }
            true
        }
    }

    /// A unit with every kind of flags, home, stub and relocation.
    pub(super) fn full(target: i64) -> Unit {
        let flags = [
            FlagsAt::Saved,
            FlagsAt::Borrow,
            FlagsAt::Carry,
            FlagsAt::Logic,
            FlagsAt::FpCompare { swapped: false },
            FlagsAt::FpCompare { swapped: true },
            FlagsAt::SavedAnd(HostFlags(0x41)),
        ];
        let row = |(at, &flags): (u32, _)| Row {
            host: at,
            word: 3 + at,
            len: 2,
            flags,
            map: MapId(at as u16 % 2),
            commit: 0x1234,
        };
        let stubs = STUBS
            .into_iter()
            .chain([Stub::Op(0), Stub::Op(u16::MAX), Stub::Mem(7)]);
        let mut relocs: Vec<Reloc> = stubs.map(|id| Reloc::Stub { at: 8, id }).collect();
        relocs.extend([
            Reloc::GuestPc { at: 8, add: -4 },
            Reloc::Known {
                at: 8,
                id: u32::MAX,
            },
        ]);
        let mut x = [Home::Slot; 32];
        x[0] = Home::Reg(3);
        x[1] = Home::Smallest(31);
        Unit {
            code: vec![0, 0, 0, unit::JMP, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            used: vec![3..9, 9..11],
            entries: vec![
                EntryPoint { word: 3, host: 0 },
                EntryPoint { word: 9, host: 7 },
            ],
            side: (0..).zip(&flags).map(row).collect(),
            maps: vec![RegisterMap {
                x,
                v: [Home::Reg(31); 32],
            }],
            exits: vec![Exit { host: 3, target }],
            relocs,
        }
    }

    const ONE: PageDigest = PageDigest(1);
    const TWO: PageDigest = PageDigest(2);

    fn batch(units: &[(PageDigest, Ctx, &Unit)]) -> Vec<u8> {
        let mut batch = Batch::default();
        assert!(
            units
                .iter()
                .all(|&(page, ctx, unit)| batch.add(page, ctx, unit, &WORDS))
        );
        let size = batch.size();
        let bytes = batch.bytes(&IDENTITY).unwrap();
        assert_eq!((bytes.len(), bytes.len() % ALIGN), (size, 0));
        bytes
    }

    fn get(bytes: &[u8], page: PageDigest, ctx: Ctx) -> Vec<Unit> {
        found(&Bytes(bytes), page, ctx, &WORDS)
    }

    fn found(file: &dyn File, page: PageDigest, ctx: Ctx, words: &[u32]) -> Vec<Unit> {
        let unpacked = |record: Vec<u8>| {
            let units = units(&record).filter_map(|packed| {
                let unit = unpack(&record, packed.at, words)?;
                let entries = unit.entries.iter().map(|entry| entry.word);
                assert!(entries.eq(packed.entries));
                Some(unit)
            });
            units.collect::<Vec<_>>()
        };
        let store = Store::open(file, &IDENTITY, usize::MAX);
        let records = store.records(file, page, ctx);
        records.flat_map(unpacked).collect()
    }

    #[test]
    fn units_come_back_as_they_were_by_page_and_context() {
        let (a, b, c) = (full(-16), full(i64::MAX), full(4));
        let mut bytes = batch(&[(TWO, Ctx(1), &a), (ONE, Ctx(0), &b), (ONE, Ctx(0), &a)]);
        bytes.extend(batch(&[(TWO, Ctx(0), &c), (ONE, Ctx(0), &c)]));
        assert_eq!(get(&bytes, ONE, Ctx(0)), [b, a.clone(), c.clone()]);
        assert_eq!(get(&bytes, TWO, Ctx(0)), [c]);
        assert_eq!(get(&bytes, TWO, Ctx(1)), [a]);
        assert_eq!(get(&bytes, ONE, Ctx(1)), []);
        assert_eq!(get(&[], ONE, Ctx(0)), []);
    }

    #[test]
    fn a_row_is_itself_again_in_the_short_form_and_the_long() {
        let plain = Row {
            host: 0,
            word: 3,
            len: 1,
            flags: FlagsAt::Saved,
            map: MapId::PLAN,
            commit: 0,
        };
        let row = |host, word| Row {
            host,
            word,
            ..plain
        };
        // Each with what it differs in from one that follows the row before.
        let cases = [
            (row(300, 5), true, "far off in host code"),
            (row(4, 6), true, "not the next word"),
            (row(4, 5), false, "nothing"),
            (
                Row {
                    len: 31,
                    ..row(4, 5)
                },
                false,
                "long",
            ),
            (
                Row {
                    len: 32,
                    ..row(4, 5)
                },
                true,
                "too long",
            ),
            (
                Row {
                    commit: 255,
                    ..row(257, 5)
                },
                false,
                "the largest that fit",
            ),
            (
                Row {
                    commit: 256,
                    ..row(4, 5)
                },
                true,
                "commits late",
            ),
            (
                Row {
                    map: MapId(1),
                    ..row(4, 5)
                },
                true,
                "in another map",
            ),
        ];
        let flags = [FlagsAt::Borrow, FlagsAt::Carry, FlagsAt::Logic]
            .map(|flags| (Row { flags, ..row(4, 5) }, false, "flags"));
        for (row, whole, what) in cases.into_iter().chain(flags) {
            let side = vec![plain, after(plain), row];
            let unit = Unit {
                used: core::iter::once(3..99).collect(),
                side,
                ..Unit::default()
            };
            let mut bytes = Vec::new();
            put_rows(&mut bytes, &unit).unwrap();
            assert_eq!(bytes.len(), 4 + 6 + if whole { 16 } else { 3 }, "{what}");
            let mut read = Reader(&bytes);
            assert!(
                get_rows(&mut read, &unit.used).is_ok_and(|rows| rows == unit.side),
                "{what}"
            );
            assert!(read.0.is_empty());
        }
    }

    /// The row behind one, 3 bytes on.
    fn after(row: Row) -> Row {
        Row {
            host: row.host + 3,
            word: row.word + 1,
            ..row
        }
    }

    #[test]
    fn units_of_another_identity_are_passed_over() {
        let (a, b) = (full(0), full(4));
        let mut bytes = batch(&[(ONE, Ctx(0), &a)]);
        bytes.extend(batch(&[(ONE, Ctx(0), &b)]));
        let others = [
            Identity {
                translator: 9,
                ..IDENTITY
            },
            Identity {
                plan: 9,
                ..IDENTITY
            },
            Identity {
                host_features: 9,
                ..IDENTITY
            },
            Identity {
                guest_features: 9,
                ..IDENTITY
            },
        ];
        for other in others {
            let mut batch = Batch::default();
            batch.add(ONE, Ctx(0), &full(8), &WORDS);
            let mut mixed = batch.bytes(&other).unwrap();
            mixed.extend(&bytes);
            assert_eq!(get(&mixed, ONE, Ctx(0)), [a.clone(), b.clone()]);
            assert_eq!(
                Store::open(&Bytes(&mixed), &other, usize::MAX)
                    .records
                    .len(),
                1
            );
        }
    }

    /// As a host that crashed while it appended leaves it, and went on at the next multiple.
    #[test]
    fn a_torn_batch_costs_its_own_units_alone() {
        let (a, b, c) = (full(0), full(4), full(8));
        let torn = batch(&[(ONE, Ctx(0), &b)]);
        for kept in 0..torn.len() {
            if kept % 7 != 0 && kept > 1200 {
                continue;
            }
            let mut bytes = batch(&[(ONE, Ctx(0), &a)]);
            bytes.extend(&torn[..kept]);
            assert!(
                get(&bytes, ONE, Ctx(0)).starts_with(core::slice::from_ref(&a)),
                "{kept}"
            );
            bytes.resize(bytes.len().next_multiple_of(ALIGN), 0);
            bytes.extend(batch(&[(ONE, Ctx(0), &c)]));
            let found = get(&bytes, ONE, Ctx(0));
            let whole = [a.clone(), b.clone(), c.clone()];
            assert!(
                found == whole || found == [a.clone(), c.clone()],
                "{kept} bytes kept"
            );
        }
    }

    #[test]
    fn a_changed_byte_never_gives_another_unit() {
        let (a, b) = (full(0), full(4));
        let bytes = batch(&[(ONE, Ctx(0), &a), (TWO, Ctx(0), &b)]);
        for at in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[at] ^= 0x10;
            for (page, unit) in [(ONE, &a), (TWO, &b)] {
                let found = get(&changed, page, Ctx(0));
                assert!(
                    found.is_empty() || found == core::slice::from_ref(unit),
                    "byte {at}"
                );
            }
        }
    }

    /// What disks and machines that stop leave: the index is whole, and a record is not what it says.
    #[test]
    fn a_record_that_is_zeros_older_or_anothers_is_passed_over() {
        let (a, b) = (full(0), full(4));
        let units = [(ONE, Ctx(0), &a), (TWO, Ctx(0), &b)];
        let bytes = batch(&units);
        let earlier = {
            let mut batch = Batch::default();
            for (page, ctx, unit) in units {
                assert!(batch.add(page, ctx, unit, &WORDS));
            }
            let plan = IDENTITY.plan + 1;
            batch.bytes(&Identity { plan, ..IDENTITY }).unwrap()
        };
        let len = pack(&a, &WORDS).unwrap().len();
        assert_eq!(pack(&b, &WORDS).unwrap().len(), len);
        let first = HEADER + 2 * INDEX_ROW;
        let second = first + len;
        let left = |change: &dyn Fn(&mut [u8])| {
            let mut bytes = bytes.clone();
            change(&mut bytes);
            [ONE, TWO].map(|page| get(&bytes, page, Ctx(0)).len())
        };
        assert_eq!(left(&|_| ()), [1, 1]);
        assert_eq!(left(&|bytes| bytes[first..second].fill(0)), [0, 1]);
        assert_eq!(left(&|bytes| bytes[second + 64..].fill(0)), [1, 0]);
        assert_eq!(
            left(&|bytes| bytes.copy_within(first..second, second)),
            [1, 0]
        );
        let swap = |bytes: &mut [u8]| {
            let (one, other) = bytes[first..].split_at_mut(len);
            one.swap_with_slice(&mut other[..len]);
        };
        assert_eq!(left(&swap), [0, 0]);
        // The same units, but what comes before them says who made them, and that is not so.
        let head = |bytes: &mut [u8]| bytes[..first].copy_from_slice(&earlier[..first]);
        assert_eq!(left(&head), [0, 0]);
        let index =
            |bytes: &mut [u8]| bytes[HEADER..first].copy_from_slice(&earlier[HEADER..first]);
        assert_eq!(left(&index), [0, 0]);
    }

    /// The same words elsewhere in the page don't count, nor does a page of the same digest.
    #[test]
    fn a_unit_is_only_for_the_words_it_was_made_from() {
        let unit = full(0);
        let bytes = batch(&[(ONE, Ctx(0), &unit)]);
        let with = |words: &[u32]| found(&Bytes(&bytes), ONE, Ctx(0), words);
        for at in 0..WORDS.len() {
            let mut words = WORDS;
            words[at] ^= 1;
            let same = !unit.uses(at as u32);
            assert_eq!(with(&words).len(), usize::from(same), "word {at}");
        }
        assert_eq!(with(&WORDS[..11]).len(), 1);
        assert_eq!(with(&WORDS[..10]).len(), 0, "a shorter page");
        assert!(!Batch::default().add(ONE, Ctx(0), &unit, &WORDS[..10]));
    }

    #[test]
    fn a_file_that_turns_into_zeros_between_two_bytes_gives_no_wrong_unit() {
        let (a, b) = (full(0), full(4));
        let bytes = batch(&[(ONE, Ctx(0), &a), (ONE, Ctx(1), &b)]);
        for left in 0..bytes.len() * 2 {
            let file = Failing(&bytes, AtomicUsize::new(left));
            let units = found(&file, ONE, Ctx(1), &WORDS);
            assert!(
                units.is_empty() || units == core::slice::from_ref(&b),
                "{left}"
            );
        }
    }

    /// Has the sums of a batch of one record be right, as if it had been written so.
    fn seal(bytes: &mut [u8]) {
        let (head, records) = bytes.split_at_mut(HEADER + INDEX_ROW);
        let (fixed, rest) = head.split_at_mut(FIXED);
        let (its_sum, row) = rest.split_at_mut(8);
        let (row, record_sum) = row.split_at_mut(INDEX_ROW - 8);
        let len = u32::from_le_bytes(*row.last_chunk().unwrap());
        if let Some(record) = records.get(..len as usize) {
            let place =
                place(&fixed[8..][..super::IDENTITY]).wrapping_add((HEADER + INDEX_ROW) as u64);
            record_sum.copy_from_slice(&sum(place, record).to_le_bytes());
        }
        let head = [fixed, row, record_sum].concat();
        its_sum.copy_from_slice(&sum(0, &head).to_le_bytes());
    }

    #[test]
    fn no_contents_make_the_reader_fail_otherwise_than_by_finding_nothing() {
        let mut batch = Batch::default();
        batch.add(ONE, Ctx(0), &full(0), &WORDS);
        let used = HEADER + INDEX_ROW + batch.len;
        let bytes = batch.bytes(&IDENTITY).unwrap();
        for at in 0..used {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut changed = bytes.clone();
                changed[at] = value;
                seal(&mut changed);
                for unit in found(&Bytes(&changed), ONE, Ctx(0), &WORDS) {
                    assert_eq!(unit.check(), Ok(()));
                }
            }
        }
    }
}
