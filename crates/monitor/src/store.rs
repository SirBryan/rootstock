//! The translation file (docs/interfaces.md, section 7): how what is wanted of it comes into our memory, and the lists of what the VMM is to
//! write. If there is none, it is an empty one that stays so.
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering::*};

use abi::{Do, ITEMS, Item};
use cache::store::{Act, Begins, Fetched, Host, Identity, Kept, Miss, Part, Room, Sink};
use state::Plan;
use xlate::{MadeBy, Maker};

use crate::counts::{self, What};
use crate::layout::PAGE;
use crate::lock::Lock;
use crate::shares::Shares;
use crate::{apart, better, heap, hearing, log, noted, patience, start, x86};

/// Of the file no more than this is used.
const STORE_MAX: u64 = 64 << 30;

struct Disk;

static FILE: Fetched<Disk> = Fetched::new(Disk, patience::WAITS);

/// The one it has now, which stays until it is done with it.
static LIST: Lock<List> = Lock::new(List {
    items: Vec::new(),
    writes: Vec::new(),
    is_whole: true,
});

struct List {
    items: Vec<Item>,
    /// The bytes that they name.
    writes: Vec<Vec<u8>>,
    /// Every write is among them.
    is_whole: bool,
}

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

/// The bytes of the heap that are to stay free for units being made.
#[cfg(feature = "selftest")]
pub(crate) fn work() -> u64 {
    WORK.load(Relaxed)
}

/// The file, if the VMM keeps one. Without it, units are at hand in memory alone.
// This and `made` by themselves: each needs some 3 KiB of stack, and inlined into the caller they would be one frame.
#[inline(never)]
pub(crate) fn open(plan: &Plan, shares: Shares, begins: Begins) -> &'static Kept<'static> {
    Box::leak(Box::new(made(plan, shares, begins)))
}

#[inline(never)]
fn made(plan: &Plan, shares: Shares, begins: Begins) -> Kept<'static> {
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
        let others = room.profiles + room.entries;
        (room.at_hand, room.waiting) = (shares.kept as usize - others, 0);
    }
    let MadeBy {
        sources,
        settings,
        cpu,
    } = Maker::new(plan.clone()).made_by();
    better::MADE_BY.store(sources ^ settings ^ cpu, Relaxed);
    let kept = Kept::open_for(
        begins,
        &FILE,
        Identity {
            units: sources,
            settings,
            cpu,
            guest: 0,
        },
        room,
        patience::WAITS,
    );
    log::log!(
        "monitor: units are made by {sources:016x}; the translation file: {}",
        kept.found()
    );
    kept
}

/// One of a machine without a file.
#[cfg(all(feature = "selftest", feature = "checks"))]
pub(crate) fn empty() -> Kept<'static> {
    let nobodys = Identity {
        units: 0,
        settings: 0,
        cpu: 0,
        guest: 0,
    };
    Kept::open_for(
        Begins::Anew,
        &FILE,
        nobodys,
        Room::of(1 << 20),
        patience::WAITS,
    )
}

/// Gives the VMM a little of what is not in the file yet, if its page got nothing more for a while. For a vCPU before it sleeps.
/// Whether there was any. What the while is worth: `cargo timed -p cache --bench again`.
pub(crate) fn rest(kept: &Kept<'_>) -> bool {
    const SECONDS: u64 = 2;
    tell_of_the_start();
    kept.rest(x86::rdtsc(), SECONDS * start::boot().tsc_hz)
}

/// Says once what came of the looks into the file in the first minute, which are what a user waits for.
fn tell_of_the_start() {
    static TOLD: AtomicBool = AtomicBool::new(false);
    static SINCE: AtomicU64 = AtomicU64::new(0);
    const MINUTE: u64 = 60_000_000;
    if TOLD.load(Relaxed) || start::boot().store_len == 0 {
        return;
    }
    let now = Disk.now();
    // Another vCPU's time may be the later one.
    let since = SINCE.try_update(Relaxed, Relaxed, |since| (since == 0).then_some(now));
    if since.is_err_and(|since| now.saturating_sub(since) > MINUTE) && !TOLD.swap(true, Relaxed) {
        let counts = FILE.counts();
        log::log!("monitor: of the translation file in the first minute: {counts:?}");
    }
}

/// The stubs that led over 2 GiB away as a unit was made: of a program's own, and of the libraries that all programs have.
static FAR: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Notes one, for the log. If a kernel didn't map its libraries for all programs, their units would know no such way, and nothing else would
/// say so.
pub(crate) fn far(is_shared: bool) {
    FAR[usize::from(is_shared)].fetch_add(1, Relaxed);
}

/// Gives the VMM what is not in the file yet, and waits until it is there. For the machine's end.
pub(crate) fn finish(kept: &Kept<'_>) {
    /// Another vCPU may be making a batch, and where the host has fewer CPUs than work it may have to wait for one with that. Until it has
    /// handed its batch over, this one can hand over none, and what a short machine has made is mostly here still. In microseconds.
    const MOST: u64 = 2_000_000;
    /// After so long it goes there without what the disk is late with. One read has taken over two seconds, where many wrote to the same disks.
    const PATIENT: u64 = 500_000;
    let since = Disk.now();
    let mut hurries = false;
    let all = loop {
        let all = kept.save();
        // It may wait for this one's TLB with that.
        apart::flush();
        #[expect(
            clippy::disallowed_methods,
            reason = "at the machine's end, for the VMM"
        )]
        while !FILE.ready() {
            core::hint::spin_loop();
        }
        let took = Disk.now() - since;
        if all || took > MOST {
            break all;
        }
        if took > PATIENT && !hurries {
            log::log!(
                "monitor: the translation file is late with something, and what is new goes there without it"
            );
            kept.wait_no_more();
            hurries = true;
        }
        // What it needs of the file may be on its way.
        Disk.pause(Disk.now() + 1000);
    };
    if !all {
        log::log!("monitor: NOT ALL units are in the translation file");
    }
    let (counts, tally) = (FILE.counts(), kept.tally());
    log::log!("monitor: of the translation file: {counts:?}, {tally:?}");
    let [own, shared] = FAR.each_ref().map(|count| count.load(Relaxed));
    log::log!(
        "monitor: stubs that lead over 2 GiB away: {shared} in libraries, which go straight there, {own} in programs, which ask"
    );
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

