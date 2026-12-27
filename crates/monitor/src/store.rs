//! The translation file (docs/interfaces.md, section 7), where the VMM shows it as it is, and the lists of what the VMM is to do with
//! it. If there is none, it is an empty one that stays so.
//!
//! The whole file turns to zeros if its disk fails, at any moment. So it is only ever copied, as raw bytes, and
//! `cache` checks the copy.
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering::*};

use abi::{Do, Item};
use cache::store::{Act, File, Identity, Kept, Room, Sink};
use state::Plan;
use xlate::{MadeBy, Maker};

use crate::counts::{self, What};
use crate::layout::{self, Layout, PAGE, STORE_MAX};
use crate::lock::Lock;
use crate::paging::{CONSTANTS, Error, map};
use crate::shares::Shares;
use crate::{heap, log, noted, start, x86};

struct Disk;

/// How many lists the VMM was given.
static GIVEN: AtomicU64 = AtomicU64::new(0);
/// The one it has now, which stays until it is done with it, and the bytes that it names.
static LIST: Lock<(Vec<Item>, Vec<Vec<u8>>)> = Lock::new((Vec::new(), Vec::new()));

/// The bytes of the heap that nothing here may use: [`Shares::work`].
static WORK: AtomicU64 = AtomicU64::new(0);

/// Whether as much of the heap stays free as it has to, if so many bytes are taken for what can be done without.
pub(crate) fn leaves(bytes: u64) -> bool {
    heap::left() * PAGE > WORK.load(Relaxed) + bytes
}

/// Maps the file under the table `bare`.
pub(crate) fn make(b: &abi::Boot, l: &Layout, bare: u64) -> Result<(), Error> {
    let len = b.store.len.min(STORE_MAX);
    // SAFETY: the tables are new, and nothing else is at these addresses.
    unsafe { map(bare, l.store, b.store.at, len, CONSTANTS) }
}

/// The file, if the VMM keeps one. Without it, units are at hand in memory alone.
pub(crate) fn open(plan: &Plan, shares: Shares) -> Kept<'static> {
    WORK.store(shares.work, Relaxed);
    let file = start::boot().store.at != 0;
    let mut room = Room::of(shares.kept as usize);
    if file {
        noted::begin();
    } else {
        (room.at_hand, room.waiting) = (shares.kept as usize - room.profiles, 0);
    }
    let MadeBy {
        sources,
        settings,
        cpu,
    } = Maker::new(plan.clone()).made_by();
    let kept = Kept::open(
        &Disk,
        Identity {
            units: sources,
            settings,
            cpu,
            guest: 0,
        },
        room,
    );
    log::log!(
        "monitor: units are made by {sources:016x}; the translation file: {}",
        kept.found()
    );
    kept
}

/// Gives the VMM a little of what is not in the file yet, if its page got nothing more for a while. For a vCPU before it sleeps.
/// Whether there was any. What the while is worth: `cargo timed -p cache --bench again`.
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

impl File for Disk {
    fn size(&self) -> usize {
        start::boot().store.len.min(STORE_MAX) as usize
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

    fn took(&self) -> bool {
        let list = LIST.lock();
        let writes = list.0.iter().filter(|item| item.what == Do::Write as u32);
        writes.into_iter().all(|item| item.done.load(Relaxed) == 1)
    }

    fn hand(&self, acts: Vec<Act>) {
        let mut list = LIST.lock();
        let (items, writes) = &mut *list;
        items.clear();
        writes.clear();
        for act in acts {
            let (what, at, range) = match act {
                Act::Write { to, bytes } => {
                    let (at, end) = (heap::physical(bytes.as_ptr()), to + bytes.len());
                    writes.push(bytes);
                    (Do::Write, at, to..end)
                }
                Act::GiveBack(range) => (Do::GiveBack, 0, range),
                Act::ReadAhead(range) => (Do::ReadAhead, 0, range),
            };
            items.push(Item {
                what: what as u32,
                at,
                to: range.start as u64,
                len: range.len() as u64,
                ..Item::default()
            });
        }
        assert!(items.len() as u64 <= abi::ITEMS);
        if items.is_empty() {
            return;
        }
        let shared = log::shared();
        shared
            .save_at
            .store(heap::physical(items.as_ptr().cast()), Relaxed);
        shared.save_len.store(items.len() as u64, Release);
        GIVEN.fetch_add(1, Relaxed);
        x86::call_vmm(abi::Call::Save);
    }

    fn room(&self) -> bool {
        leaves(0)
    }
}

/// Whether the heap has twice as much as is for what is made for a moment: for whoever can do without, and stands back where vCPUs need the
/// memory. The checks do, which make every unit once more on each vCPU, and what is done in idle time.
pub(crate) fn has_room_to_spare() -> bool {
    heap::left() * PAGE > 2 * WORK.load(Relaxed)
}
