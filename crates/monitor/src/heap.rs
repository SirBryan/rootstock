//! The monitor's memory by name: whole frames, and Rust's allocator on top of them.
//!
//! Frames are known by guest-physical address. [`reach`] gives the address to use one at: the same
//! number on the VMM's page tables, in the window for our own memory on ours.
use crate::frames::{FRAME, Frames};
use crate::lock::Lock;
use crate::sizes::{self, CLASSES};
use crate::slabs::Slabs;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

static FRAMES: Lock<Frames> = Lock::new(Frames::EMPTY);
/// What to add to a guest-physical address of our own memory.
static OWN: AtomicU64 = AtomicU64::new(0);

/// Where guest-physical `at`, of our own memory, can be read and written now.
pub(crate) fn reach(at: u64) -> *mut u8 {
    (OWN.load(Relaxed) + at) as *mut u8
}

/// The guest-physical address of something in our own memory.
pub(crate) fn physical(at: *const u8) -> u64 {
    at as u64 - OWN.load(Relaxed)
}

/// The page tables changed: our own memory is at `own` now.
pub(crate) fn moved(own: u64) {
    OWN.store(own, Relaxed);
}

/// # Safety
/// The span is the monitor's alone, and [`reach`] works on it.
pub(crate) unsafe fn init(span: abi::Span) {
    let table = span.at.next_multiple_of(FRAME);
    let end = (span.at + span.len) / FRAME * FRAME;
    let len = Slabs::table_len((end - table) / FRAME);
    let start = table + len.next_multiple_of(FRAME);
    for slabs in &HEAP.small {
        // SAFETY: the table lies before the frames, and has room for more than there are.
        unsafe { slabs.lock().init(start, table) };
    }
    // SAFETY: the caller's.
    *FRAMES.lock() = unsafe { Frames::new(start, end, reach) };
}

/// Frames left.
pub(crate) fn left() -> u64 {
    FRAMES.lock().left()
}

/// 2^`order` frames, zeroed.
pub(crate) fn zeroed(order: usize) -> Option<u64> {
    begun(order, 1 << order)
}

/// 2^`order` frames, of which the first so many are zeroed. The others are as they were: the host gives memory as it is touched.
pub(crate) fn begun(order: usize, zeroed: usize) -> Option<u64> {
    assert!(zeroed <= 1 << order, "more frames than there are");
    let at = FRAMES.lock().take(order, reach)?;
    // SAFETY: the frames are ours since the line above, and there are as many.
    unsafe { reach(at).write_bytes(0, FRAME as usize * zeroed) };
    Some(at)
}

/// Small blocks come in a few [`sizes`]. Anything larger is whole frames.
struct Heap {
    small: [Lock<Slabs>; CLASSES],
}

#[global_allocator]
static HEAP: Heap = Heap {
    small: {
        let mut small = [const { Lock::new(Slabs::new(16)) }; CLASSES];
        let mut class = 0;
        while class < small.len() {
            small[class] = Lock::new(Slabs::new(sizes::size(class) as u64));
            class += 1;
        }
        small
    },
};

/// Which of the small sizes serves the layout; none: whole frames.
fn class(l: Layout) -> Option<usize> {
    sizes::class(l.size(), l.align())
}

fn order(l: Layout) -> usize {
    l.size()
        .div_ceil(FRAME as usize)
        .next_power_of_two()
        .ilog2() as usize
}

// SAFETY: a block is free or with one caller, never both; its size covers the layout's size, and it is aligned as
// `sizes` says, or to a frame.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let Some(class) = class(l) else {
            if l.align() as u64 > FRAME {
                return null_mut();
            }
            return FRAMES
                .lock()
                .take(order(l), reach)
                .map_or(null_mut(), reach);
        };
        let mut small = self.small[class].lock();
        let block = small.take(reach).or_else(|| {
            let (run, least) = (small.order(), small.least());
            let (at, order) = {
                let mut frames = FRAMES.lock();
                let many = frames.take(run, reach).map(|at| (at, run));
                many.or_else(|| Some((frames.take(least, reach)?, least)))?
            };
            // SAFETY: the frames were just taken.
            unsafe { small.add(at, order, reach) };
            small.take(reach)
        });
        block.map_or(null_mut(), reach)
    }

    unsafe fn dealloc(&self, block: *mut u8, l: Layout) {
        let at = physical(block);
        let Some(class) = class(l) else {
            FRAMES.lock().give(at, order(l), reach);
            return;
        };
        // SAFETY: the caller gives the block back, and it was one of this size.
        let empty = unsafe { self.small[class].lock().give(at, reach) };
        if let Some((slab, order)) = empty {
            FRAMES.lock().give(slab, order, reach);
        }
    }
}
