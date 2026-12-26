//! The translation file while a machine runs: what it had at the start, and what is translated now, on
//! its way there.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::array::from_fn;
use core::mem::take;

use unit::{Ctx, Unit};

use super::{Batch, Digest, File, Identity, Packed, Store, pack, units, unpack, uses};
use crate::lock::Lock;

/// Where batches go.
pub trait Sink: File {
    /// Whether the batch before is written, or given up, so that the next one may come.
    fn ready(&self) -> bool;

    /// Appends a batch, at the next multiple of [`super::ALIGN`]. Whether that worked, nobody asks.
    fn append(&self, batch: Vec<u8>);
}

/// A batch is handed over once it has this many bytes. It is what a crash can cost.
const BATCH: usize = 1 << 20;
/// While the batch before is not written, up to this many wait. What comes then is not kept.
const MOST: usize = 16 * BATCH;
/// So many bytes of units stay in memory, for the next address space that runs them. Past that all go.
const AT_HAND: usize = 16 * BATCH;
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

#[derive(Default)]
struct New {
    batch: Batch,
    /// For the units that the file has, or will have, by page and context: the words they can be entered
    /// at, and what they were made from, sorted. One that is made again would go to the file each time.
    had: BTreeMap<(Digest, Ctx), Vec<Made>>,
    /// A vCPU is handing a batch over.
    leaving: bool,
    /// The units read from the file, and those made in this run, of the pages asked for.
    at_hand: AtHand,
    /// The bytes of their records.
    bytes: usize,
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
    record: Arc<[u8]>,
}

/// Those for one word.
type Found = [Option<Place>; FOR_A_WORD];

impl New {
    /// None: the file is to be read for that page first.
    fn find(&self, page: &(Digest, Ctx), word: u16) -> Option<Found> {
        let places = self.at_hand.get(page)?;
        let mut places = places[places.partition_point(|place| place.made.0 < word)..].iter();
        Some(from_fn(|_| {
            places.next().filter(|place| place.made.0 == word).cloned()
        }))
    }

    /// Counts that many bytes more. If they are too many, all that was there is returned, for the caller to
    /// drop when it no longer has the lock.
    fn grow(&mut self, bytes: usize) -> AtHand {
        self.bytes += bytes;
        if self.bytes <= AT_HAND {
            return AtHand::new();
        }
        self.bytes = bytes;
        take(&mut self.at_hand)
    }
}

