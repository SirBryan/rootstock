//! Units kept across starts (docs/interfaces.md, section 7), in a file beside the virtual machine's
//! disk that only the monitor reads and only ever grows.
//!
//! It is a row of batches, each written whole, at a multiple of [`ALIGN`]:
//!
//! | Part | Contents |
//! |---|---|
//! | Header | [`MAGIC`], the [`Identity`], the batch's length and number of records, whether the file [begins anew](Store) with it, a sum of these and the index |
//! | Index | For each record: the [`PageDigest`] of its ARM page, its context, its length, a sum of itself |
//! | Records | One after the other: the units made from a page in a context, each as [`Image`] has it |
//!
//! So a start reads the indexes alone, and a record is read and checked when its page first runs. What a batch has of a
//! page is one unit, if it is made from the same words and not too large.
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

mod join;
mod kept;
mod sums;

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use unit::Ctx;

use crate::Image;
use crate::queue::Queue;
use crate::reader::{Reader, Short};
use join::join;
pub use kept::{All, Kept, Room, Sink, Tally};
pub use sums::PageDigest;
use sums::sum;

/// A batch starts with this. Its last byte is the version of the form.
pub const MAGIC: [u8; 8] = *b"rootstk\x0d";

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

/// Magic, identity, length, count, whether it begins anew.
const FIXED: usize = 8 + IDENTITY + 8 + 4 + 4;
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
    /// Of each page the units, and when it last got one.
    records: BTreeMap<(PageDigest, Ctx), (u64, Vec<Image>)>,
    /// The pages of all units, in the order they came. One counts for nothing if its page has got another unit since.
    pages: Queue<(u64, (PageDigest, Ctx))>,
    ages: u64,
    /// The bytes of the units.
    len: usize,
}

impl Batch {
    /// Adds a unit made from the page with this digest. False, and nothing changes, if there is no memory for it.
    pub fn add(&mut self, page: PageDigest, ctx: Ctx, unit: &Image) -> bool {
        self.ages += 1;
        let page = (page, ctx);
        let (age, units) = self.records.entry(page).or_default();
        self.pages.push_back((self.ages, page));
        *age = self.ages;
        let added = units.try_reserve(1).is_ok();
        if added {
            units.push(unit.clone());
            self.len += unit.bytes().len();
        }
        added
    }

    /// Takes records out until there are as many bytes as that, or as many pages as a batch has, or all but those that
    /// got a unit after `age`. The pages that got nothing for longest come first, as more of the others is on its way.
    fn split(&mut self, bytes: usize, age: u64) -> Batch {
        let mut part = Batch::default();
        while part.size() < bytes
            && part.records.len() < MOST_PAGES
            && self.has_from(age)
            && let Some((age, page)) = self.pages.pop_front()
        {
            let units = self.records.remove(&page).map_or(Vec::new(), |its| its.1);
            let len = units.iter().map(|unit| unit.bytes().len()).sum::<usize>();
            self.len -= len;
            part.len += len;
            part.records.insert(page, (age, units));
        }
        part
    }

    fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Whether a page got nothing after `age`. If so, the first of `pages` is the one for longest.
    fn has_from(&mut self, age: u64) -> bool {
        while let Some((first, page)) = self.pages.front() {
            if self.records.get(page).is_some_and(|its| its.0 == *first) {
                return *first <= age;
            }
            self.pages.pop_front();
        }
        false
    }

    /// The bytes it takes in memory, or about as many as it takes in the file at most: there, the units of a page are
    /// one.
    #[must_use]
    pub fn size(&self) -> usize {
        (HEADER + self.records.len() * INDEX_ROW + self.len).next_multiple_of(ALIGN)
    }

