//! Where the stubs are that replaced words branch to.
//!
//! A branch reaches 128 MiB, so stubs lie among the system's own addresses, in regions of 2 MiB at which it has
//! mapped nothing. Every region begins with pages that each vCPU has its own of: the save area, the registers of EL1
//! behind it, for EL1 alone, and room to finish a stub in. The stubs behind them are all vCPUs', and those of every address space that uses the region.
//!
//! The system may map something there later, and that takes no `TLBI`. So the entries of its page tables that say
//! that there is nothing are watched: their pages are mapped read-only ([`is_watched`]), and before a write to such
//! an entry is done the region is given up for that address space ([`before_write`]). Nothing of a region that was given
//! up is in any vCPU's tables, and no vCPU is inside one of its stubs.
//!
//! Locks are taken in this order: a vCPU's tables, the copies, the regions.
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU64, Ordering::*};

use inplace::{Fate, Guest, LOOP_WORDS, OTHER, Place, Stub, load_through, vet};
use mmu::{Reason, Regime};

use crate::copies::{TRAP, Words};
use crate::lock::Lock;
use crate::memory::{PAGE, Physical};
use crate::start::SLOT;
use crate::{copies, tables, vcpu, way};
use monitor_arm64::MEMORY;

pub(crate) const REGION: u64 = 2 << 20;
/// How far a region's start may be from a page of code: any word there reaches any stub.
const REACH: u64 = (128 << 20) - 2 * REGION;
/// The pages before the first stub, and what they are.
const OWN_PAGES: u64 = 3;
pub(crate) const SAVE: u64 = 0;
pub(crate) const REGISTERS: u64 = PAGE;
pub(crate) const FINISH: u64 = 2 * PAGE;
/// The stubs of all regions together take no more pages than this. Then everything starts anew.
const MOST_PAGES: usize = 16384;

/// Whose addresses these are: the low half by its first table, or EL1's high half, which is one for all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    Kernel,
    Low(u64),
}

impl Owner {
    /// `None`: nothing runs there from stubs.
    pub(crate) fn of(regime: &Regime, va: u64, el0: bool) -> Option<Owner> {
        if !regime.on {
            None
        } else if va >> 63 == 0 {
            regime.low.map(|half| Owner::Low(half.table))
        } else {
            (!el0).then_some(Owner::Kernel)
        }
    }
}

/// A stub, and the address of the word that branches to it.
struct Entry {
    /// The place of its first word in the region, in words.
    at: u32,
    made: Made,
    pc: u64,
}

/// What a stub was made of, to make it again when a vCPU has stopped in it.
pub(crate) enum Made {
    One(u32, Guest),
    /// A load through the other view.
    Through(u32, Guest),
    Loop(Box<Stub<LOOP_WORDS>>),
}

struct Region {
    at: u64,
    pages: Vec<Box<Words>>,
    /// The next stub's place, in words.
    next: u32,
    /// The stubs from this place on are not [`written`] yet.
    fresh: u32,
    /// In the order of their places.
    entries: Vec<Entry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Somebody still looks whether nothing is mapped there.
    Asked,
    Open,
    /// Nothing more of it is mapped. A vCPU may still be on its way out of a stub.
    Closed,
}

/// An address space that uses a region.
struct Use {
    owner: Owner,
    at: u64,
    state: State,
    /// The physical addresses of the entries that say that nothing is mapped there, and of those that led to them:
    /// first ones and lengths.
    watched: Vec<(u64, u64)>,
}

struct Regions {
    all: Vec<Region>,
    uses: Vec<Use>,
    /// Where there was no room, by 128 MiB.
    hopeless: Vec<(Owner, u64)>,
    pages: usize,
    /// The pages that are marked in [`WATCHED`].
    marked: Vec<u64>,
}

static REGIONS: Lock<Regions> = Lock::new(Regions {
    all: Vec::new(),
    uses: Vec::new(),
    hopeless: Vec::new(),
    pages: 0,
    marked: Vec::new(),
});

