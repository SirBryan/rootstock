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

    use cache::store::{Digest, File, Identity, Kept, Room, Sink};
    use unit::{Ctx, EntryPoint, FlagsAt, MapId, Row, Unit};

    use super::*;

    #[derive(Default)]
    struct Disk {
        start: Vec<u8>,
        added: Mutex<Vec<u8>>,
    }

    impl File for Disk {
        fn size(&self) -> usize {
            self.start.len()
        }
        fn read(&self, at: usize, to: &mut [u8]) -> bool {
            let from = self.start.get(at..at + to.len());
            from.map(|from| to.copy_from_slice(from)).is_some()
        }
        fn digest(&self, bytes: &[u8]) -> Digest {
            let sum = bytes.iter().fold(7_u64, |sum, byte| {
                (sum ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
            });
            std::array::from_fn(|n| sum.rotate_left(n as u32 * 8) as u8)
        }
    }

    impl Sink for Disk {
        fn ready(&self) -> bool {
            true
        }
        fn append(&self, batch: Vec<u8>) {
            self.added.lock().unwrap().extend(batch);
        }
    }

    const IDENTITY: Identity = Identity {
        translator: 1,
        plan: 2,
        host_features: 3,
        guest_features: 4,
    };
    const PAGE: Digest = [1; 32];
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
            }],
            code: vec![0x90; 16],
            ..Unit::default()
        }
    }

    fn open(disk: &Disk) -> Kept<'_> {
        Kept::open(disk, IDENTITY, Room::of(16 * MIB))
    }

    /// The lists of a page's many entries take more than its records do. They are gone without, one after the other, and
    /// the page's units are there again once there is memory.
    #[test]
    fn a_page_with_very_many_entries_that_find_no_memory_counts_as_not_in_the_file() {
        let versions = [1_u32, 2, 3, 4].map(|n| vec![n; WORDS as usize]);
        let disk = Disk::default();
        let kept = open(&disk);
        for words in &versions {
            kept.add(PAGE, Ctx(0), 0, &unit(), words);
        }
        assert!(kept.save());
        drop(kept);
        let start = disk.added.into_inner().unwrap();
        let disk = Disk {
            start,
            ..Disk::default()
        };
        let ask = |kept: &Kept<'_>| kept.unit(PAGE, Ctx(0), 9, &versions[0]).is_some();
        let mut found = Vec::new();
        for largest in (disk.start.len()..MIB).step_by(16 << 10) {
            let kept = open(&disk);
            LARGEST.store(largest, Relaxed);
            found.push(ask(&kept));
            // Another unit of that page finds as little.
            kept.add(PAGE, Ctx(0), 9, &unit(), &versions[1]);
            LARGEST.store(usize::MAX, Relaxed);
        }
        println!("{} bytes in the file: {found:?}", disk.start.len());
        assert!(!found[0] && found.is_sorted(), "{found:?}");
        assert!(found.last().is_some_and(|found| *found) && ask(&open(&disk)));
    }
}