    /// The bytes to append. None: there is no memory for them. `begins`: nothing before it in the file counts any more.
    #[must_use]
    pub fn bytes(&self, identity: &Identity, begins: bool) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(self.size()).ok()?;
        let first = HEADER + self.records.len() * INDEX_ROW;
        bytes.resize(first, 0);
        let mut head = Vec::with_capacity(first);
        head.extend(MAGIC);
        put_identity(&mut head, identity);
        let place = place(&head[8..]);
        let mut rows = Vec::with_capacity(self.records.len() * INDEX_ROW);
        for ((page, ctx), (_, units)) in &self.records {
            let start = bytes.len();
            join(units, &mut bytes);
            let record = &bytes[start..];
            rows.extend(page.0.to_le_bytes());
            rows.extend(ctx.0.to_le_bytes());
            rows.extend((record.len() as u32).to_le_bytes());
            rows.extend(sum(place.wrapping_add(start as u64), record).to_le_bytes());
        }
        bytes.resize(bytes.len().next_multiple_of(ALIGN), 0);
        head.extend((bytes.len() as u64).to_le_bytes());
        head.extend((self.records.len() as u32).to_le_bytes());
        head.extend(u32::from(begins).to_le_bytes());
        bytes[..FIXED].copy_from_slice(&head);
        head.extend(&rows);
        bytes[FIXED..HEADER].copy_from_slice(&sum(0, &head).to_le_bytes());
        bytes[HEADER..first].copy_from_slice(&rows);
        Some(bytes)
    }
}

/// What the file had at the start.
///
/// The file only grows, and with it the index, by code that nobody runs any more too. Once that has no room in memory, a run
/// begins the file anew: with a batch that says so, and behind it what this run uses of the old.
pub struct Store {
    /// In the order of [`Record::order`]. One list, as a start of macOS to its desktop leaves over 100,000: a tree with a list for
    /// each page took several times as much.
    records: Vec<Record>,
    /// Where the records of a batch at 0 would count from for their sums.
    place: u64,
    /// It has all that the file has for this identity.
    whole: bool,
}

/// Where a record is.
struct Record {
    page: PageDigest,
    /// What it adds up to at its place.
    sum: [u8; 8],
    /// Of its batch, in [`ALIGN`]s, and the record's in the batch.
    batch: u32,
    start: u32,
    len: u32,
    ctx: Ctx,
}
const _: () = assert!(size_of::<Record>() == 32);

impl Record {
    fn key(&self) -> (PageDigest, Ctx) {
        (self.page, self.ctx)
    }

    /// Those of a page are together, the last in the file behind the others.
    fn order(&self) -> (PageDigest, Ctx, u32, u32) {
        (self.page, self.ctx, self.batch, self.start)
    }

    fn range(&self) -> Range<usize> {
        let start = self.batch as usize * ALIGN + self.start as usize;
        start..start + self.len as usize
    }
}

impl Store {
    /// Reads the indexes of the batches with this identity, as far as they fit in some `most` bytes. What comes after
    /// that counts as not in the file.
    #[must_use]
    pub fn open(file: &dyn File, identity: &Identity, most: usize) -> Store {
        let mut wanted = Vec::new();
        put_identity(&mut wanted, identity);
        let mut store = Store {
            records: Vec::new(),
            place: place(&wanted),
            whole: true,
        };
        let most = most / size_of::<Record>();
        let mut at = 0;
        while at < file.size() {
            let len = match Index::read(file, at) {
                Ok(index) => {
                    if index.identity == *wanted {
                        if index.begins {
                            store.whole = true;
                            store.records.clear();
                        }
                        store.whole = store.whole && store.add(at, &index, most).is_some();
                    }
                    index.len
                }
                Err(Short) => ALIGN,
            };
            at = at.saturating_add(len);
        }
        store.records.sort_unstable_by_key(Record::order);
        store
    }

