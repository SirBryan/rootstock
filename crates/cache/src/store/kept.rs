//! The translation file while a machine runs: what it had at the start, and what is translated now, on
//! its way there.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::array::from_fn;
use core::cmp::Reverse;
use core::mem::{replace, take};

use unit::{Ctx, Unit};

use super::{Batch, Digest, File, Identity, Packed, Store, pack, units, unpack, uses};
use crate::lock::Lock;
use crate::side::block;

/// Where batches go.
pub trait Sink: File {
    /// Whether the batch before is written, or given up, so that the next one may come.
    fn ready(&self) -> bool;

    /// Appends a batch, at the next multiple of [`super::ALIGN`]. Whether that worked, nobody asks.
    fn append(&self, batch: Vec<u8>);

    /// Whether there is memory to spare. If not, nothing stays at hand and nothing new goes to the file.
    fn room(&self) -> bool {
        true
    }
}

/// A batch is handed over once it has this many bytes. It is what a crash can cost. With what one more record
/// adds it stays below a power of two, as the monitor's heap has only such blocks.
const BATCH: usize = 7 << 17;
/// Units for one word of a page, each made from other words. The digest does not tell them apart if the ARM
/// system had written to the page and code of it ran before the `IC`.
const FOR_A_WORD: usize = 4;

/// The most bytes of memory for each thing that is kept, as blocks of the monitor's heap.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    /// Units at hand. The page that was asked for longest ago goes first. One page takes half of it at most.
    pub at_hand: usize,
    /// Units that wait for the batch before them to be written. What comes then is not kept. 0 if nothing is ever to go to
    /// the file.
    pub waiting: usize,
    /// Which units this run has added to the file. One that is forgotten, and made again after it is no longer at hand, is
    /// added again.
    pub added: usize,
    /// Which pages the file had at the start. The rest count as not in it, and it gets nothing more: they would be added
    /// at every start.
    pub index: usize,
}

impl Room {
    /// Shares of `bytes`.
    #[must_use]
    pub const fn of(bytes: usize) -> Room {
        Room {
            at_hand: bytes / 2,
            waiting: bytes / 8,
            added: bytes / 4,
            index: bytes / 8,
        }
    }
}

/// Units of an earlier start, and the new ones for the next. All vCPUs share one.
pub struct Kept<'a> {
    file: &'a dyn Sink,
    identity: Identity,
    store: Store,
    /// [`Room::at_hand`].
    at_hand: usize,
    new: Lock<New>,
}

/// What came of the units that were asked for, since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Those that were here, made in an earlier run or in this one.
    pub found: u64,
    /// Those that were not, and were made.
    pub made: u64,
    /// Of the latter, those that this run had before: they had to go, or another vCPU made them just then.
    pub again: u64,
    /// Of `made`, those that did not go to the file: too many waited, there was no memory for them, or there
    /// were enough for the word, or the file has more of the page than may be at hand.
    pub lost: u64,
    /// How often a page was read from the file.
    pub pages: u64,
    /// How often it was forgotten what this run had added to the file for a page, as that was too much for all.
    pub forgotten: u64,
    /// The bytes that the units at hand take, and those that say what this run has added: no more than these.
    pub at_hand: u64,
    pub added: u64,
}

struct New {
    batch: Batch,
    /// For the units that this run has added to the file: the words they can be entered at, and what they were made from,
    /// sorted. One that is made again would go to the file each time. What the file had at the start is not here, as a
    /// page that is asked for again is read again.
    added: Halves<Made>,
    /// A vCPU is handing a batch over.
    leaving: bool,
    /// The units read from the file, and those made in this run.
    at_hand: Halves<Place>,
    /// Pages of which the file has more than may be at hand. It gets nothing more for them: what is not at hand would be
    /// added again at every start.
    partly: BTreeSet<Page>,
    most_waiting: usize,
    tally: Tally,
}

type Page = (Digest, Ctx);
type Half<T> = BTreeMap<Page, Vec<T>>;

/// Lists for pages: of those asked for lately, and before that. When the first half is full, the other goes, and it becomes
/// the other.
struct Halves<T> {
    of: [Half<T>; 2],
    /// The bytes that the first half takes, and those that the other took when it was the first.
    bytes: usize,
    before: usize,
    /// How many both may take.
    most: usize,
    /// The pages that have gone as there was too much.
    gone: u64,
}

/// What a page takes in a tree, whose nodes may be half empty.
const NODE: usize = 128;

impl<T> Halves<T> {
    const fn new(most: usize) -> Halves<T> {
        Halves {
            of: [BTreeMap::new(), BTreeMap::new()],
            bytes: 0,
            before: 0,
            most,
            gone: 0,
        }
    }

