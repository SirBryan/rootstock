//! The translation file (docs/interfaces.md, section 7): as it was at the start, where the VMM shows it, and
//! the batches of this run, which the VMM appends. If there is none, it is an empty one that stays so.
//!
//! The whole file turns to zeros if its disk fails, at any moment. So it is only ever copied, as raw bytes, and
//! `cache` checks the copy.
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering::*};

use cache::sha256;
use cache::store::{File, Identity, Kept, Room, Sink};
use state::Plan;

use crate::counts::{self, What};
use crate::layout::{self, Layout, PAGE};
use crate::lock::Lock;
use crate::paging::{CONSTANTS, Error, map};
use crate::shares::Shares;
use crate::{heap, log, start, x86};

struct Disk;

/// How many batches the VMM was given.
static GIVEN: AtomicU64 = AtomicU64::new(0);
/// The one it has now, which stays until it is done with it.
static BATCH: Lock<Vec<u8>> = Lock::new(Vec::new());

/// The bytes of the heap that nothing here may use: [`Shares::work`].
static WORK: AtomicU64 = AtomicU64::new(0);

/// Maps the file under the table `bare`.
pub(crate) fn make(b: &abi::Boot, l: &Layout, bare: u64) -> Result<(), Error> {
    let len = b.store.len.next_multiple_of(PAGE);
    // SAFETY: the tables are new, and nothing else is at these addresses.
    unsafe { map(bare, l.store, b.store.at, len, CONSTANTS) }
}

/// The file, if the VMM keeps one. Without it, units are at hand in memory alone.
pub(crate) fn open(plan: &Plan, shares: Shares) -> Kept<'static> {
    WORK.store(shares.work, Relaxed);
    let file = start::boot().store.at != 0;
    let mut room = Room::of(shares.kept as usize);
    if !file {
        (room.at_hand, room.waiting) = (shares.kept as usize - room.profiles, 0);
    }
    Kept::open(
        &Disk,
        Identity {
            translator: if file { build() } else { 0 },
            plan: plan.id,
            host_features: plan.features.0,
            guest_features: 0,
        },
        room,
    )
}

/// Gives the VMM a little of what is not in the file yet, if its page got nothing more for a while. For a vCPU before it sleeps.
/// Whether there was any. What the while is worth: `cargo bench -p cache --bench again`.
pub(crate) fn rest(kept: &Kept<'_>) -> bool {
    const SECONDS: u64 = 2;
    kept.rest(x86::rdtsc(), SECONDS * start::boot().tsc_hz)
}

/// Gives the VMM what is not in the file yet, and waits until it is there. For the machine's end.
pub(crate) fn finish(kept: &Kept<'_>) {
    /// Other vCPUs may still be adding to it.
    const MOST: usize = 100;
    for _ in 0..MOST {
        let all = kept.save();
        while !Disk.ready() {
            core::hint::spin_loop();
        }
        if all {
            break;
        }
    }
}

/// A number for this build of the monitor, and so of its translator: a digest of its code and constants, in
/// which its place in memory changes nothing.
fn build() -> u32 {
    let [a, b, c, d, ..] = sha256::digest(start::text());
    u32::from_le_bytes([a, b, c, d])
}

impl File for Disk {
    fn size(&self) -> usize {
        start::boot().store.len as usize
    }

    fn read(&self, at: usize, to: &mut [u8]) -> bool {
        let fits = at.checked_add(to.len());
        if fits.is_none_or(|end| end > self.size()) {
            return false;
        }
        let from = (layout::get().store + at as u64) as *const u8;
        // SAFETY: `make` has mapped the file, and these bytes are in it. `to` is not part of it.
        let copy = || unsafe { x86::copy(from, to.as_mut_ptr(), to.len()) };
        counts::part(What::Stored, copy);
        true
    }
}

impl Sink for Disk {
    fn ready(&self) -> bool {
        log::shared().saved.load(Acquire) == GIVEN.load(Relaxed)
    }

    fn append(&self, batch: Vec<u8>) {
        let mut given = BATCH.lock();
        *given = batch;
        let shared = log::shared();
        shared
            .save_at
            .store(heap::physical(given.as_ptr()), Relaxed);
        shared.save_len.store(given.len() as u64, Release);
        GIVEN.fetch_add(1, Relaxed);
        x86::call_vmm(abi::Call::Save);
    }

    fn room(&self) -> bool {
        heap::left() * PAGE > WORK.load(Relaxed)
    }
}