    /// `None`: there was no room for all of them.
    fn add(&mut self, at: usize, index: &Index, most: usize) -> Option<()> {
        let batch = u32::try_from(at / ALIGN).ok()?;
        let mut start = u32::try_from(HEADER + size_of_val(&*index.rows)).ok()?;
        for row in &index.rows {
            let mut read = Reader(row);
            let fields = (read.array(), read.u32(), read.u32(), read.array());
            let (Ok(page), Ok(ctx), Ok(len), Ok(sum)) = fields else {
                return Some(());
            };
            if self.records.len() >= most {
                return None;
            }
            self.records.try_reserve(1).ok()?;
            self.records.push(Record {
                page: PageDigest(u64::from_le_bytes(page)),
                sum,
                batch,
                start,
                len,
                ctx: Ctx(ctx),
            });
            start = start.checked_add(len)?;
        }
        Some(())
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
        let key = (page, ctx);
        let from = self.records.partition_point(|record| record.key() < key);
        let its = &self.records[from..];
        let its = &its[..its.partition_point(|record| record.key() == key)];
        its.iter().filter_map(|record| {
            let range = record.range();
            // Before there is room made for it: the end may be missing.
            if range.end > file.size() {
                return None;
            }
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(range.len()).ok()?;
            bytes.resize(range.len(), 0);
            let had = file.read(range.start, &mut bytes);
            let place = self.place.wrapping_add(record.start.into());
            (had && sum(place, &bytes).to_le_bytes() == record.sum).then_some(bytes)
        })
    }
}

