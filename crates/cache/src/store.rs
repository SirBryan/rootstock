//! Units kept across starts (docs/interfaces.md, section 7), in a file beside the virtual machine's
//! disk that only the monitor reads and only ever grows.
//!
//! It is a row of batches, each written whole, at a multiple of [`ALIGN`]:
//!
//! | Part | Contents |
//! |---|---|
//! | Header | [`MAGIC`], the [`Identity`], the batch's length and number of records, the digest of these and the index |
//! | Index | For each record: the digest of its ARM page, its context, its length, its own digest |
//! | Records | One after the other: the units made from a page in a context |
//!
//! So a start reads the indexes alone, and a record is read and checked when its page first runs.
//! A batch of another identity, one that is torn or damaged, and a damaged record are passed over:
//! their pages are translated again. An empty file is a store with nothing in it.
//!
//! Numbers are little-endian, and nothing is padded but a batch's end.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Range;

use unit::{
    Ctx, EntryPoint, Exit, FlagsAt, Home, HostFlags, MapId, RegisterMap, Reloc, Row, Stub, Unit,
};

/// A batch starts with this. Its last byte is the version of the form.
pub const MAGIC: [u8; 8] = *b"rootstk\x01";

/// Batches start at multiples of this. Whoever appends one to a file of another length, as a crash
/// may leave it, goes to the next multiple first.
pub const ALIGN: usize = 4096;

/// A SHA-256. The caller brings the function: the monitor has the CPU's instructions for it.
pub type Digest = [u8; 32];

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
const FIXED: usize = 8 + 24 + 8 + 4;
const HEADER: usize = FIXED + 32;
const INDEX_ROW: usize = 32 + 4 + 4 + 32;

/// Units on their way to the store.
#[derive(Default)]
pub struct Batch {
    records: BTreeMap<(Digest, Ctx), Vec<u8>>,
    len: usize,
}

impl Batch {
    /// Adds a unit made from the page with this digest. False, and nothing changes, if it is larger
    /// than the form allows.
    pub fn add(&mut self, page: Digest, ctx: Ctx, unit: &Unit) -> bool {
        let mut bytes = Vec::new();
        let record = self.records.get(&(page, ctx)).map_or(0, Vec::len);
        if put_unit(&mut bytes, unit).is_none() || u32::try_from(record + bytes.len()).is_err() {
            return false;
        }
        self.len += bytes.len();
        self.records
            .entry((page, ctx))
            .or_default()
            .append(&mut bytes);
        true
    }

    /// The bytes it takes in the file.
    #[must_use]
    pub fn size(&self) -> usize {
        (HEADER + self.records.len() * INDEX_ROW + self.len).next_multiple_of(ALIGN)
    }

    /// The bytes to append, and an empty batch in this one's place.
    pub fn take(&mut self, identity: &Identity, digest: impl Fn(&[u8]) -> Digest) -> Vec<u8> {
        let size = self.size();
        let mut head = Vec::with_capacity(FIXED + self.records.len() * INDEX_ROW);
        head.extend(MAGIC);
        put_identity(&mut head, identity);
        head.extend((size as u64).to_le_bytes());
        head.extend((self.records.len() as u32).to_le_bytes());
        for ((page, ctx), record) in &self.records {
            head.extend(page);
            head.extend(ctx.0.to_le_bytes());
            head.extend((record.len() as u32).to_le_bytes());
            head.extend(digest(record));
        }
        let mut bytes = Vec::with_capacity(size);
        bytes.extend(&head[..FIXED]);
        bytes.extend(digest(&head));
        bytes.extend(&head[FIXED..]);
        self.records
            .values()
            .for_each(|record| bytes.extend(record));
        bytes.resize(size, 0);
        *self = Batch::default();
        bytes
    }
}

/// The store as it was at the start.
pub struct Store<'a> {
    bytes: &'a [u8],
    records: BTreeMap<(Digest, Ctx), Vec<Record>>,
}

struct Record {
    range: Range<usize>,
    digest: Digest,
}

