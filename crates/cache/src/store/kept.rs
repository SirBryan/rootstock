//! The translation file while a machine runs: what it had at the start, and what is translated now, on
//! its way there.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::array::from_fn;
use core::cmp::Reverse;
use core::mem::{replace, take};

use unit::{Ctx, Unit};

use super::{Batch, Digest, File, Identity, Packed, Store, pack, units, unpack, uses};
use crate::lock::Lock;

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

/// Units of an earlier start, and the new ones for the next. All vCPUs share one.
pub struct Kept<'a> {
    file: &'a dyn Sink,
    identity: Identity,
    store: Store,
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
    /// were enough for the word.
    pub lost: u64,
    /// Pages that were read from the file, and those of them that had been before.
    pub pages: u64,
    pub pages_again: u64,
}

#[derive(Default)]
struct New {
    batch: Batch,
    /// For the units that the file has, or will have, by page and context: the words they can be entered
    /// at, and what they were made from, sorted. One that is made again would go to the file each time.
    had: BTreeMap<(Digest, Ctx), Vec<Made>>,
    /// A vCPU is handing a batch over.
    leaving: bool,
    /// The units read from the file, and those made in this run, of the pages asked for: lately, and before
    /// that. When the first half is full, the other goes, and it becomes the other.
    at_hand: [AtHand; 2],
    /// The bytes that the first half takes.
    bytes: usize,
    /// How many both halves may have.
    most: usize,
    /// While the batch before is not written, up to this many wait. What comes then is not kept.
    most_waiting: usize,
    tally: Tally,
}

type AtHand = BTreeMap<(Digest, Ctx), Vec<Place>>;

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
    /// None: the file is to be read for that page first. What had to go is put in `gone`, for the caller
    /// to drop when it no longer has the lock.
    fn find(&mut self, page: &(Digest, Ctx), word: u16, gone: &mut Vec<AtHand>) -> Option<Found> {
        let places = self.places(page, gone)?;
        let mut places = places[places.partition_point(|place| place.made.0 < word)..].iter();
        Some(from_fn(|_| {
            places.next().filter(|place| place.made.0 == word).cloned()
        }))
    }

    /// The places of a page, which it now has been asked for lately. Without memory they go.
    fn places(&mut self, page: &(Digest, Ctx), gone: &mut Vec<AtHand>) -> Option<&mut Vec<Place>> {
        if let Some((page, places)) = self.at_hand[1].remove_entry(page) {
            self.grow(taken(&places)?, gone);
            self.at_hand[0].insert(page, places);
        }
        self.at_hand[0].get_mut(page)
    }

    /// Has all go.
    fn clear(&mut self, gone: &mut Vec<AtHand>) {
        self.bytes = 0;
        gone.extend(self.at_hand.each_mut().map(take));
    }

    /// Makes room for that many bytes more in the first half.
    fn grow(&mut self, bytes: usize, gone: &mut Vec<AtHand>) {
        self.bytes += bytes;
        if self.bytes > self.most / 2 {
            self.bytes = bytes;
            let [lately, before] = &mut self.at_hand;
            gone.push(replace(before, take(lately)));
        }
    }
}

