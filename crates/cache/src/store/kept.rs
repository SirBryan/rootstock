//! The translation file while a machine runs: what it had at the start, and what is translated now, on
//! its way there.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::mem::take;

use unit::{Ctx, Unit};

use super::{Batch, Digest, File, Identity, Store, pack};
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
    /// The words that the units the file has, or will have, can be entered at, by page and context,
    /// sorted. A page that is dropped to make room is translated again, and would go to the file each
    /// time.
    had: BTreeMap<(Digest, Ctx), Vec<u16>>,
    /// A vCPU is handing a batch over.
    leaving: bool,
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
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.file.digest(&bytes)
    }

    /// The units the file has for this page, made from these very words of it.
    pub fn units(&self, page: &Digest, ctx: Ctx, words: &[u32]) -> Vec<Unit> {
        let units: Vec<Unit> = self.store.units(self.file, page, ctx, words).collect();
        if !units.is_empty() {
            let mut new = self.new.lock();
            let had = new.had.entry((*page, ctx)).or_default();
            units.iter().for_each(|unit| note(had, unit));
        }
        units
    }

    /// Keeps a unit that was asked for at `word` of a page, if there is none for it yet.
    pub fn add(&self, page: Digest, ctx: Ctx, word: u32, unit: &Unit, words: &[u32]) {
        let (Ok(word), Some(packed)) = (u16::try_from(word), pack(unit, words)) else {
            return;
        };
        {
            let mut new = self.new.lock();
            if new.batch.size() >= MOST {
                return;
            }
            let had = new.had.entry((page, ctx)).or_default();
            if had.binary_search(&word).is_ok() {
                return;
            }
            note(had, unit);
            new.batch.add_packed(page, ctx, &packed);
        }
        self.hand_over(BATCH);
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

/// Adds the words that a unit can be entered at.
fn note(had: &mut Vec<u16>, unit: &Unit) {
    for entry in &unit.entries {
        if let Ok(word) = u16::try_from(entry.word)
            && let Err(at) = had.binary_search(&word)
        {
            had.insert(at, word);
        }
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
        assert_eq!(kept.units(&PAGE, Ctx(0), &WORDS), []);
        assert!(kept.save() && kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY);
        let units = kept.units(&PAGE, Ctx(0), &WORDS);
        assert_eq!(units, [full(0), other], "one for each word asked for");
        for word in [3, 9, 10] {
            kept.add(PAGE, Ctx(0), word, &full(8), &WORDS);
        }
        assert!(kept.save() && disk.added.lock().unwrap().is_empty());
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
            let found = kept.units(&[page; 32], Ctx(cpu), &WORDS).len();
            assert_eq!(found, 1, "page {page} of {cpu}");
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
