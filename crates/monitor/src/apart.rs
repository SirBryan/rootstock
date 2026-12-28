//! The [large pieces](crate::joined) of the [heap](crate::heap) whose frames lie apart, on this machine: where they are mapped, whose TLBs
//! are emptied, and when. The monitor for arm64 hosts has the same heap without any.
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use regret::Bound;

use crate::frames::FRAME;
use crate::heap::{FRAMES, reach, zeroed};
use crate::joined::{self, Flushes, Pieces};
use crate::layout::{self, LARGE};
use crate::lock::Lock;
use crate::paging::{self, DATA};
use crate::{apic, idle, patience, percpu, start, x86};

static JOINED: Lock<Pieces> = Lock::new(Pieces::NONE);
static FLUSHES: Flushes<{ abi::MAX_CPUS as usize }> = Flushes::new();
/// Where the pieces are mapped. Before we are on our own page tables, there are none: this is far from every address.
static WINDOW: AtomicU64 = AtomicU64::new(NOWHERE);
const NOWHERE: u64 = 1 << 63;

/// We are on our own page tables: the window is where `l` says.
pub(crate) fn moved(l: &layout::Layout) {
    WINDOW.store(l.joined, Relaxed);
}

/// Makes the page tables of the window for joined pieces, under the table `bare`.
pub(crate) fn make(l: &layout::Layout, bare: u64) -> Result<(), paging::Error> {
    let tables = zeroed(joined::TABLES.ilog2() as usize).ok_or(paging::Error::Memory)?;
    for n in 0..joined::TABLES {
        // SAFETY: the tables are new, and the window is the monitor's alone.
        unsafe { paging::hang(bare, l.joined + n * LARGE, tables + n * FRAME)? };
    }
    // SAFETY: they are new, and only `Pieces` writes to them from now on.
    *JOINED.lock() = unsafe { Pieces::new(tables) };
    Ok(())
}

/// The first page of a joined piece, or nothing if it is a block of frames.
pub(crate) fn page(at: u64) -> Option<u64> {
    let page = at.wrapping_sub(WINDOW.load(Relaxed)) / FRAME;
    (page < joined::PAGES).then_some(page)
}

/// So many frames one behind the other, where there is no such block. `None`: there are not as many.
pub(crate) fn take(count: u64) -> Option<*mut u8> {
    if WINDOW.load(Relaxed) == NOWHERE {
        return None;
    }
    let mut until = None;
    loop {
        let (first, is_full) = {
            let mut pieces = JOINED.lock();
            let mut frames = FRAMES.lock();
            let first = pieces.take(count, DATA, &mut frames, reach);
            regret::filled(Bound::Joined, pieces.used(), joined::PAGES);
            for (told, now) in TOLD
                .iter()
                .zip([frames.left(), pieces.used(), pieces.waiting()])
            {
                told.store(now, Relaxed);
            }
            // Of memory there is as much as there is. What waits is addresses.
            (first, frames.left() < count || pieces.waiting() == 0)
        };
        if let Some(first) = first {
            regret::thrown(Bound::Joined, count);
            return Some((WINDOW.load(Relaxed) + first * FRAME) as *mut u8);
        }
        if is_full {
            return None;
        }
        // What waits may be enough. Every other vCPU comes by soon, whatever it does or waits for, but not in a machine that is
        // being stopped.
        let now = x86::rdtsc();
        if now >= *until.get_or_insert(now + start::boot().tsc_hz / 4) {
            return None;
        }
        settle(true);
        patience::pause_for_unknown();
    }
}

/// The guest-physical address of the frame that is mapped at a page of the window.
pub(crate) fn frame(page: u64) -> u64 {
    JOINED.lock().frame(page, reach)
}

/// Takes back what [`take`] gave.
pub(crate) fn give(first: u64, count: u64) {
    {
        let mut pieces = JOINED.lock();
        pieces.give(first, count, &mut FRAMES.lock(), reach);
    }
    settle(false);
}

/// Has the addresses for others that are in no TLB any more, and has the vCPUs empty theirs for the rest if there is much, or if somebody needs it.
fn settle(mut is_needed: bool) {
    let mut is_asked = false;
    loop {
        flush();
        if !JOINED.lock().settle(&FLUSHES, is_needed, reach) {
            break;
        }
        // One vCPU alone has it at once.
        (is_asked, is_needed) = (true, false);
    }
    if is_asked {
        apic::send_others(apic::REQUEST);
    }
}

/// This vCPU is on our page tables from now on, and may use joined pieces.
pub(crate) fn come() {
    FLUSHES.come(percpu::me().number as usize, x86::empty_tlb);
}

/// Empties this vCPU's TLB if addresses of joined pieces wait for that. Any moment will do. Whether it did.
#[inline(always)]
pub(crate) fn flush() -> bool {
    FLUSHES.pass(percpu::me().number as usize, x86::empty_tlb)
}

/// The same, and has the addresses for others if this was the last one. For whoever is about to enter translated code, and in a sleep.
#[inline(always)]
pub(crate) fn pass() {
    #[cold]
    fn passed() {
        settle(false);
    }
    if flush() {
        passed();
    }
}

/// As it was when a large piece was last asked for in single frames: those left, those in use as such pieces, and the pages whose addresses wait.
static TOLD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the message of a crash and the line of each [`minute`](crate::minute).
pub(crate) fn told() -> [u64; 3] {
    TOLD.each_ref().map(|told| told.load(Relaxed))
}

/// Whether a large piece is to be joined though there may be a block for it. With `checks` every third one is: a heap is rarely so full in a test. Not in
/// the self-tests, which have one for this alone: others count the interrupts that they get, and to give such a piece back takes some.
#[cfg(feature = "checks")]
pub(crate) fn is_first() -> bool {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let is_there = WINDOW.load(Relaxed) != NOWHERE;
    is_there && !start::is_selftest() && ASKED.fetch_add(1, Relaxed) % 3 == 2
}
#[cfg(not(feature = "checks"))]
pub(crate) const fn is_first() -> bool {
    false
}

/// There is no memory for whoever asked just now. If that is work that can be left, this doesn't come back.
pub(crate) fn has_none() {
    idle::give_up();
}

/// Runs this while the heap has half its frames, but no two of them in one block. Nobody else may ask for memory meanwhile.
#[cfg(feature = "selftest")]
pub(crate) fn in_crumbs(run: impl FnOnce()) {
    /// Each frame of a list has the address of the next one, and the last one 0.
    fn give(mut at: u64) {
        while at != 0 {
            // SAFETY: a frame of the list, which is ours.
            let next = unsafe { reach(at).cast::<u64>().read() };
            FRAMES.lock().give(at, 0, reach);
            at = next;
        }
    }
    let mut lists = [0; 2];
    while let Some(at) = zeroed(0) {
        let list = &mut lists[(at / FRAME % 2) as usize];
        // SAFETY: the frame was just taken.
        unsafe { reach(at).cast::<u64>().write(*list) };
        *list = at;
    }
    give(lists[0]);
    run();
    give(lists[1]);
}