impl<'a> Kept<'a> {
    /// Reads the file's indexes. Up to `most` bytes of units stay at hand, and up to `most_waiting` wait for the
    /// batch before them to be written: 0 if nothing is ever to go to the file.
    #[must_use]
    pub fn open(
        file: &'a dyn Sink,
        identity: Identity,
        most: usize,
        most_waiting: usize,
    ) -> Kept<'a> {
        Kept {
            file,
            store: Store::open(file, &identity),
            identity,
            new: Lock::new(New {
                most,
                most_waiting,
                ..New::default()
            }),
        }
    }

    /// What came of it so far.
    #[must_use]
    pub fn tally(&self) -> Tally {
        self.new.lock().tally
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

    /// Has the units of a page at hand that the file has: none, if there is no memory for them.
    fn read(&self, key: (Digest, Ctx)) {
        let mut gone = Vec::new();
        if !self.file.room() {
            self.new.lock().clear(&mut gone);
            gone.clear();
        }
        let places = self.places(&key);
        let counted = places.and_then(|places| Some((taken(&places)?, places)));
        let (bytes, places) = counted.unwrap_or_default();
        let mut new = self.new.lock();
        // Another vCPU may have done the same, and added to it.
        if new.places(&key, &mut gone).is_none() {
            new.grow(bytes, &mut gone);
            if !places.is_empty() {
                new.tally.pages += 1;
                new.tally.pages_again += u64::from(new.had.contains_key(&key));
                let had = new.had.entry(key).or_default();
                if had.try_reserve(places.len()).is_ok() {
                    had.extend(places.iter().map(|place| place.made));
                    had.sort_unstable();
                    had.dedup();
                }
            }
            new.at_hand[0].insert(key, places);
        }
        drop(new);
    }

    /// Where the units of a page are that the file has. `None`: there is no memory for them. A page may have tens of
    /// thousands of entries, so a list of them is no small one.
    fn places(&self, key: &(Digest, Ctx)) -> Option<Vec<Place>> {
        let (mut records, mut found) = (Vec::new(), Vec::new());
        for record in self.store.records(self.file, &key.0, key.1) {
            for unit in units(&record) {
                found.try_reserve(unit.entries.len()).ok()?;
                found.extend(made(&unit).map(|made| (made, records.len() as u32, unit.at as u32)));
            }
            records.push(Arc::new(record));
        }
        // The last in the file is the newest.
        found.sort_unstable_by_key(|&((word, _), record, at)| (word, Reverse((record, at))));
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
        Some(places)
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
        let record = Arc::new(bytes);
        let place = |made| Place {
            made,
            at: 0,
            record: record.clone(),
        };
        let (mut gone, room) = (Vec::new(), self.file.room());
        {
            let mut new = self.new.lock();
            let new = &mut *new;
            new.tally.made += 1;
            if !room {
                new.clear(&mut gone);
                new.tally.lost += 1;
                return;
            }
            // If the page had to go, the file comes first again.
            if new.places(&(page, ctx), &mut gone).is_some() {
                let entries = packed.entries.len();
                new.grow(record.len() + entries * size_of::<Place>(), &mut gone);
            }
            if let Some(places) = new.places(&(page, ctx), &mut gone) {
                for made in made(&packed) {
                    put_first(places, place(made));
                }
            }
            if new.most_waiting == 0 {
                return;
            }
            let had = new.had.entry((page, ctx)).or_default();
            if had.binary_search(&(word, packed.made_from)).is_ok() {
                new.tally.again += 1;
                return;
            }
            let kept = new.batch.size() < new.most_waiting
                && insert(had, (word, packed.made_from))
                && new.batch.add_packed(page, ctx, &record);
            if !kept {
                new.tally.lost += 1;
                return;
            }
            for made in made(&packed) {
                insert(had, made);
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
        let New { at_hand, had, .. } = &mut *new;
        let Some(places) = at_hand[0].get_mut(&key) else {
            return;
        };
        let old = |place: &mut Place| uses(&place.record, place.at as usize, word);
        let old: Vec<Place> = places.extract_if(.., old).collect();
        if let Some(had) = had.get_mut(&key) {
            had.retain(|made| old.iter().all(|place| place.made != *made));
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

/// The bytes of the records that a page's units are in, and those of their places. `None`: there is no memory to tell.
fn taken(places: &[Place]) -> Option<usize> {
    let mut records = Vec::new();
    records.try_reserve_exact(places.len()).ok()?;
    records.extend(places.iter().map(|place| &place.record));
    records.sort_unstable_by_key(|record| Arc::as_ptr(record).addr());
    records.dedup_by(|a, b| Arc::ptr_eq(a, b));
    let records: usize = records.iter().map(|record| record.len()).sum();
    Some(records + size_of_val(places))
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
        let store = Store::open(disk, &IDENTITY);
        let records = store.records.keys().flat_map(|(page, ctx)| {
            let records = store.records(disk, page, *ctx);
            records.map(|record| units(&record).count())
        });
        records.sum()
    }

    const PAGE: Digest = [1; 32];
    const AT_HAND: usize = 12 * BATCH;
    const WAITING: usize = 4 * BATCH;

    #[test]
    fn what_one_run_adds_the_next_one_finds() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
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
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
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
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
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
            let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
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
            let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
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
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
        kept.outdate(PAGE, Ctx(0), 4);
        assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), None);
    }

    #[test]
    fn what_is_at_hand_is_bounded_and_what_is_asked_for_again_stays() {
        let bounded = |kept: &Kept<'_>| {
            let new = kept.new.lock();
            let bytes = |half: &AtHand| -> usize {
                let places = half.values().filter_map(|places| places.first());
                places.map(|place| place.record.len()).sum()
            };
            let [lately, before] = new.at_hand.each_ref().map(bytes);
            assert!(lately <= new.bytes && new.bytes <= AT_HAND / 2, "{lately}");
            assert!(before <= AT_HAND / 2, "{before}");
        };
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        let mut large = full(4);
        large.code.resize(BATCH, 0x90);
        for page in 2..40 {
            kept.add([page; 32], Ctx(0), 3, &large, &WORDS);
        }
        assert!(kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
        for page in 2..40 {
            assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), Some(full(0)));
            assert!(kept.unit([page; 32], Ctx(0), 3, &WORDS).is_some());
            bounded(&kept);
        }
        let tally = kept.tally();
        assert_eq!((tally.pages, tally.pages_again), (39, 0));
        // What had to go is read again, and what comes back from the half before counts as well.
        for page in (2..40).chain(30..40).chain(28..38) {
            assert!(kept.unit([page; 32], Ctx(0), 3, &WORDS).is_some());
            bounded(&kept);
        }
        assert!(kept.tally().pages_again >= 38);
    }

    #[test]
    fn the_tally_tells_what_was_made_again_and_what_was_lost() {
        let disk = Disk::default();
        // A page has to go when two others came after it.
        let kept = Kept::open(&disk, IDENTITY, 6 * ALIGN, 2 * ALIGN);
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
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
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

    #[test]
    fn units_are_at_hand_without_a_file_too() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, 0);
        assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), None);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert_eq!(kept.unit(PAGE, Ctx(0), 9, &WORDS), Some(full(0)));
        assert!(kept.save() && disk.added.lock().unwrap().is_empty());
    }

    #[test]
    fn without_memory_to_spare_nothing_new_is_kept_and_the_file_still_serves() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert!(kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
        disk.no_room.store(true, Ordering::Relaxed);
        for page in 1..10 {
            let unit = kept.unit([page; 32], Ctx(0), 3, &WORDS);
            assert_eq!(unit, (page == 1).then(|| full(0)));
            kept.add([page; 32], Ctx(0), 9, &full(4), &WORDS);
            let new = kept.new.lock();
            assert!(new.at_hand.iter().all(BTreeMap::is_empty) && new.batch.is_empty());
        }
        assert_eq!(kept.tally().lost, 9);
    }

    #[test]
    fn many_vcpus_lose_no_unit() {
        let disk = Disk::default();
        // They may be faster than the batches are written, so there is room for all.
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, 400 * BATCH / 50);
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
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
        for (cpu, page) in (0..4).flat_map(|cpu| (0..100).map(move |page| (cpu, page))) {
            let found = kept.unit([page; 32], Ctx(cpu), 3, &WORDS);
            assert!(found.is_some(), "page {page} of {cpu}");
        }
    }

    #[test]
    fn a_digest_is_of_the_bytes_in_memory() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, AT_HAND, WAITING);
        let bytes = vec![4, 3, 2, 1, 8, 7, 6, 5];
        assert_eq!(kept.digest(&[0x0102_0304, 0x0506_0708]), digest(&bytes));
    }
}
