//! The translation file (docs/interfaces.md, section 7): how what is wanted of it comes into our memory, and the lists of what the VMM is to
//! write. If there is none, it is an empty one that stays so.
use alloc::vec::Vec;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering::*};

use abi::{Do, ITEMS, Item};
use cache::store::{Act, Fetched, Host, Identity, Kept, Miss, Part, Room, Sink};
use state::Plan;
use xlate::{MadeBy, Maker};

use crate::counts::{self, What};
use crate::layout::PAGE;
use crate::lock::Lock;
use crate::shares::Shares;
use crate::{heap, hearing, log, noted, start, x86};

/// Of the file no more than this is used.
const STORE_MAX: u64 = 64 << 30;

struct Disk;

static FILE: Fetched<Disk> = Fetched::new(Disk);

/// The one it has now, which stays until it is done with it, and the bytes that it names.
static LIST: Lock<(Vec<Item>, Vec<Vec<u8>>)> = Lock::new((Vec::new(), Vec::new()));

/// The [`ITEMS`] places for reads, in the heap for ever, and those of them that a vCPU has just now.
static PLACES: AtomicPtr<Item> = AtomicPtr::new(null_mut());
static TAKEN: AtomicU64 = AtomicU64::new(0);
const _: () = assert!(ITEMS == u64::BITS as u64);
/// One vCPU has so many at most: a page has fewer records, nearly always.
const AT_ONCE: usize = 16;
/// A read has so many bytes at most.
const LONGEST: usize = 1 << 20;

/// The bytes of the heap that nothing here may use: [`Shares::work`].
static WORK: AtomicU64 = AtomicU64::new(0);

/// Whether as much of the heap stays free as it has to, if so many bytes are taken for what can be done without.
pub(crate) fn leaves(bytes: u64) -> bool {
    heap::left() * PAGE > WORK.load(Relaxed) + bytes
}

/// The file, if the VMM keeps one. Without it, units are at hand in memory alone.
pub(crate) fn open(plan: &Plan, shares: Shares) -> Kept<'static> {
    WORK.store(shares.work, Relaxed);
    let mut room = Room::of(shares.kept as usize);
    if start::boot().store_len != 0 {
        noted::begin();
        let places: Vec<Item> = (0..ITEMS).map(|_| Item::default()).collect();
        let places = places.leak().as_mut_ptr();
        PLACES.store(places, Relaxed);
        let shared = log::shared();
        shared
            .reads_at
            .store(heap::physical(places.cast()), Relaxed);
    } else {
        (room.at_hand, room.waiting) = (shares.kept as usize - room.profiles, 0);
    }
    let MadeBy {
        sources,
        settings,
        cpu,
    } = Maker::new(plan.clone()).made_by();
    let kept = Kept::open(
        &FILE,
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
    /// Another vCPU may be making a batch, and where the host has fewer CPUs than work it may have to wait for one with that. Until it has
    /// handed its batch over, this one can hand over none, and what a short machine has made is mostly here still. In microseconds.
    const MOST: u64 = 2_000_000;
    let until = Disk.now() + MOST;
    let all = loop {
        let all = kept.save();
        while !FILE.ready() {
            core::hint::spin_loop();
        }
        if all || Disk.now() > until {
            break all;
        }
        // What it needs of the file may be on its way.
        Disk.pause(Disk.now() + 1000);
    };
    if !all {
        log::log!("monitor: NOT ALL units are in the translation file");
    }
    let (counts, tally) = (FILE.counts(), kept.tally());
    log::log!("monitor: of the translation file: {counts:?}, {tally:?}");
}

/// What came of what was looked for in the file.
#[cfg(feature = "counts")]
pub(crate) fn counts() -> cache::store::Counts {
    FILE.counts()
}

/// Some places beside each other that this vCPU alone has.
struct Places {
    first: u32,
    count: u32,
}