impl<'a> Kept<'a> {
    /// Reads the file's indexes.
    #[must_use]
    pub fn open(file: &'a dyn Sink, identity: Identity) -> Kept<'a> {
        Kept {
            file,
            store: Store::open(file, &identity),
            identity,
            new: Lock::new(New::default()),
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
        let mut found = self.new.lock().find(&key, short);
        if found.is_none() {
            self.read(key);
            found = self.new.lock().find(&key, short);
        }
        let mut units = found?.into_iter().flatten();
        units.find_map(|Place { at, record, .. }| {
            let unit = unpack(&record, at as usize, words)?;
            let enters = unit.entries.iter().any(|entry| entry.word == word);
            enters.then_some(unit)
        })
    }

    /// Has the units of a page at hand that the file has.
    fn read(&self, key: (Digest, Ctx)) {
        let (mut found, mut bytes) = (Vec::new(), 0);
        for record in self.store.records(self.file, &key.0, key.1) {
            let record: Arc<[u8]> = record.into();
            bytes += record.len();
            for unit in units(&record) {
                found.extend(made(&unit).map(|made| Place {
                    made,
                    at: unit.at as u32,
                    record: record.clone(),
                }));
            }
        }
        // The last in the file is the newest.
        found.reverse();
        found.sort_by_key(|place| place.made.0);
        let mut places: Vec<Place> = Vec::with_capacity(found.len());
        for place in found {
            let word = |other: &&Place| other.made.0 == place.made.0;
            let mut newer = places.iter().rev().take_while(word);
            if newer.clone().count() < FOR_A_WORD && newer.all(|newer| newer.made != place.made) {
                places.push(place);
            }
        }
        let mut new = self.new.lock();
        let old = new.grow(bytes);
        if !places.is_empty() {
            let had = new.had.entry(key).or_default();
            had.extend(places.iter().map(|place| place.made));
            had.sort_unstable();
            had.dedup();
        }
        // Another vCPU may have done the same, and added to it.
        new.at_hand.entry(key).or_insert(places);
        drop(new);
        drop(old);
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
        let record: Arc<[u8]> = bytes.as_slice().into();
        let place = |made| Place {
            made,
            at: 0,
            record: record.clone(),
        };
        let _old;
        {
            let mut new = self.new.lock();
            _old = new.grow(record.len());
            // If all had to go, the file comes first again.
            if let Some(places) = new.at_hand.get_mut(&(page, ctx)) {
                for made in made(&packed) {
                    put_first(places, place(made));
                }
            }
            if new.batch.size() >= MOST {
                return;
            }
            let had = new.had.entry((page, ctx)).or_default();
            if !insert(had, (word, packed.made_from)) {
                return;
            }
            for made in made(&packed) {
                insert(had, made);
            }
            new.batch.add_packed(page, ctx, &bytes);
        }
        self.hand_over(BATCH);
    }

    /// Forgets the units made from this word of a page, among others: others are to be made, which the file
    /// gets too. The next start then takes these.
    pub fn outdate(&self, page: Digest, ctx: Ctx, word: u32) {
        let key = (page, ctx);
        let read = self.new.lock().at_hand.contains_key(&key);
        if !read {
            self.read(key);
        }
        let mut new = self.new.lock();
        let New { at_hand, had, .. } = &mut *new;
        let Some(places) = at_hand.get_mut(&key) else {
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
        self.hand_over(0);
        self.new.lock().batch.is_empty()
    }

    /// Hands the batch over if it has `least` bytes and the one before is done with.
    fn hand_over(&self, least: usize) {
        let mut batch = {
            let mut new = self.new.lock();
            let due = !new.batch.is_empty() && new.batch.size() >= least;
            if !due || new.leaving || !self.file.ready() {
                return;
            }
            new.leaving = true;
            take(&mut new.batch)
        };
        // The digests take long, so others have the lock meanwhile.
        let bytes = batch.take(&self.identity, |bytes| self.file.digest(bytes));
        self.file.append(bytes);
        self.new.lock().leaving = false;
    }
}

/// What a unit can be found by.
fn made(unit: &Packed) -> impl Iterator<Item = Made> {
    let words = unit.entries.iter();
    let words = words.filter_map(|&word| u16::try_from(word).ok());
    words.map(|word| (word, unit.made_from))
}

/// Puts one at its place. False: it is there, or there are enough for its word.
fn insert(had: &mut Vec<Made>, made: Made) -> bool {
    let Err(at) = had.binary_search(&made) else {
        return false;
    };
    let first = had.partition_point(|had| had.0 < made.0);
    let last = had.partition_point(|had| had.0 <= made.0);
    let room = last - first < FOR_A_WORD;
    if room {
        had.insert(at, made);
    }
    room
}

/// Puts a place before the others for its word, unless there are enough or it is there.
fn put_first(places: &mut Vec<Place>, place: Place) {
    let word = place.made.0;
    let first = places.partition_point(|place| place.made.0 < word);
    let last = places.partition_point(|place| place.made.0 <= word);
    let others = &places[first..last];
    if others.len() < FOR_A_WORD && others.iter().all(|other| other.made != place.made) {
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

    const PAGE: Digest = [1; 32];

    #[test]
    fn what_one_run_adds_the_next_one_finds() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY);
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
        let kept = Kept::open(&disk, IDENTITY);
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
        let kept = Kept::open(&disk, IDENTITY);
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
            let kept = Kept::open(&disk, IDENTITY);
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
            let kept = Kept::open(&disk, IDENTITY);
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
        let kept = Kept::open(&disk, IDENTITY);
        kept.outdate(PAGE, Ctx(0), 4);
        assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), None);
    }

    #[test]
    fn what_is_at_hand_is_bounded_and_the_file_is_read_again() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY);
        kept.add(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert!(kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY);
        let mut large = full(4);
        large.code.resize(BATCH, 0x90);
        for page in 2..60 {
            assert_eq!(kept.unit(PAGE, Ctx(0), 3, &WORDS), Some(full(0)));
            assert_eq!(kept.unit([page; 32], Ctx(0), 3, &WORDS), None);
            kept.add([page; 32], Ctx(0), 3, &large, &WORDS);
            let new = kept.new.lock();
            let places = new.at_hand.values().filter_map(|places| places.first());
            let bytes: usize = places.map(|place| place.record.len()).sum();
            assert!(bytes <= new.bytes && new.bytes <= AT_HAND, "{bytes}");
        }
    }

    #[test]
    fn nothing_is_handed_over_while_the_batch_before_is_written() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY);
        disk.busy.store(true, Ordering::Relaxed);
        let mut large = full(0);
        large.code.resize(BATCH / 2, 0x90);
        for page in 0..40 {
            kept.add([page; 32], Ctx(0), 3, &large, &WORDS);
        }
        assert!(!kept.save());
        assert!(kept.new.lock().batch.size() < MOST + BATCH);
        disk.busy.store(false, Ordering::Relaxed);
        assert!(kept.save());
        let added = disk.added.lock().unwrap();
        assert_eq!((added.len(), added[0].len() % ALIGN), (1, 0));
    }

    #[test]
    fn many_vcpus_lose_no_unit() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY);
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
        let kept = Kept::open(&disk, IDENTITY);
        for (cpu, page) in (0..4).flat_map(|cpu| (0..100).map(move |page| (cpu, page))) {
            let found = kept.unit([page; 32], Ctx(cpu), 3, &WORDS);
            assert!(found.is_some(), "page {page} of {cpu}");
        }
    }

    #[test]
    fn a_digest_is_of_the_bytes_in_memory() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY);
        let bytes = vec![4, 3, 2, 1, 8, 7, 6, 5];
        assert_eq!(kept.digest(&[0x0102_0304, 0x0506_0708]), digest(&bytes));
    }
}