/// A bit for the regions there are or were, by some bits of their addresses: most vCPUs that stop are in none, and
/// need no lock to find out.
static PLACES: [AtomicU64; 1 << 10] = [const { AtomicU64::new(0) }; 1 << 10];

fn place(va: u64) -> (&'static AtomicU64, u64) {
    let number = va / REGION;
    let word = &PLACES[(number / 64) as usize % PLACES.len()];
    (word, 1 << (number % 64))
}

/// A bit for each page of the system's memory that has a watched entry, for up to 16 GiB of it.
static WATCHED: [AtomicU64; 1 << 16] = [const { AtomicU64::new(0) }; 1 << 16];

fn bit(pa: u64) -> Option<(&'static AtomicU64, u64)> {
    let page = pa.wrapping_sub(MEMORY) / PAGE;
    let word = WATCHED.get(usize::try_from(page / 64).ok()?)?;
    Some((word, 1 << (page % 64)))
}

/// Whether the page at `pa` has an entry that is watched.
pub(crate) fn is_watched(pa: u64) -> bool {
    bit(pa).is_some_and(|(word, bit)| word.load(Acquire) & bit != 0)
}

/// Whether any page of these `len` bytes has one; they are a multiple of 256 KiB, at such a multiple.
pub(crate) fn any_watched(pa: u64, len: u64) -> bool {
    (pa..pa + len)
        .step_by(64 * PAGE as usize)
        .any(|at| bit(at).is_some_and(|(word, _)| word.load(Acquire) != 0))
}

/// The tables, with the addresses of the entries that a walk has read.
struct Recorded(RefCell<Vec<u64>>);

impl mmu::Tables for Recorded {
    fn read(&self, at: u64) -> Option<u64> {
        self.0.borrow_mut().push(at);
        Physical.read(at)
    }
}

/// The entries that say that nothing is mapped in the region at `at`, and those that led to them: first ones, and
/// lengths in bytes. `None`: something is mapped there.
fn free(regime: &Regime, at: u64) -> Option<Vec<(u64, u64)>> {
    let mut watched: Vec<(u64, u64)> = Vec::new();
    let mut va = at;
    while va < at + REGION {
        let read = Recorded(RefCell::new(Vec::new()));
        match mmu::walk(&read, regime, va, false) {
            Err(fault) if fault.reason == Reason::Translation => {
                for entry in read.0.into_inner() {
                    match watched
                        .iter_mut()
                        .find(|(first, len)| (*first..=*first + *len).contains(&entry))
                    {
                        Some((first, len)) => *len = (*len).max(entry + 8 - *first),
                        None => watched.push((entry, 8)),
                    }
                }
                // Below the last level an entry is for 2 MiB at least.
                if fault.level < 3 {
                    break;
                }
                va += PAGE;
            }
            _ => return None,
        }
    }
    Some(watched)
}

