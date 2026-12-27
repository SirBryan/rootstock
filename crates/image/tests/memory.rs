//! Units when the allocator, like the monitor's, has no more large blocks.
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
    use image::Image;
    use unit::{EntryPoint, FlagsAt, MapId, Row, Unit};

    use super::*;

    /// Of a page.
    const WORDS: u32 = 4096;
    /// More than one time a vector doubles behind 8,192.
    const ROWS: u32 = 10_000;

    /// The checks of the monitor ended it by this one: they unpack units of the translation file, where one has the code of a whole page.
    #[test]
    fn a_unit_with_very_many_rows_is_not_unpacked_while_there_is_no_memory() {
        let row = |host| Row {
            host,
            word: host % WORDS,
            len: 1,
            flags: FlagsAt::Saved,
            map: MapId::PLAN,
            commit: 0,
            enter: false,
        };
        let unit = Unit {
            used: std::iter::once(0..WORDS).collect(),
            entries: vec![EntryPoint { word: 0, host: 0 }],
            side: (0..ROWS).map(row).collect(),
            code: vec![0x90; ROWS as usize],
            ..Unit::default()
        };
        let image = Image::new(&unit, &[0; WORDS as usize]).unwrap();
        for (largest, is_there) in [(128 << 10, false), (usize::MAX, true)] {
            LARGEST.store(largest, Relaxed);
            let again = image.unit();
            LARGEST.store(usize::MAX, Relaxed);
            assert_eq!(again.is_some(), is_there);
            assert!(again.is_none_or(|again| again == unit));
        }
    }
}
