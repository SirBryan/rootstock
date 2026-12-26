//! The monitor's memory by name: whole frames, and Rust's allocator on top of them.
//!
//! Frames are known by guest-physical address. [`reach`] gives the address to use one at: the same
//! number on the VMM's page tables, in the window for our own memory on ours.
use crate::frames::{FRAME, Frames};
use crate::lock::Lock;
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
    let start = span.at.next_multiple_of(FRAME);
    let end = (span.at + span.len) / FRAME * FRAME;
    // SAFETY: the caller's.
    *FRAMES.lock() = unsafe { Frames::new(start, end, reach) };
}

/// Frames left.
pub(crate) fn left() -> u64 {
    FRAMES.lock().left()
}

/// 2^`order` frames, zeroed.
pub(crate) fn zeroed(order: usize) -> Option<u64> {
    let at = FRAMES.lock().take(order, reach)?;
    // SAFETY: the frames are ours since the line above.
    unsafe { reach(at).write_bytes(0, (FRAME as usize) << order) };
    Some(at)
}

/// Small blocks come in powers of two from 16 to 2048 bytes, each cut from frames that stay with
/// their size for good. Anything larger is whole frames.
struct Heap {
    free: [Lock<Free>; 8],
}

struct Free(*mut u8);
// SAFETY: a list of free blocks belongs to whoever holds its lock.
unsafe impl Send for Free {}

#[global_allocator]
static HEAP: Heap = Heap {
    free: [const { Lock::new(Free(null_mut())) }; 8],
};

/// Which list serves the layout; none: whole frames.
fn class(l: Layout) -> Option<usize> {
    let size = l.size().max(l.align()).max(16).next_power_of_two();
    (size <= 2048).then(|| size.ilog2() as usize - 4)
}

fn order(l: Layout) -> usize {
    l.size()
        .div_ceil(FRAME as usize)
        .next_power_of_two()
        .ilog2() as usize
}

// SAFETY: a block is on a free list or with one caller, never both; its size covers the layout's
// size, and it is aligned to its size, or to a frame.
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
        let mut free = self.free[class].lock();
        if free.0.is_null() {
            let Some(frame) = FRAMES.lock().take(0, reach) else {
                return null_mut();
            };
            let size = 16usize << class;
            for at in (0..FRAME as usize).step_by(size) {
                let block = reach(frame + at as u64);
                // SAFETY: a free block's first bytes hold the next one.
                unsafe { block.cast::<*mut u8>().write(free.0) };
                free.0 = block;
            }
        }
        let block = free.0;
        // SAFETY: the block is on the list, so it holds the next.
        free.0 = unsafe { block.cast::<*mut u8>().read() };
        block
    }

    unsafe fn dealloc(&self, block: *mut u8, l: Layout) {
        let Some(class) = class(l) else {
            FRAMES
                .lock()
                .give(block as u64 - OWN.load(Relaxed), order(l), reach);
            return;
        };
        let mut free = self.free[class].lock();
        // SAFETY: the caller gives the block back, so its bytes are the list's.
        unsafe { block.cast::<*mut u8>().write(free.0) };
        free.0 = block;
    }
}