/// The address of a region for the code at `page` of `owner`, made if there is none yet. `None`: there is no room, so
/// words that need a stub trap. This vCPU has no lock.
pub(crate) fn near(regime: &Regime, owner: Owner, page: u64) -> Option<u64> {
    if let Some(at) = known(owner, page) {
        return Some(at);
    }
    let place = (owner, page >> 27);
    if REGIONS.lock().hopeless.contains(&place) {
        return None;
    }
    if REGIONS.lock().pages >= MOST_PAGES {
        forget_all();
    }
    let middle = page & !(REGION - 1);
    let candidates = (1..=REACH / REGION).flat_map(|n| {
        [
            middle.wrapping_add(n * REGION),
            middle.wrapping_sub(n * REGION),
        ]
    });
    let usable = |&at: &u64| {
        // The CPU has 48 bits of each half, and one slot is the monitor's.
        let extended = (at << 16) as i64 >> 16 == at as i64;
        // Where only 47 are the system's, the other view is behind the end.
        let same_half = (at ^ page) & (1 << 63 | OTHER) == 0;
        extended && same_half && at != 0 && at >> 39 & 511 != SLOT as u64
    };
    let mut candidates: Vec<u64> = candidates.filter(usable).collect();
    // One that somebody else's stubs are in already, then one far from the code, whose end is likelier to grow.
    {
        let regions = REGIONS.lock();
        let shared = |at: &u64| regions.all.iter().any(|region| region.at == *at);
        candidates.sort_by_key(|at| (!shared(at), at.abs_diff(middle) < REACH / 4));
    }
    // Best is a place whose table there is not even: it changes less often than an entry among others.
    let is_block =
        |entries: &[(u64, u64)]| entries.iter().map(|(_, len)| len / 8).sum::<u64>() <= 4;
    for blocks in [true, false] {
        for &at in &candidates {
            let entries = free(regime, at);
            if entries.is_some_and(|entries| is_block(&entries) == blocks)
                && claim(regime, owner, at)
            {
                return Some(at);
            }
        }
    }
    let mut regions = REGIONS.lock();
    if regions.hopeless.len() == 64 {
        regions.hopeless.clear();
    }
    regions.hopeless.push(place);
    None
}

/// The address of the region that the code at `page` of `owner` uses, if it has room left.
pub(crate) fn known(owner: Owner, page: u64) -> Option<u64> {
    let regions = REGIONS.lock();
    let found = regions
        .uses
        .iter()
        .filter(|one| one.owner == owner && one.at.abs_diff(page) <= REACH)
        .filter(|one| one.state == State::Open);
    let room = |region: &Region| u64::from(region.next) * 4 + PAGE < REGION;
    let has_room = |at: &u64| {
        let mut all = regions.all.iter();
        all.any(|region| region.at == *at && room(region))
    };
    found.map(|one| one.at).find(has_room)
}

/// Watches what says that the region at `at` is free, and takes it if that is still so.
fn claim(regime: &Regime, owner: Owner, at: u64) -> bool {
    let Some(watched) = free(regime, at) else {
        return false;
    };
    {
        let mut regions = REGIONS.lock();
        let taken = |one: &Use| one.owner == owner && one.at == at;
        if regions.uses.iter().any(taken) || !regions.mark(&watched) {
            return false;
        }
        regions.uses.push(Use {
            owner,
            at,
            state: State::Asked,
            watched: watched.clone(),
        });
    }
    // Who writes there asks from now on, and who was about to has done it.
    tables::clear_all();
    let still = free(regime, at).as_ref() == Some(&watched);
    let mut regions = REGIONS.lock();
    let asked = |one: &Use| one.owner == owner && one.at == at && one.state == State::Asked;
    let Some(n) = regions.uses.iter().position(asked) else {
        return false;
    };
    if !still {
        regions.uses.remove(n);
        regions.unmark();
        return false;
    }
    regions.uses[n].state = State::Open;
    if !regions.all.iter().any(|region| region.at == at) {
        let (word, bit) = place(at);
        word.fetch_or(bit, AcqRel);
        regions.all.push(Region {
            at,
            pages: Vec::new(),
            next: (OWN_PAGES * PAGE / 4) as u32,
            fresh: (OWN_PAGES * PAGE / 4) as u32,
            entries: Vec::new(),
        });
    }
    true
}

impl Regions {
    /// Marks the pages of these entries. False: one is not among those that can be, and none may be used.
    fn mark(&mut self, entries: &[(u64, u64)]) -> bool {
        for &(first, len) in entries {
            for page in (first & !(PAGE - 1)..first + len).step_by(PAGE as usize) {
                let Some((word, bit)) = bit(page) else {
                    return false;
                };
                word.fetch_or(bit, AcqRel);
                self.marked.push(page);
            }
        }
        true
    }