impl Places {
    /// `None`: others have too many just now.
    fn take(count: usize) -> Option<Places> {
        let count = count as u32;
        let its = u64::MAX >> (u64::BITS - count);
        let first = |taken: u64| (0..=u64::BITS - count).find(|first| taken & its << first == 0);
        let take = |taken| Some(taken | its << first(taken)?);
        let taken = TAKEN.try_update(Acquire, Relaxed, take).ok()?;
        first(taken).map(|first| Places { first, count })
    }

    fn at(&self, n: u32) -> *mut Item {
        assert!(n < self.count);
        PLACES.load(Relaxed).wrapping_add((self.first + n) as usize)
    }

    fn put(&self, n: u32, item: Item) {
        // SAFETY: there is a file, so there are places, and this is one of them. The VMM looks there only during a call of ours.
        unsafe { self.at(n).write(item) };
    }

    /// Has the VMM do the first ones.
    fn read(&self, count: u32) {
        x86::call_vmm_with(abi::Call::Read as u32 | self.first << 8 | count << 16);
    }

    /// What it says of one.
    fn done(&self, n: u32) -> Result<(), Miss> {
        // SAFETY: as in `put`, and it holds an item.
        let item = unsafe { &*self.at(n) };
        match item.done.load(Acquire) {
            1 => Ok(()),
            3 => Err(Miss::Late),
            _ => Err(Miss::Gone),
        }
    }
}

impl Drop for Places {
    fn drop(&mut self) {
        let its = u64::MAX >> (u64::BITS - self.count) << self.first;
        TAKEN.fetch_and(!its, Release);
    }
}

impl Disk {
    /// Has some reads done, each of a part from a byte of it on.
    fn read(parts: &mut [Part], reads: &[(usize, usize)]) {
        let places = Places::take(reads.len());
        if let Some(places) = &places {
            for (place, &(n, start)) in (0..).zip(reads) {
                let part = &mut parts[n];
                let len = LONGEST.min(part.bytes.len() - start);
                let to = &mut part.bytes[start..start + len];
                let item = Item {
                    what: Do::Read as u32,
                    at: heap::physical(to.as_mut_ptr()),
                    to: (part.at + start) as u64,
                    len: len as u64,
                    ..Item::default()
                };
                places.put(place, item);
            }
            places.read(reads.len() as u32);
        }
        for (place, &(n, _)) in (0..).zip(reads) {
            let had = places.as_ref().map(|places| places.done(place));
            let part = &mut parts[n];
            part.had = part.had.and(had.unwrap_or(Err(Miss::Late)));
        }
    }
}

impl Host for Disk {
    fn size(&self) -> usize {
        start::boot().store_len.min(STORE_MAX) as usize
    }

    fn fetch(&self, parts: &mut [Part]) {
        let late = parts.iter().enumerate().filter(|(_, part)| part.is_late());
        // What is longer than a read may be takes several, and has come only if they all have.
        let reads = late.flat_map(|(n, part)| {
            let starts = (0..part.bytes.len()).step_by(LONGEST);
            starts.map(move |start| (n, start))
        });
        let reads: Vec<(usize, usize)> = reads.collect();
        for part in parts.iter_mut().filter(|part| part.is_late()) {
            part.had = Ok(());
        }
        let read = || {
            for some in reads.chunks(AT_ONCE) {
                Disk::read(parts, some);
            }
        };
        counts::part(What::Stored, || {
            hearing::during(hearing::What::File, read);
        });
    }

    fn pause(&self, until: u64) {
        let look = || {
            while self.now() < until {
                core::hint::spin_loop();
            }
        };
        counts::part(What::Stored, look);
    }

    fn now(&self) -> u64 {
        x86::rdtsc() / (start::boot().tsc_hz / 1_000_000).max(1)
    }

    fn ready(&self) -> bool {
        let shared = log::shared();
        shared.saved.load(Acquire) == shared.given.load(Relaxed)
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
        assert!(items.len() as u64 <= ITEMS);
        if items.is_empty() {
            return;
        }
        let shared = log::shared();
        shared
            .save_at
            .store(heap::physical(items.as_ptr().cast()), Relaxed);
        shared.save_len.store(items.len() as u64, Release);
        shared.given.fetch_add(1, SeqCst);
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