impl<'a> Store<'a> {
    /// Reads the indexes of the batches with this identity.
    #[must_use]
    pub fn open(
        bytes: &'a [u8],
        identity: &Identity,
        digest: impl Fn(&[u8]) -> Digest,
    ) -> Store<'a> {
        let mut store = Store {
            bytes,
            records: BTreeMap::new(),
        };
        let mut wanted = Vec::new();
        put_identity(&mut wanted, identity);
        let mut at = 0;
        while let Some(batch) = bytes.get(at..).filter(|rest| !rest.is_empty()) {
            at += match read_index(batch, &digest) {
                Ok(index) => {
                    if index.identity == wanted {
                        store.add(at, &index);
                    }
                    index.len
                }
                Err(Short) => ALIGN,
            };
        }
        store
    }

    fn add(&mut self, batch: usize, index: &Index<'_>) {
        let mut start = batch + HEADER + size_of_val(index.rows);
        for row in index.rows {
            let mut read = Reader(row);
            let fields = (read.array(), read.u32(), read.u32(), read.array());
            let (Ok(page), Ok(ctx), Ok(len), Ok(digest)) = fields else {
                return;
            };
            let range = start..start + len as usize;
            start = range.end;
            self.records
                .entry((page, Ctx(ctx)))
                .or_default()
                .push(Record { range, digest });
        }
    }

    /// The units made from the page with this digest, in this context. What is damaged is left out.
    pub fn units(
        &self,
        page: &Digest,
        ctx: Ctx,
        digest: impl Fn(&[u8]) -> Digest,
    ) -> impl Iterator<Item = Unit> {
        let records = self.records.get(&(*page, ctx)).into_iter().flatten();
        let whole = records.filter_map(move |record| {
            let bytes = self.bytes.get(record.range.clone())?;
            (digest(bytes) == record.digest).then_some(Reader(bytes))
        });
        whole.flat_map(|mut read| {
            core::iter::from_fn(move || {
                (!read.0.is_empty())
                    .then(|| get_unit(&mut read).ok())
                    .flatten()
            })
            .filter(|unit| unit.check().is_ok())
        })
    }
}

struct Index<'a> {
    identity: &'a [u8],
    /// The whole batch's.
    len: usize,
    rows: &'a [[u8; INDEX_ROW]],
}

/// The index of the batch that `bytes` start with, if it is whole.
fn read_index<'a>(bytes: &'a [u8], digest: &impl Fn(&[u8]) -> Digest) -> Result<Index<'a>, Short> {
    let mut read = Reader(bytes);
    if read.array()? != MAGIC {
        return Err(Short);
    }
    let identity = read.bytes(24)?;
    let len = usize::try_from(u64::from_le_bytes(read.array()?)).map_err(|_| Short)?;
    let count = read.u32()? as usize;
    let sum: Digest = read.array()?;
    let rows = read.bytes(count.checked_mul(INDEX_ROW).ok_or(Short)?)?;
    let mut head = bytes[..FIXED].to_vec();
    head.extend(rows);
    let sound = len >= HEADER + rows.len() && len.is_multiple_of(ALIGN);
    if !sound || digest(&head) != sum {
        return Err(Short);
    }
    Ok(Index {
        identity,
        len,
        rows: rows.as_chunks().0,
    })
}

fn put_identity(out: &mut Vec<u8>, identity: &Identity) {
    out.extend(identity.translator.to_le_bytes());
    out.extend(identity.plan.to_le_bytes());
    out.extend(identity.host_features.to_le_bytes());
    out.extend(identity.guest_features.to_le_bytes());
}

/// Each list is its length and then its items.
fn put_unit(out: &mut Vec<u8>, unit: &Unit) -> Option<()> {
    fn list<T>(out: &mut Vec<u8>, items: &[T], put: impl Fn(&mut Vec<u8>, &T)) -> Option<()> {
        out.extend(u32::try_from(items.len()).ok()?.to_le_bytes());
        items.iter().for_each(|item| put(out, item));
        Some(())
    }
    let two = |out: &mut Vec<u8>, a: u32, b: u32| {
        out.extend(a.to_le_bytes());
        out.extend(b.to_le_bytes());
    };
    list(out, &unit.code, |out, &byte| out.push(byte))?;
    list(out, &unit.used, |out, range| {
        two(out, range.start, range.end)
    })?;
    list(out, &unit.entries, |out, entry| {
        two(out, entry.word, entry.host)
    })?;
    list(out, &unit.side, |out, row| {
        two(out, row.host, row.word);
        let (tag, value) = flags_code(row.flags);
        out.extend([row.len, tag, value]);
        out.extend(row.map.0.to_le_bytes());
        out.extend(row.commit.to_le_bytes());
    })?;
    list(out, &unit.maps, |out, map| {
        out.extend(map.x.iter().chain(&map.v).map(|&home| home_code(home)));
    })?;
    list(out, &unit.exits, |out, exit| {
        out.extend(exit.host.to_le_bytes());
        out.extend(exit.target.to_le_bytes());
    })?;
    list(out, &unit.relocs, |out, reloc| {
        let (tag, at, value) = reloc_code(*reloc);
        out.push(tag);
        out.extend(at.to_le_bytes());
        out.extend(value.to_le_bytes());
    })
}