    /// Takes the marks off the pages that have no watched entry any more. For a moment too many have one, which costs
    /// time alone.
    fn unmark(&mut self) {
        let before = core::mem::take(&mut self.marked);
        let entries: Vec<_> = self
            .uses
            .iter()
            .flat_map(|one| one.watched.iter().copied())
            .collect();
        self.mark(&entries);
        for page in before {
            if !self.marked.contains(&page)
                && let Some((word, bit)) = bit(page)
            {
                word.fetch_and(!bit, AcqRel);
            }
        }
    }

    /// Lets nobody in any more. Afterwards, without the lock, [`left`] makes sure that all are out.
    fn close(&mut self, which: impl Fn(&Use) -> bool) -> Vec<(Owner, u64)> {
        let which = self.uses.iter_mut().filter(|one| which(one));
        which
            .map(|one| {
                one.state = State::Closed;
                (one.owner, one.at)
            })
            .collect()
    }
}

/// Waits until no vCPU is in the regions that were closed, and forgets that they were used. This vCPU has no lock.
fn left(closed: &[(Owner, u64)]) {
    tables::clear_all();
    vcpu::all_have_left();
    let mut regions = REGIONS.lock();
    regions
        .uses
        .retain(|one| !closed.contains(&(one.owner, one.at)));
    regions.unmark();
}

/// Whether one of these bytes, which are the system's memory, belongs to a watched entry. Then nobody may write them
/// before [`before_write`]. This vCPU has its tables locked until it has written.
pub(crate) fn stops_write(pa: u64, len: u64) -> bool {
    is_watched(pa) && REGIONS.lock().uses.iter().any(|one| one.hit(pa, len))
}

impl Use {
    fn hit(&self, pa: u64, len: u64) -> bool {
        let meets = |&(first, n): &(u64, u64)| pa < first + n && first < pa + len;
        self.watched.iter().any(meets)
    }
}

/// The system is about to write these bytes, of a watched entry. This vCPU has no lock.
pub(crate) fn before_write(pa: u64, len: u64) {
    let closed = REGIONS.lock().close(|one| one.hit(pa, len));
    left(&closed);
}

/// Forgets all regions, and with them all copies, which branch to them. This vCPU has no lock.
fn forget_all() {
    let closed = REGIONS.lock().close(|_| true);
    copies::forget_all();
    left(&closed);
    let mut regions = REGIONS.lock();
    regions.hopeless.clear();
    let kept: Vec<u64> = regions.uses.iter().map(|one| one.at).collect();
    regions.all.retain(|region| kept.contains(&region.at));
    regions.pages = regions.all.iter().map(|region| region.pages.len()).sum();
}

/// Writes `stub`, which `made` is, for the word at `pc` into the region at `at`, and gives the branch to it. `None`: it has no room,
/// or is too far away. No CPU may run it before [`written`].
pub(crate) fn add<const N: usize>(at: u64, pc: u64, stub: &Stub<N>, made: Made) -> Option<u32> {
    let mut regions = REGIONS.lock();
    let mut pages = 0;
    let region = regions.all.iter_mut().find(|region| region.at == at)?;
    let words_a_page = PAGE as usize / 4;
    // A stub is on one page, so that one fault maps it.
    let mut first = region.next as usize;
    if first % words_a_page + stub.len() > words_a_page {
        first = first.next_multiple_of(words_a_page);
    }
    let own = OWN_PAGES as usize * words_a_page;
    if first + stub.len() > (REGION / 4) as usize {
        return None;
    }
    while region.pages.len() * words_a_page < first + stub.len() - own {
        region
            .pages
            .push(Box::new(Words([TRAP; PAGE as usize / 4])));
        pages += 1;
    }
    let place = Place {
        at: at + first as u64 * 4,
        of: pc,
        save: at,
    };
    let branch = inplace::branch(place.at.wrapping_sub(pc) as i64)?;
    let page = &mut region.pages[(first - own) / words_a_page];
    let to = &mut page.0[(first - own) % words_a_page..][..stub.len()];
    for (index, to) in to.iter_mut().enumerate() {
        *to = stub.word(index, &place)?;
    }
    region.entries.push(Entry {
        at: first as u32,
        made,
        pc,
    });
    region.next = (first + stub.len()) as u32;
    regions.pages += pages;
    Some(branch)
}