/// One read, of a part or some of it.
struct Read {
    part: usize,
    /// Where it goes in our memory, and where it is in the file.
    at: u64,
    from: u64,
    len: u64,
}

impl Read {
    /// Those of one part. What is longer than a read may be takes several, and what lies in several places of our memory does.
    fn all(n: usize, part: &mut Part) -> Vec<Read> {
        let mut all = Vec::new();
        let mut from = part.at as u64;
        for (at, len) in heap::parts(part.bytes.as_mut_ptr(), part.bytes.len() as u64) {
            for start in (0..len).step_by(LONGEST) {
                all.push(Read {
                    part: n,
                    at: at + start,
                    from: from + start,
                    len: (len - start).min(LONGEST as u64),
                });
            }
            from += len;
        }
        all
    }
}

impl Disk {
    /// False: there was no place for them.
    fn read(parts: &mut [Part], reads: &[Read]) -> bool {
        let places = Places::take(reads.len());
        if let Some(places) = &places {
            for (place, read) in (0..).zip(reads) {
                let item = Item {
                    what: Do::Read as u32,
                    at: read.at,
                    to: read.from,
                    len: read.len,
                    ..Item::default()
                };
                places.put(place, item);
            }
            places.read(reads.len() as u32);
        }
        for (place, read) in (0..).zip(reads) {
            let had = places.as_ref().map(|places| places.done(place));
            let part = &mut parts[read.part];
            part.had = part.had.and(had.unwrap_or(Err(Miss::Late)));
        }
        places.is_some()
    }
}

impl Host for Disk {
    fn size(&self) -> usize {
        start::boot().store_len.min(STORE_MAX) as usize
    }

    fn fetch(&self, parts: &mut [Part]) -> bool {
        let late = parts.iter_mut().enumerate();
        let late = late.filter(|(_, part)| part.is_late());
        // A part has come only if all of its reads have.
        let reads: Vec<Read> = late.flat_map(|(n, part)| Read::all(n, part)).collect();
        for part in parts.iter_mut().filter(|part| part.is_late()) {
            part.had = Ok(());
        }
        let mut is_asked = true;
        let read = || {
            for some in reads.chunks(AT_ONCE) {
                is_asked &= Disk::read(parts, some);
            }
        };
        counts::part(What::Stored, || {
            hearing::during(hearing::What::File, read);
        });
        is_asked
    }

    #[expect(clippy::disallowed_methods, reason = "for microseconds")]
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
        let mut writes = list
            .items
            .iter()
            .filter(|item| item.what == Do::Write as u32);
        list.is_whole && writes.all(|item| item.done.load(Relaxed) == 1)
    }

    fn hand(&self, acts: Vec<Act>) {
        let mut list = LIST.lock();
        let List {
            items,
            writes,
            is_whole,
        } = &mut *list;
        items.clear();
        writes.clear();
        *is_whole = true;
        let item = |what: Do, at, to, len| Item {
            what: what as u32,
            at,
            to,
            len,
            ..Item::default()
        };
        let mut left = acts.len();
        for act in acts {
            left -= 1;
            let (what, range) = match act {
                Act::Write { to, bytes } => {
                    let parts = || heap::parts(bytes.as_ptr(), bytes.len() as u64);
                    // Its frames may lie apart. If there is no room to name them all it isn't written, as if the disk had failed.
                    if (items.len() + parts().count() + left) as u64 > ITEMS {
                        *is_whole = false;
                        continue;
                    }
                    let mut to = to as u64;
                    for (at, len) in parts() {
                        items.push(item(Do::Write, at, to, len));
                        to += len;
                    }
                    writes.push(bytes);
                    continue;
                }
                Act::GiveBack(range) => (Do::GiveBack, range),
                Act::ReadAhead(range) => (Do::ReadAhead, range),
            };
            items.push(item(what, 0, range.start as u64, range.len() as u64));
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

    /// Half of what units are made in stays free, whatever all vCPUs read at once. Four of them once had 19 pieces of half a MiB each, with
    /// 45 MiB for all that the monitor keeps, and 1.6 MiB were left.
    fn memory(&self, len: usize) -> Option<Vec<u8>> {
        zeros(len, WORK.load(Relaxed) / 2)
    }
}

/// So many zeros, if at least `spare` bytes of the heap are still free with them.
pub(crate) fn zeros(len: usize, spare: u64) -> Option<Vec<u8>> {
    /// One at a time, or all would see the same room.
    static ONE: Lock<()> = Lock::new(());
    let mut bytes = Vec::new();
    {
        let _one = ONE.lock();
        if heap::left() * PAGE < spare + image::rounded(len) as u64 {
            return None;
        }
        bytes.try_reserve_exact(len).ok()?;
    }
    bytes.resize(len, 0);
    Some(bytes)
}

/// Whether the heap has twice as much as is for what is made for a moment: for whoever can do without, and stands back where vCPUs need the
/// memory. The checks do, which make every unit once more on each vCPU, and what is done in idle time.
pub(crate) fn has_room_to_spare() -> bool {
    heap::left() * PAGE > 2 * WORK.load(Relaxed)
}