fn get_unit(read: &mut Reader) -> Result<Unit, Short> {
    let code = read.u32()? as usize;
    Ok(Unit {
        code: read.bytes(code)?.to_vec(),
        used: read.list(8, |read| Ok(read.u32()?..read.u32()?))?,
        entries: read.list(8, |read| {
            Ok(EntryPoint {
                word: read.u32()?,
                host: read.u32()?,
            })
        })?,
        side: read.list(15, |read| {
            let (host, word) = (read.u32()?, read.u32()?);
            let [len, tag, value] = read.array()?;
            let flags = flags_of(tag, value).ok_or(Short)?;
            let map = MapId(u16::from_le_bytes(read.array()?));
            Ok(Row {
                host,
                word,
                len,
                flags,
                map,
                commit: u16::from_le_bytes(read.array()?),
            })
        })?,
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

fn home_code(home: Home) -> u8 {
    match home {
        Home::Reg(number) => number,
        Home::Slot => SLOT,
    }
}

fn home_of(code: u8) -> Home {
    if code == SLOT {
        Home::Slot
    } else {
        Home::Reg(code)
    }
}

fn reloc_code(reloc: Reloc) -> (u8, u32, i64) {
    match reloc {
        Reloc::GuestPc { at, add } => (0, at, add),
        Reloc::Known { at, id } => (1, at, id.into()),
        Reloc::Stub { at, id } => (2, at, stub_code(id).into()),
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
        _ => return None,
    })
}

/// The stubs without a number, by their code. A new one goes to the end.
const STUBS: [Stub; 19] = [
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
    Stub::Isb,
    Stub::Wfi,
    Stub::Wfe,
    Stub::Sev,
    Stub::Yield,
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
        Stub::Isb => 14,
        Stub::Wfi => 15,
        Stub::Wfe => 16,
        Stub::Sev => 17,
        Stub::Yield => 18,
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

    /// A list of items of `size` bytes. It takes no memory for more than the bytes can hold.
    fn list<T>(
        &mut self,
        size: usize,
        get: impl Fn(&mut Reader<'a>) -> Result<T, Short>,
    ) -> Result<Vec<T>, Short> {
        let count = self.u32()? as usize;
        let mut items = Reader(self.bytes(count.checked_mul(size).ok_or(Short)?)?);
        let mut list = Vec::with_capacity(count);
        for _ in 0..count {
            list.push(get(&mut items)?);
        }
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    const IDENTITY: Identity = Identity {
        translator: 1,
        plan: 2,
        host_features: 3,
        guest_features: 4,
    };

    /// Enough of a digest to notice a changed byte.
    fn digest(bytes: &[u8]) -> Digest {
        let sum = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |sum, &byte| {
            (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
        let mut digest = [0; 32];
        digest[..8].copy_from_slice(&sum.to_le_bytes());
        digest
    }

    /// A unit with every kind of flags, home, stub and relocation.
    fn full(target: i64) -> Unit {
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

    const ONE: Digest = [1; 32];
    const TWO: Digest = [2; 32];

    fn batch(units: &[(Digest, Ctx, &Unit)]) -> Vec<u8> {
        let mut batch = Batch::default();
        assert!(
            units
                .iter()
                .all(|&(page, ctx, unit)| batch.add(page, ctx, unit))
        );
        let size = batch.size();
        let bytes = batch.take(&IDENTITY, digest);
        assert_eq!(
            (bytes.len(), bytes.len() % ALIGN, batch.records.len()),
            (size, 0, 0)
        );
        bytes
    }

    fn get(bytes: &[u8], page: Digest, ctx: Ctx) -> Vec<Unit> {
        Store::open(bytes, &IDENTITY, digest)
            .units(&page, ctx, digest)
            .collect()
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
            batch.add(ONE, Ctx(0), &full(8));
            let mut mixed = batch.take(&other, digest);
            mixed.extend(&bytes);
            assert_eq!(get(&mixed, ONE, Ctx(0)), [a.clone(), b.clone()]);
            assert_eq!(Store::open(&mixed, &other, digest).records.len(), 1);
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

    /// With a digest that passes everything, as if the file had been made so.
    #[test]
    fn no_contents_make_the_reader_fail_otherwise_than_by_finding_nothing() {
        let blind = |_: &[u8]| [0; 32];
        let mut batch = Batch::default();
        batch.add(ONE, Ctx(0), &full(0));
        let used = HEADER + INDEX_ROW + batch.len;
        let bytes = batch.take(&IDENTITY, blind);
        for at in 0..used {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut changed = bytes.clone();
                changed[at] = value;
                let store = Store::open(&changed, &IDENTITY, blind);
                for unit in store.units(&ONE, Ctx(0), blind) {
                    assert_eq!(unit.check(), Ok(()));
                }
            }
        }
    }
}