/// A whole batch's index.
struct Index {
    identity: [u8; IDENTITY],
    /// The whole batch's.
    len: usize,
    /// Nothing before it counts any more.
    begins: bool,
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
        let begins = read.u32()? != 0;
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
            begins,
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

/// A file that is here already.
#[cfg(test)]
pub(crate) struct Bytes<'a>(pub(crate) &'a [u8]);

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use alloc::sync::Arc;

    use unit::{
        EntryPoint, Exit, FlagsAt, Home, HostFlags, MapId, RegisterMap, Reloc, Row, Stub, Unit,
    };

    use crate::Key;
    use crate::image::STUBS;
    use crate::tests::{Bench, bench_of};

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
            enter: at % 2 == 0,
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
            used: core::iter::once(3..11).collect(),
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

    fn image(unit: &Unit) -> Image {
        Image::new(unit, &WORDS).unwrap()
    }

    fn batch(units: &[(PageDigest, Ctx, &Unit)]) -> Vec<u8> {
        let mut batch = Batch::default();
        assert!(
            units
                .iter()
                .all(|&(page, ctx, unit)| batch.add(page, ctx, &image(unit)))
        );
        let size = batch.size();
        let bytes = batch.bytes(&IDENTITY, false).unwrap();
        assert!(bytes.len() <= size && bytes.len().is_multiple_of(ALIGN));
        bytes
    }

    fn get(bytes: &[u8], page: PageDigest, ctx: Ctx) -> Vec<Unit> {
        found(&Bytes(bytes), page, ctx, &WORDS)
    }

    fn found(file: &dyn File, page: PageDigest, ctx: Ctx, words: &[u32]) -> Vec<Unit> {
        let unpacked = |record: Vec<u8>| {
            let record = Arc::new(record);
            let units = Image::all_of(&record).filter(|unit| unit.is_of(words));
            units.map(|unit| unit.unit()).collect::<Vec<_>>()
        };
        let store = Store::open(file, &IDENTITY, usize::MAX);
        let records = store.records(file, page, ctx);
        records.flat_map(unpacked).collect()
    }

    #[test]
    fn units_come_back_as_they_were_by_page_and_context() {
        let (a, b, c) = (full(-16), full(4 * i64::from(i32::MIN)), full(4));
        let mut bytes = batch(&[(TWO, Ctx(1), &a), (ONE, Ctx(0), &b), (ONE, Ctx(1), &c)]);
        bytes.extend(batch(&[(TWO, Ctx(0), &c), (ONE, Ctx(0), &c)]));
        assert_eq!(get(&bytes, ONE, Ctx(0)), [b, c.clone()]);
        assert_eq!(get(&bytes, TWO, Ctx(0)), [c]);
        assert_eq!(get(&bytes, TWO, Ctx(1)), [a]);
        assert_eq!(get(&bytes, ONE, Ctx(2)), []);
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
            batch.add(ONE, Ctx(0), &image(&full(8)));
            let mut mixed = batch.bytes(&other, false).unwrap();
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

    /// For its own identity, and if it is whole.
    #[test]
    fn a_batch_that_the_file_begins_anew_with_has_those_before_it_count_no_more() {
        let (a, b, c) = (full(0), full(4), full(8));
        let others = Identity {
            plan: 9,
            ..IDENTITY
        };
        let batch = |unit, identity: &Identity, begins| {
            let mut batch = Batch::default();
            assert!(batch.add(ONE, Ctx(0), &image(unit)));
            batch.bytes(identity, begins).unwrap()
        };
        let (old, new) = (batch(&a, &IDENTITY, false), batch(&b, &IDENTITY, true));
        let last = batch(&c, &IDENTITY, false);
        let with = |parts: &[&[u8]]| get(&parts.concat(), ONE, Ctx(0));
        assert_eq!(with(&[&old, &new, &last]), [b.clone(), c.clone()]);
        assert_eq!(
            with(&[&old, &batch(&b, &others, true), &last]),
            [a.clone(), c.clone()]
        );
        let mut torn = new.clone();
        torn[FIXED - 4] ^= 1;
        assert_eq!(with(&[&old, &torn, &last]), [a, c]);
        // What did not fit does behind it.
        let file = [&old[..], &old, &new, &last].concat();
        let store = |most| Store::open(&Bytes(&file), &IDENTITY, most);
        assert!(!store(40).is_whole());
        assert!(store(64).is_whole());
        assert!(!Store::open(&Bytes(&[&old[..], &old].concat()), &IDENTITY, 40).is_whole());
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
                assert!(batch.add(page, ctx, &image(unit)));
            }
            let plan = IDENTITY.plan + 1;
            batch.bytes(&Identity { plan, ..IDENTITY }, false).unwrap()
        };
        let len = |unit| {
            let mut bytes = Vec::new();
            join(&[image(unit)], &mut bytes);
            bytes.len()
        };
        assert_eq!(len(&a), len(&b));
        let len = len(&a);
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
        assert!(Image::new(&unit, &WORDS[..10]).is_err());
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

    /// Places what may be wrong but for its sums, and asks for all that is kept about it.
    fn use_it(b: &Bench, unit: &Image) {
        let key = Key {
            frame: b.cache.tally().units,
            va_page: 0,
            ctx: Ctx(0),
        };
        let since = b.cache.now();
        let Ok((_, at)) = b.cache.place(key, since, None, unit, &b.at) else {
            return;
        };
        for host in at..at + unit.view().code.len() as u64 {
            // SAFETY: nobody else uses the cache.
            if let Some(origin) = unsafe { b.cache.origin(host) } {
                // SAFETY: the same.
                let _ = unsafe { b.cache.behind(&origin) };
            }
        }
        b.cache.compare(key.frame, since, &WORDS);
    }

    #[test]
    fn no_contents_make_the_reader_fail_otherwise_than_by_finding_nothing() {
        let mut batch = Batch::default();
        batch.add(ONE, Ctx(0), &image(&full(0)));
        let used = HEADER + INDEX_ROW + batch.len;
        let bytes = batch.bytes(&IDENTITY, false).unwrap();
        let b = bench_of(1 << 22);
        for at in 0..used {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut changed = bytes.clone();
                changed[at] = value;
                seal(&mut changed);
                let file = Bytes(&changed);
                let store = Store::open(&file, &IDENTITY, usize::MAX);
                for record in store.records(&file, ONE, Ctx(0)) {
                    for unit in Image::all_of(&Arc::new(record)) {
                        use_it(&b, &unit);
                    }
                }
            }
        }
    }
}
