//! Units at hand when the allocator, like the monitor's, has no more large blocks.
use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Bounded;
/// Requests of more bytes than this are refused.
static LARGEST: AtomicUsize = AtomicUsize::new(usize::MAX);

#[global_allocator]
static ALLOCATOR: Bounded = Bounded;

// SAFETY: the system's allocator does it all, or the request is refused.
unsafe impl GlobalAlloc for Bounded {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() > LARGEST.load(Relaxed) {
            return null_mut();
        }
        // SAFETY: the caller's word.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller's word.
        unsafe { System.dealloc(at, layout) }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    use cache::Image;
    use cache::store::{Act, File, Identity, InMemory, Kept, PageDigest, Room, Sink};
    use unit::{Ctx, EntryPoint, FlagsAt, MapId, Row, Unit};

    use super::*;

    /// One test at a time has its requests refused.
    static ALONE: Mutex<()> = Mutex::new(());

    const IDENTITY: Identity = Identity {
        units: 1,
        settings: 2,
        cpu: 3,
        guest: 4,
    };
    const PAGE: PageDigest = PageDigest(1);
    const MIB: usize = 1 << 20;
    /// Of a page, each a place to enter.
    const WORDS: u32 = 4096;

    fn unit() -> Unit {
        Unit {
            used: std::iter::once(0..WORDS).collect(),
            entries: (0..WORDS)
                .map(|word| EntryPoint { word, host: 0 })
                .collect(),
            side: vec![Row {
                host: 0,
                word: 0,
                len: 1,
                flags: FlagsAt::Saved,
                map: MapId::PLAN,
                commit: 0,
                enter: false,
            }],
            code: vec![0x90; 16],
            ..Unit::default()
        }
    }

    fn open(disk: &InMemory) -> Kept<'_> {
        Kept::open(disk, IDENTITY, Room::of(16 * MIB))
    }

    /// The lists of a page's many entries take more than its records do. They are gone without, one after the other, and
    /// the page's units are there again once there is memory.
    #[test]
    fn a_page_with_very_many_entries_that_find_no_memory_counts_as_not_in_the_file() {
        let _alone = ALONE.lock();
        let versions = [1_u32, 2, 3, 4].map(|n| vec![n; WORDS as usize]);
        let disk = InMemory::new(16 * MIB);
        let kept = open(&disk);
        for words in &versions {
            kept.add(PAGE, Ctx(0), 0, &Image::new(&unit(), words).unwrap());
        }
        assert!(kept.save());
        drop(kept);
        let ask = |kept: &Kept<'_>| kept.unit(PAGE, Ctx(0), 9, &versions[0]).is_some();
        let mut found = Vec::new();
        for largest in (64 << 10..MIB).step_by(16 << 10) {
            let kept = open(&disk);
            let another = Image::new(&unit(), &versions[1]).unwrap();
            LARGEST.store(largest, Relaxed);
            found.push(ask(&kept));
            // Another unit of that page finds as little.
            kept.add(PAGE, Ctx(0), 9, &another);
            LARGEST.store(usize::MAX, Relaxed);
        }
        println!("{} bytes in the file: {found:?}", disk.written());
        assert!(!found[0] && found.is_sorted(), "{found:?}");
        assert!(found.last().is_some_and(|found| *found) && ask(&open(&disk)));
    }

    #[test]
    fn all_units_of_a_file_are_gone_over_and_none_whose_bytes_mean_something_else() {
        let _alone = ALONE.lock();
        let disk = InMemory::new(16 * MIB);
        let kept = open(&disk);
        let versions = [1_u32, 2, 3].map(|n| vec![n; WORDS as usize]);
        for (page, words) in (0_u64..).zip(&versions) {
            kept.add(
                PageDigest(page),
                Ctx(0),
                0,
                &Image::new(&unit(), words).unwrap(),
            );
        }
        assert!(kept.save());
        let count = |disk: &InMemory| {
            let mut seen = [0; 3];
            cache::store::units(disk, |unit| {
                let of = versions.iter().position(|words| unit.is_of(words));
                seen[of.unwrap()] += 1;
            });
            seen
        };
        assert_eq!(count(&disk), [1; 3]);
        assert_eq!(count(&InMemory::new(16 * MIB)), [0; 3]);
    }

    /// A file that is asked for room.
    struct Full {
        file: InMemory,
        has_room: AtomicBool,
    }

    impl File for Full {
        fn size(&self) -> usize {
            self.file.size()
        }

        fn read(&self, at: usize, to: &mut [u8]) -> bool {
            self.file.read(at, to)
        }
    }

    impl Sink for Full {
        fn ready(&self) -> bool {
            self.file.ready()
        }

        fn hand(&self, acts: Vec<Act>) {
            self.file.hand(acts);
        }

        fn room(&self) -> bool {
            self.has_room.load(Relaxed)
        }
    }

    /// A program that goes to each word of a page gives it thousands of units, and with a slow disk all wait for the file. A list of them
    /// that finds no memory ended the monitor once.
    #[test]
    fn a_page_with_very_many_units_that_wait_is_had_without_them_while_there_is_no_memory() {
        let _alone = ALONE.lock();
        let words = vec![1; WORDS as usize];
        let file = Full {
            file: InMemory::new(64 * MIB),
            has_room: AtomicBool::new(true),
        };
        let kept = Kept::open(&file, IDENTITY, Room::of(64 * MIB));
        for word in 0..WORDS {
            let mut unit = unit();
            unit.used = std::iter::once(word..word + 1).collect();
            unit.entries = vec![EntryPoint { word, host: 0 }];
            unit.side[0].word = word;
            kept.add(PAGE, Ctx(0), word, &Image::new(&unit, &words).unwrap());
        }
        let ask = |word| kept.unit(PAGE, Ctx(0), word, &words).is_some();
        let nothing_stays_at_hand = || {
            file.has_room.store(false, Relaxed);
            assert!(!kept.has_room());
            file.has_room.store(true, Relaxed);
        };
        assert!(ask(9));
        // The last has room for the units, but not for their places.
        for largest in [32 << 10, 64 << 10, 100 << 10] {
            nothing_stays_at_hand();
            LARGEST.store(largest, Relaxed);
            let found = ask(9);
            LARGEST.store(usize::MAX, Relaxed);
            assert!(!found, "found with blocks of {largest} bytes");
            assert!(ask(9) && ask(WORDS - 1));
        }
    }
}