    /// The list of a page, which it now has been asked for lately. What had to go is put in `gone`, for the caller to drop
    /// when it no longer has the lock. `size` tells the bytes of a list; if it can't, that goes, and so does one that is
    /// too large for a half by itself.
    fn get(
        &mut self,
        page: &Page,
        size: impl Fn(&[T]) -> Option<usize>,
        gone: &mut Vec<Half<T>>,
    ) -> Option<&mut Vec<T>> {
        if let Some((page, list)) = self.of[1].remove_entry(page) {
            let size = size(&list)?;
            if size > self.most / 2 {
                self.gone += 1;
                gone.push(BTreeMap::from([(page, list)]));
                return None;
            }
            self.grow(size, gone);
            self.of[0].insert(page, list);
        }
        self.of[0].get_mut(page)
    }

    /// Makes room for that many bytes more in the first half.
    fn grow(&mut self, bytes: usize, gone: &mut Vec<Half<T>>) {
        self.bytes += bytes;
        if self.bytes > self.most / 2 {
            self.before = self.bytes - bytes;
            self.bytes = bytes;
            let [lately, before] = &mut self.of;
            self.gone += before.len() as u64;
            gone.push(replace(before, take(lately)));
        }
    }

    /// Has all go.
    fn clear(&mut self, gone: &mut Vec<Half<T>>) {
        (self.bytes, self.before) = (0, 0);
        gone.extend(self.of.each_mut().map(take));
    }
}

/// A word of an entry, and the number for the words a unit was made from.
type Made = (u16, u32);

/// Where a unit is. A page's are sorted by the word, with a place for each entry, and those for one word have
/// the newest first: it was made because the others did not do.
#[derive(Clone)]
struct Place {
    made: Made,
    at: u32,
    record: Arc<Vec<u8>>,
}

/// Those for one word.
type Found = [Option<Place>; FOR_A_WORD];

impl New {
    /// The places of a page. None: the file is to be read for it first.
    fn places(&mut self, page: &Page, gone: &mut Vec<Half<Place>>) -> Option<&mut Vec<Place>> {
        self.at_hand.get(page, taken, gone)
    }

    fn find(&mut self, page: &Page, word: u16, gone: &mut Vec<Half<Place>>) -> Option<Found> {
        let places = self.places(page, gone)?;
        let mut places = places[places.partition_point(|place| place.made.0 < word)..].iter();
        Some(from_fn(|_| {
            places.next().filter(|place| place.made.0 == word).cloned()
        }))
    }

    /// Notes that these entries of a page go to the file. False, if it is not to have the first: there are enough for its
    /// word, or there is no memory to note it.
    fn note(&mut self, page: &Page, entries: &[Made], gone: &mut Vec<Half<Made>>) -> bool {
        let Some((&first, others)) = entries.split_first() else {
            return false;
        };
        // Up to twice as much, as the list doubles. Room comes first, as that may move the page to the other half.
        self.added.grow(NODE + 2 * size_of_val(entries), gone);
        if self.added.get(page, noted_size, gone).is_none() {
            self.added.of[0].insert(*page, Vec::new());
        }
        let Some(list) = self.added.of[0].get_mut(page) else {
            return false;
        };
        let noted = insert(list, first);
        if noted {
            for &made in others {
                insert(list, made);
            }
        }
        noted
    }
}