/// All stubs that were added to the region at `at` can be run after the next [`way::fetch_again`].
pub(crate) fn written(at: u64) {
    let mut regions = REGIONS.lock();
    let Some(region) = regions.all.iter_mut().find(|region| region.at == at) else {
        return;
    };
    let words_a_page = PAGE as usize / 4;
    let own = OWN_PAGES as usize * words_a_page;
    let (mut from, to) = (region.fresh as usize - own, region.next as usize - own);
    region.fresh = region.next;
    while from < to {
        let end = to.min((from + 1).next_multiple_of(words_a_page));
        let page = &region.pages[from / words_a_page];
        let words = &page.0[from % words_a_page..][..end - from];
        // SAFETY: the monitor's own memory.
        unsafe { way::written(words.as_ptr().cast(), size_of_val(words)) };
        from = end;
    }
}

/// Where a vCPU is in a stub.
pub(crate) struct Inside {
    pub(crate) stub: Box<Stub<LOOP_WORDS>>,
    /// The number of the word it is at.
    pub(crate) index: usize,
    /// The address of the word that the stub is for, or of the loop.
    pub(crate) of: u64,
    /// The region's.
    pub(crate) region: u64,
    /// Whether it is still in use.
    pub(crate) open: bool,
}

/// The stub that `pc` of `owner` is in.
pub(crate) fn stub_at(owner: Owner, pc: u64) -> Option<Inside> {
    let (word, bit) = place(pc);
    if word.load(Acquire) & bit == 0 {
        return None;
    }
    let regions = REGIONS.lock();
    let at = pc & !(REGION - 1);
    let mut uses = regions.uses.iter();
    let one = uses.find(|one| one.owner == owner && one.at == at)?;
    let region = regions.all.iter().find(|region| region.at == at)?;
    let offset = ((pc - region.at) / 4) as u32;
    let after = region.entries.partition_point(|entry| entry.at <= offset);
    let entry = region.entries[..after].last()?;
    let stub = match &entry.made {
        Made::Loop(stub) => stub.clone(),
        Made::Through(word, guest) => Box::new(load_through(*word, guest, entry.pc)?.widened()?),
        Made::One(word, guest) => match vet(*word, guest) {
            Fate::Stub(stub) => Box::new(stub.widened()?),
            _ => return None,
        },
    };
    let index = (offset - entry.at) as usize;
    (index < stub.len()).then_some(Inside {
        stub,
        index,
        of: entry.pc,
        region: at,
        open: one.state == State::Open,
    })
}

/// Whether `owner` uses the region at `at`. While this vCPU has its tables locked that stays so.
pub(crate) fn is_open(owner: Owner, at: u64) -> bool {
    let regions = REGIONS.lock();
    let open = |one: &Use| one.owner == owner && one.at == at && one.state == State::Open;
    regions.uses.iter().any(open)
}

/// The physical address of the page of stubs at `va` for `owner`, if there is one. This vCPU has its tables locked.
pub(crate) fn page(owner: Owner, va: u64) -> Option<u64> {
    let (word, bit) = place(va);
    let at = va & !(REGION - 1);
    if word.load(Acquire) & bit == 0 || !is_open(owner, at) {
        return None;
    }
    let regions = REGIONS.lock();
    let region = regions.all.iter().find(|region| region.at == at)?;
    let page = ((va - at) / PAGE).checked_sub(OWN_PAGES)?;
    let words = region.pages.get(page as usize)?;
    Some(words.physical())
}