impl<'a> Kept<'a> {
    /// Reads the file's indexes.
    #[must_use]
    pub fn open(file: &'a dyn Sink, identity: Identity, room: Room) -> Kept<'a> {
        let store = Store::open(file, &identity, room.index);
        let most_waiting = if store.is_whole() { room.waiting } else { 0 };
        Kept {
            file,
            store,
            identity,
            at_hand: room.at_hand,
            new: Lock::new(New {
                batch: Batch::default(),
                added: Halves::new(room.added),
                leaving: false,
                at_hand: Halves::new(room.at_hand),
                partly: BTreeSet::new(),
                most_waiting,
                tally: Tally::default(),
            }),
        }
    }

    /// What came of it so far.
    #[must_use]
    pub fn tally(&self) -> Tally {
        let new = self.new.lock();
        Tally {
            forgotten: new.added.gone,
            at_hand: (new.at_hand.bytes + new.at_hand.before) as u64,
            added: (new.added.bytes + new.added.before) as u64,
            ..new.tally
        }
    }

    /// What a page is looked up by.
    #[must_use]
    pub fn digest(&self, words: &[u32]) -> Digest {
        let mut bytes = vec![0; size_of_val(words)];
        for (to, word) in bytes.as_chunks_mut().0.iter_mut().zip(words) {
            *to = word.to_le_bytes();
        }
        self.file.digest(&bytes)
    }

    /// A unit with an entry at `word` of this page, made from these very words of it, in this run or in
    /// an earlier one.
    pub fn unit(&self, page: Digest, ctx: Ctx, word: u32, words: &[u32]) -> Option<Unit> {
        let (key, short) = ((page, ctx), u16::try_from(word).ok()?);
        let mut gone = Vec::new();
        let mut found = self.new.lock().find(&key, short, &mut gone);
        if found.is_none() {
            self.read(key);
            found = self.new.lock().find(&key, short, &mut gone);
        }
        let mut units = found?.into_iter().flatten();
        let unit = units.find_map(|Place { at, record, .. }| {
            let unit = unpack(&record, at as usize, words)?;
            let enters = unit.entries.iter().any(|entry| entry.word == word);
            enters.then_some(unit)
        })?;
        self.new.lock().tally.found += 1;
        Some(unit)
    }

    /// Whether there is memory for what is allocated for a moment. If not, the units at hand go first, which can be
    /// had again: ask before something is made, as it can't be refused then.
    #[must_use]
    pub fn has_room(&self) -> bool {
        self.file.room() || {
            let mut gone = Vec::new();
            self.new.lock().at_hand.clear(&mut gone);
            drop(gone);
            self.file.room()
        }
    }

    /// Has the units of a page at hand that the file has: none, if there is no memory for them, and the newest, if there
    /// are too many.
    fn read(&self, key: (Digest, Ctx)) {
        let mut gone = Vec::new();
        let places = self.places(&key);
        let counted = places.and_then(|(places, all)| Some((taken(&places)?, places, all)));
        let (bytes, mut places, all) = match counted {
            Some((bytes, ..)) if bytes > self.at_hand / 2 => (0, Vec::new(), false),
            counted => counted.unwrap_or((0, Vec::new(), true)),
        };
        let mut new = self.new.lock();
        // What this run has added although the file had it is there since `outdate`, and the file's is of no use.
        for added in new.added.of.iter().filter_map(|half| half.get(&key)) {
            places.retain(|place| added.binary_search(&place.made).is_err());
        }
        // Another vCPU may have done the same, and added to it.
        if new.places(&key, &mut gone).is_none() {
            if !all {
                new.partly.insert(key);
            }
            new.at_hand.grow(bytes, &mut gone);
            new.tally.pages += u64::from(!places.is_empty());
            new.at_hand.of[0].insert(key, places);
        }
        drop(new);
    }

    /// Where the units of a page are that the file has, and whether that is all of them. `None`: there is no memory for
    /// them. A page may have tens of thousands of entries, so a list of them is no small one.
    fn places(&self, key: &(Digest, Ctx)) -> Option<(Vec<Place>, bool)> {
        let (mut records, mut found) = (Vec::new(), Vec::new());
        let (mut bytes, mut all) = (0, true);
        // The last in the file is the newest.
        for record in self.store.records(self.file, &key.0, key.1).rev() {
            // Half of what a page may take, as there are lists too, and this run has units of its own.
            bytes += block(record.as_slice());
            if !records.is_empty() && bytes > self.at_hand / 4 {
                all = false;
                break;
            }
            for unit in units(&record) {
                found.try_reserve(unit.entries.len()).ok()?;
                found.extend(made(&unit).map(|made| (made, records.len() as u32, unit.at as u32)));
            }
            records.push(Arc::new(record));
        }
        found.sort_unstable_by_key(|&((word, _), record, at)| (word, record, Reverse(at)));
        let mut kept = 0;
        for n in 0..found.len() {
            let (made, ..) = found[n];
            let word = |other: &&(Made, u32, u32)| other.0.0 == made.0;
            let mut newer = found[..kept].iter().rev().take_while(word);
            if newer.clone().count() < FOR_A_WORD && newer.all(|newer| newer.0 != made) {
                found[kept] = found[n];
                kept += 1;
            }
        }
        let mut places = Vec::new();
        places.try_reserve_exact(kept).ok()?;
        places.extend(found[..kept].iter().map(|&(made, record, at)| Place {
            made,
            at,
            record: records[record as usize].clone(),
        }));
        Some((places, all))
    }

    /// Keeps a unit that was asked for at `word` of a page: at hand, and for the file if that has none
    /// for it yet.
    pub fn add(&self, page: Digest, ctx: Ctx, word: u32, unit: &Unit, words: &[u32]) {
        let (Ok(word), Some(bytes)) = (u16::try_from(word), pack(unit, words)) else {
            return;
        };
        let Some(packed) = units(&bytes).next() else {
            return;
        };
        // The asked for one first: where there are too many, it is the one that counts.
        let (first, mut entries) = (
            (word, packed.made_from),
            Vec::with_capacity(packed.entries.len()),
        );
        entries.push(first);
        entries.extend(made(&packed).filter(|made| *made != first));
        // `bytes` has room to grow, which would stay.
        let mut exact = Vec::new();
        let room = exact.try_reserve_exact(bytes.len()).is_ok() && self.file.room();
        if room {
            exact.extend(&bytes);
        }
        let record = Arc::new(exact);
        let key = (page, ctx);
        let (mut gone, mut forgotten) = (Vec::new(), Vec::new());
        {
            let mut new = self.new.lock();
            let new = &mut *new;
            new.tally.made += 1;
            if !room {
                new.at_hand.clear(&mut gone);
                new.tally.lost += 1;
                return;
            }
            // What is at hand is what the file had, and what this run has added since, but for what was lost.
            let (mut known, mut enough) = (false, false);
            // If the page had to go, the file comes first again.
            if new.places(&key, &mut gone).is_some() {
                let places = entries.len() * size_of::<Place>();
                new.at_hand
                    .grow(block(record.as_slice()) + 2 * places, &mut gone);
            }
            if let Some(places) = new.places(&key, &mut gone) {
                let its = places.iter().filter(|place| place.made.0 == word);
                (known, enough) = (
                    its.clone().any(|place| place.made == first),
                    its.count() >= FOR_A_WORD,
                );
                for &made in &entries {
                    let record = record.clone();
                    put_first(
                        places,
                        Place {
                            made,
                            at: 0,
                            record,
                        },
                    );
                }
            }
            if new.most_waiting == 0 {
                return;
            }
            let added = new.added.get(&key, noted_size, &mut forgotten);
            if known || added.is_some_and(|added| added.binary_search(&first).is_ok()) {
                new.tally.again += 1;
                return;
            }
            let kept = !enough
                && !new.partly.contains(&key)
                && new.batch.size() < new.most_waiting
                && new.note(&key, &entries, &mut forgotten)
                && new.batch.add_packed(page, ctx, &record);
            if !kept {
                new.tally.lost += 1;
                return;
            }
        }
        self.hand_over(BATCH);
    }

    /// Forgets the units made from this word of a page, among others: others are to be made, which the file
    /// gets too. The next start then takes these.
    pub fn outdate(&self, page: Digest, ctx: Ctx, word: u32) {
        let key = (page, ctx);
        let mut gone = Vec::new();
        let read = self.new.lock().places(&key, &mut gone).is_some();
        if !read {
            self.read(key);
        }
        let mut new = self.new.lock();
        let New { at_hand, added, .. } = &mut *new;
        let Some(places) = at_hand.of[0].get_mut(&key) else {
            return;
        };
        let old = |place: &mut Place| uses(&place.record, place.at as usize, word);
        let old: Vec<Place> = places.extract_if(.., old).collect();
        for added in added.of.iter_mut().filter_map(|half| half.get_mut(&key)) {
            added.retain(|made| old.iter().all(|place| place.made != *made));
        }
        drop(new);
        drop(old);
    }

    /// Hands over what is there, as a machine that ends does. False: the batch before is not written
    /// yet, so ask again.
    pub fn save(&self) -> bool {
        while self.hand_over(0) {}
        self.new.lock().batch.is_empty()
    }

    /// Hands a batch over if there are `least` bytes and the one before is done with. Whether it did.
    fn hand_over(&self, least: usize) -> bool {
        let batch = {
            let mut new = self.new.lock();
            let due = !new.batch.is_empty() && new.batch.size() >= least;
            if !due || new.leaving || !self.file.ready() {
                return false;
            }
            new.leaving = true;
            new.batch.split(BATCH)
        };
        // The digests take long, so others have the lock meanwhile.
        if let Some(bytes) = batch.bytes(&self.identity, |bytes| self.file.digest(bytes)) {
            self.file.append(bytes);
        }
        self.new.lock().leaving = false;
        true
    }
}

/// What a unit can be found by.
fn made(unit: &Packed) -> impl Iterator<Item = Made> {
    let words = unit.entries.iter();
    let words = words.filter_map(|&word| u16::try_from(word).ok());
    words.map(|word| (word, unit.made_from))
}

/// The bytes that a page's units take at hand: the records that they are in, and their places. `None`: there is no memory to tell.
fn taken(places: &[Place]) -> Option<usize> {
    let mut records = Vec::new();
    records.try_reserve_exact(places.len()).ok()?;
    records.extend(places.iter().map(|place| &place.record));
    records.sort_unstable_by_key(|record| Arc::as_ptr(record).addr());
    records.dedup_by(|a, b| Arc::ptr_eq(a, b));
    let records: usize = records.iter().map(|record| block(record.as_slice())).sum();
    Some(NODE + records + block(places))
}

/// The bytes that a page's entries take which this run has added.
fn noted_size(list: &[Made]) -> Option<usize> {
    Some(NODE + 2 * block(list))
}

/// Puts one at its place. False: it is there, there are enough for its word, or there is no memory for it.
fn insert(had: &mut Vec<Made>, made: Made) -> bool {
    let Err(at) = had.binary_search(&made) else {
        return false;
    };
    let first = had.partition_point(|had| had.0 < made.0);
    let last = had.partition_point(|had| had.0 <= made.0);
    let room = last - first < FOR_A_WORD && had.try_reserve(1).is_ok();
    if room {
        had.insert(at, made);
    }
    room
}

/// Puts a place before the others for its word, unless there are enough, it is there, or there is no memory for it.
fn put_first(places: &mut Vec<Place>, place: Place) {
    let word = place.made.0;
    let first = places.partition_point(|place| place.made.0 < word);
    let last = places.partition_point(|place| place.made.0 <= word);
    let others = &places[first..last];
    let new = others.len() < FOR_A_WORD && others.iter().all(|other| other.made != place.made);
    if new && places.try_reserve(1).is_ok() {
        places.insert(first, place);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::vec;

    use super::super::tests::{IDENTITY, WORDS, digest, full};
    use super::super::{ALIGN, Bytes};
    use super::*;

    /// A file in memory. What is appended shows at the next start.
    #[derive(Default)]
    struct Disk {
        start: Vec<u8>,
        added: Mutex<Vec<Vec<u8>>>,
        busy: AtomicBool,
        no_room: AtomicBool,
    }

    impl File for Disk {
        fn size(&self) -> usize {
            self.start.len()
        }
        fn read(&self, at: usize, to: &mut [u8]) -> bool {
            Bytes(&self.start).read(at, to)
        }
        fn digest(&self, bytes: &[u8]) -> Digest {
            digest(bytes)
        }
    }

    impl Sink for Disk {
        fn ready(&self) -> bool {
            !self.busy.load(Ordering::Relaxed)
        }
        fn append(&self, batch: Vec<u8>) {
            self.added.lock().unwrap().push(batch);
        }
        fn room(&self) -> bool {
            !self.no_room.load(Ordering::Relaxed)
        }
    }

    impl Disk {
        fn restarted(self) -> Disk {
            let mut start = self.start;
            start.extend(self.added.into_inner().unwrap().concat());
            Disk {
                start,
                ..Disk::default()
            }
        }
    }

    fn units_of(disk: &Disk) -> usize {
        let store = Store::open(disk, &IDENTITY, usize::MAX);
        let records = store.records.keys().flat_map(|(page, ctx)| {
            let records = store.records(disk, page, *ctx);
            records.map(|record| units(&record).count())
        });
        records.sum()
    }

    const PAGE: Digest = [1; 32];
    const AT_HAND: usize = 12 * BATCH;
    const WAITING: usize = 4 * BATCH;
    const ROOM: Room = Room {
        at_hand: AT_HAND,
        waiting: WAITING,
        added: AT_HAND,
        index: AT_HAND,
    };

    #[test]
    fn what_one_run_adds_the_next_one_finds() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        let mut other = full(4);
        other.entries.retain_mut(|entry| {
            entry.word += 1;
            entry.word == 10
        });
        kept.add(PAGE, Ctx(0), 10, &other, &WORDS);
        for word in [3, 9, 10] {
            kept.add(PAGE, Ctx(0), word, &full(8), &WORDS);
        }
        assert!(kept.save() && kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let unit = |word, words: &[u32]| kept.unit(PAGE, Ctx(0), word, words);
        assert_eq!(unit(3, &WORDS), Some(full(0)));
        assert_eq!(unit(9, &WORDS), Some(full(0)), "another entry of it");
        assert_eq!(unit(10, &WORDS), Some(other));
        assert_eq!(unit(4, &WORDS), None, "it has no entry there");
        assert_eq!(kept.unit(PAGE, Ctx(1), 3, &WORDS), None);
        let mut words = WORDS;
        words[5] += 1;
        assert_eq!(unit(3, &words), None);
        for word in [3, 9, 10] {
            kept.add(PAGE, Ctx(0), word, &full(8), &WORDS);
        }
        assert!(kept.save() && disk.added.lock().unwrap().is_empty());
    }

    #[test]
    fn a_unit_is_found_in_the_run_that_made_it() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let unit = |word, words: &[u32]| kept.unit(PAGE, Ctx(0), word, words);
        assert_eq!(unit(3, &WORDS), None);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        for _ in 0..2 {
            assert_eq!(unit(3, &WORDS), Some(full(0)));
            assert_eq!(unit(9, &WORDS), Some(full(0)), "another entry of it");
            assert!(kept.save());
        }
    }

    /// As it is where a page was written to and its digest is from before.
    #[test]
    fn units_of_one_digest_made_from_other_words_are_all_kept_up_to_a_few() {
        let mut disk = Disk::default();
        let with = |n: u32| {
            let mut words = WORDS;
            words[5] += n;
            words
        };
        for run in 0..3 {
            let kept = Kept::open(&disk, IDENTITY, ROOM);
            for n in 0..8 {
                let (words, few) = (with(n), n < FOR_A_WORD as u32);
                let found = kept.unit(PAGE, Ctx(0), 3, &words);
                assert_eq!(found.is_some(), run > 0 && few, "{n} in run {run}");
                if found.is_none() {
                    kept.add(PAGE, Ctx(0), 3, &full(i64::from(n) * 4), &words);
                }
                let found = kept.unit(PAGE, Ctx(0), 9, &words);
                assert_eq!(found, few.then(|| full(i64::from(n) * 4)));
            }
            assert!(kept.save());
            drop(kept);
            assert_eq!(disk.added.lock().unwrap().len(), usize::from(run == 0));
            disk = disk.restarted();
        }
    }

    /// As where an access of theirs turned out to be done by hand each time.
    #[test]
    fn units_that_are_outdated_give_way_to_newer_ones_also_at_the_next_start() {
        let mut disk = Disk::default();
        // They use words 3 to 10, and are entered at 3 and 9. One has used another word too.
        let (first, mut last) = (full(0), full(4 * 9));
        last.used.push(12..13);
        for run in 0..3 {
            let kept = Kept::open(&disk, IDENTITY, ROOM);
            let find = |word| kept.unit(PAGE, Ctx(0), word, &WORDS);
            if run == 0 {
                assert_eq!(find(3), None);
                kept.add(PAGE, Ctx(0), 3, &first, &WORDS);
                for word in [2, 11, 12] {
                    kept.outdate(PAGE, Ctx(0), word);
                    assert_eq!(find(3), Some(first.clone()), "not made from {word}");
                }
                for n in 1..9 {
                    kept.outdate(PAGE, Ctx(0), 4);
                    assert_eq!((find(3), find(9)), (None, None));
                    let next = if n == 8 { last.clone() } else { full(n * 4) };
                    kept.add(PAGE, Ctx(0), 3, &next, &WORDS);
                    assert_eq!(find(9), Some(next));
                }
            }
            assert_eq!(find(3), Some(last.clone()), "in run {run}");
            kept.add(PAGE, Ctx(0), 3, &last, &WORDS);
            assert!(kept.save());
            drop(kept);
            assert_eq!(disk.added.lock().unwrap().len(), usize::from(run == 0));
            disk = disk.restarted();
        }
        // What an earlier start has made is outdated as well.
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.outdate(PAGE, Ctx(0), 4);
        assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), None);
    }

    #[test]
    fn what_is_at_hand_is_bounded_and_what_is_asked_for_again_stays() {
        let bounded = |kept: &Kept<'_>| {
            let new = kept.new.lock();
            let bytes = |half: &Half<Place>| -> usize {
                let places = half.values().filter_map(|places| places.first());
                places.map(|place| place.record.len()).sum()
            };
            let [lately, before] = new.at_hand.of.each_ref().map(bytes);
            let counted = new.at_hand.bytes;
            assert!(lately <= counted && counted <= AT_HAND / 2, "{lately}");
            assert!(before <= AT_HAND / 2, "{before}");
        };
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        let mut large = full(4);
        large.code.resize(BATCH, 0x90);
        for page in 2..40 {
            kept.add([page; 32], Ctx(0), 3, &large, &WORDS);
        }
        assert!(kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        for page in 2..40 {
            assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), Some(full(0)));
            assert!(kept.unit([page; 32], Ctx(0), 3, &WORDS).is_some());
            bounded(&kept);
        }
        assert_eq!(kept.tally().pages, 39);
        // What had to go is read again, and what comes back from the half before counts as well.
        for page in (2..40).chain(30..40).chain(28..38) {
            assert!(kept.unit([page; 32], Ctx(0), 3, &WORDS).is_some());
            bounded(&kept);
        }
        assert!(kept.tally().pages >= 39 + 38);
    }

    /// However many units a page has, they stay within their room, and the file doesn't grow at each start.
    #[test]
    fn a_page_with_more_units_than_may_be_at_hand_has_the_newest_there() {
        // Four units of 32 KiB in a half, as each takes a block of 64, and two of those that the file has.
        let room = Room {
            at_hand: 128 * ALIGN,
            ..ROOM
        };
        let (mut disk, mut size) = (Disk::default(), None);
        // Each in a record of its own, or all in one, which is too large then.
        for (alone, start) in [true, false]
            .into_iter()
            .flat_map(|alone| (0..4).map(move |n| (alone, n)))
        {
            if start == 0 {
                (disk, size) = (Disk::default(), None);
            }
            let kept = Kept::open(&disk, IDENTITY, room);
            for word in 3..11 {
                let mut unit = full(0);
                unit.entries.truncate(1);
                unit.entries[0].word = word;
                unit.code.resize(8 * ALIGN, 0x90);
                let had = kept.unit(PAGE, Ctx(0), word, &WORDS);
                let has = alone && start > 0 && word >= 9;
                assert_eq!(had.is_some(), has, "{alone}, {start}, {word}");
                if had.is_none() {
                    kept.add(PAGE, Ctx(0), word, &unit, &WORDS);
                }
                assert!(!alone || kept.save());
                let new = kept.new.lock();
                for half in &new.at_hand.of {
                    let taken: usize = half.values().filter_map(|places| taken(places)).sum();
                    assert!(taken <= room.at_hand / 2 + 17 * ALIGN, "{taken}");
                }
            }
            assert!(kept.save());
            disk = disk.restarted();
            assert_eq!(*size.get_or_insert(disk.size()), disk.size());
        }
    }

    #[test]
    fn the_tally_tells_what_was_made_again_and_what_was_lost() {
        let disk = Disk::default();
        // A page has to go when two others came after it.
        let room = Room {
            at_hand: 6 * ALIGN,
            waiting: 2 * ALIGN,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        let mut unit = full(0);
        unit.code.resize(2 * ALIGN, 0x90);
        for page in [1, 2, 3, 1, 2, 3] {
            assert_eq!(kept.unit([page; 32], Ctx(0), 3, &WORDS), None);
            kept.add([page; 32], Ctx(0), 3, &unit, &WORDS);
            assert!(kept.save());
        }
        disk.busy.store(true, Ordering::Relaxed);
        for page in [4, 5] {
            kept.add([page; 32], Ctx(0), 3, &unit, &WORDS);
        }
        let tally = kept.tally();
        assert_eq!((tally.found, tally.made), (0, 8));
        assert_eq!((tally.again, tally.lost), (3, 1));
    }

    #[test]
    fn nothing_is_handed_over_while_the_batch_before_is_written() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        disk.busy.store(true, Ordering::Relaxed);
        let mut large = full(0);
        large.code.resize(BATCH / 2, 0x90);
        for page in 0..40 {
            kept.add([page; 32], Ctx(0), 3, &large, &WORDS);
        }
        assert!(!kept.save());
        assert!(kept.new.lock().batch.size() < WAITING + BATCH);
        disk.busy.store(false, Ordering::Relaxed);
        assert!(kept.save());
        // In parts, none of which needs much memory at once.
        for part in &*disk.added.lock().unwrap() {
            assert!(part.len() < 2 * BATCH && part.len().is_multiple_of(ALIGN));
        }
        assert_eq!(units_of(&disk.restarted()), WAITING / (BATCH / 2));
    }

    /// The page does not go back to the old unit whenever it is read again, and the new one is in the file once.
    #[test]
    fn a_unit_of_the_file_that_was_outdated_and_made_anew_is_not_served_again() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let room = Room {
            at_hand: ALIGN,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        let find = || kept.unit(PAGE, Ctx(0), 3, &WORDS);
        assert_eq!(find(), Some(full(0)));
        kept.outdate(PAGE, Ctx(0), 4);
        for turn in 0..3 {
            assert_eq!(find(), None, "in turn {turn}");
            kept.add(PAGE, Ctx(0), 3, &full(4), &WORDS);
            assert_eq!(find(), Some(full(4)));
            // Others take its place at hand.
            for page in 2..20 {
                assert_eq!(kept.unit([page; 32], Ctx(0), 3, &WORDS), None);
                kept.add([page; 32], Ctx(0), 3, &full(turn * 4), &WORDS);
            }
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), Some(full(4)));
        assert_eq!(units_of(&disk), 2 + 18);
    }

    /// What this run has added is forgotten once it is too much, and is added again if it is made again. The next start
    /// takes one of them.
    #[test]
    fn a_unit_that_was_forgotten_and_made_again_is_in_the_file_twice_and_found_once() {
        const PAGES: u8 = 200;
        let disk = Disk::default();
        // Nothing stays at hand for long, so what is made again is told by what was added alone.
        let room = Room {
            at_hand: ALIGN,
            added: 80 * NODE,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        let make = |page: u8| {
            assert_eq!(kept.unit([page; 32], Ctx(0), 3, &WORDS), None);
            kept.add([page; 32], Ctx(0), 3, &full(0), &WORDS);
        };
        (0..20).for_each(make);
        make(0);
        assert_eq!((kept.tally().again, kept.tally().forgotten), (1, 0));
        (20..PAGES).for_each(make);
        make(0);
        let tally = kept.tally();
        assert!(tally.forgotten > 0);
        assert_eq!(
            tally.again, 1,
            "it was forgotten that page 0 had been added"
        );
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        assert_eq!(units_of(&disk), usize::from(PAGES) + 1);
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        assert_eq!(kept.unit([0; 32], Ctx(0), 3, &WORDS), Some(full(0)));
        assert_eq!(
            kept.new.lock().at_hand.of[0][&([0; 32], Ctx(0))].len(),
            2,
            "its two entries, once"
        );
    }

    /// A page's list of what was added stays one list when it moves from one half to the other.
    #[test]
    fn what_was_added_for_a_page_is_known_while_the_halves_change() {
        let disk = Disk::default();
        let room = Room {
            at_hand: ALIGN,
            added: 40 * NODE,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        for page in 1..100 {
            for _ in 0..2 {
                // The first page is asked for all the time.
                for page in [0, page] {
                    kept.add([page; 32], Ctx(0), 3, &full(0), &WORDS);
                }
            }
        }
        let tally = kept.tally();
        assert!(tally.forgotten > 0);
        assert_eq!((tally.made, tally.again), (4 * 99, 4 * 99 - 100));
    }

    /// Nothing more is written then, or the pages that did not fit would be added at every start.
    #[test]
    fn a_file_with_more_pages_than_the_index_has_room_for_serves_what_fits_and_gets_nothing_more() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        for page in 0..100 {
            kept.add([page; 32], Ctx(0), 3, &full(0), &WORDS);
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let kept = Kept::open(
            &disk,
            IDENTITY,
            Room {
                index: 4096,
                ..ROOM
            },
        );
        let found = (0..100).filter(|&page| kept.unit([page; 32], Ctx(0), 3, &WORDS).is_some());
        let found = found.count();
        assert!((10..50).contains(&found), "{found}");
        assert_eq!(kept.unit([200; 32], Ctx(0), 3, &WORDS), None);
        kept.add([200; 32], Ctx(0), 3, &full(0), &WORDS);
        assert!(kept.save() && disk.added.lock().unwrap().is_empty());
        assert!(kept.unit([200; 32], Ctx(0), 3, &WORDS).is_some());
    }

    #[test]
    fn a_batch_has_so_few_pages_that_its_index_is_less_than_64_kib() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let page = |n: u32| -> Digest { from_fn(|at| n.to_le_bytes()[at % 4]) };
        for n in 0..3000 {
            kept.add(page(n), Ctx(0), 3, &full(0), &WORDS);
        }
        while !kept.save() {}
        let batches = disk.added.lock().unwrap().len();
        assert_eq!(batches, 3000_usize.div_ceil(super::super::MOST_PAGES));
        const {
            assert!(
                super::super::HEADER + super::super::MOST_PAGES * super::super::INDEX_ROW
                    < 64 << 10
            )
        };
        assert_eq!(units_of(&disk.restarted()), 3000);
    }

    #[test]
    fn units_are_at_hand_without_a_file_too() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, Room { waiting: 0, ..ROOM });
        assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), None);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert_eq!(kept.unit(PAGE, Ctx(0), 9, &WORDS), Some(full(0)));
        assert!(kept.save() && disk.added.lock().unwrap().is_empty());
    }

    #[test]
    fn without_memory_to_spare_nothing_new_is_kept_and_the_file_still_serves() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert!(kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        disk.no_room.store(true, Ordering::Relaxed);
        for page in 1..10 {
            let unit = kept.unit([page; 32], Ctx(0), 3, &WORDS);
            assert_eq!(unit, (page == 1).then(|| full(0)));
            kept.add([page; 32], Ctx(0), 9, &full(4), &WORDS);
            let new = kept.new.lock();
            assert!(new.at_hand.of.iter().all(BTreeMap::is_empty) && new.batch.is_empty());
        }
        assert_eq!(kept.tally().lost, 9);
    }

    #[test]
    fn many_vcpus_lose_no_unit() {
        let disk = Disk::default();
        // They may be faster than the batches are written, so there is room for all.
        let waiting = 400 * BATCH / 50;
        let kept = Kept::open(&disk, IDENTITY, Room { waiting, ..ROOM });
        let mut unit = full(0);
        unit.code.resize(BATCH / 50, 0x90);
        std::thread::scope(|scope| {
            for cpu in 0..4 {
                let (kept, unit) = (&kept, &unit);
                scope.spawn(move || {
                    for page in 0..100 {
                        kept.add([page; 32], Ctx(cpu), 3, unit, &WORDS);
                    }
                });
            }
        });
        assert!(kept.save());
        let disk = disk.restarted();
        assert!(disk.start.len() > 4 * BATCH);
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        for (cpu, page) in (0..4).flat_map(|cpu| (0..100).map(move |page| (cpu, page))) {
            let found = kept.unit([page; 32], Ctx(cpu), 3, &WORDS);
            assert!(found.is_some(), "page {page} of {cpu}");
        }
    }

    #[test]
    fn a_digest_is_of_the_bytes_in_memory() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let bytes = vec![4, 3, 2, 1, 8, 7, 6, 5];
        assert_eq!(kept.digest(&[0x0102_0304, 0x0506_0708]), digest(&bytes));
    }
}
