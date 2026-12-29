//! The page tables that guest code runs on: each vCPU has its own.
//!
//! The CPU sees both of the guest's levels as EL0, so each address space has a set of tables for either,
//! with what that level may touch. Only the high half of EL1 is one for all spaces, as a kernel's is.
//! Everything here comes from the guest's own tables, at an access that faulted, and can be thrown away at
//! any time.
//!
//! A page has one of two forms: the memory itself, or a copy of its code ([`copies`](crate::copies)), which can be
//! run and not read. The stubs of loads that have hit a copy use another address, where the memory itself is
//! ([`other_view`]).
//!
//! A vCPU looks into the guest's tables, and maps or accesses what it found, with its own tables locked
//! ([`of`]). So a `TLBI` or an `IC` that takes the mappings out of every vCPU's tables ([`all`]) leaves nothing
//! behind that was found before it. Only the owner frees tables: the others' CPUs may be walking them.
use alloc::alloc::{alloc_zeroed, dealloc};
use alloc::vec::Vec;
use core::alloc::Layout;
use core::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

use inplace::{EDGE, OTHER};
use mmu::{Leaf, Op, Regime};

use crate::lock::Lock;
use crate::memory::{PAGE, Rights};
use crate::start::{self, CPUS, HERE, SLOT};
use crate::way::Forgotten;
use crate::{log, regions, way};

/// An address space, for one of the guest's levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) el0: bool,
    /// EL1 without what EL0 may touch.
    pan: bool,
    asid: u16,
    /// The guest's first table of the low half; `u64::MAX` with its MMU off.
    table: u64,
}

impl Key {
    pub(crate) fn new(regime: &Regime, rights: Rights) -> Key {
        Key {
            el0: rights.user,
            pan: rights.pan && !rights.user,
            asid: regime.asid,
            table: if regime.on {
                regime.low.map_or(0, |half| half.table)
            } else {
                u64::MAX
            },
        }
    }
}

const VALID: u64 = 1;
/// Of a table's descriptor, and of a page's.
const TABLE: u64 = 1 << 1;
/// EL0 may load.
const USER: u64 = 1 << 6;
const READ_ONLY: u64 = 1 << 7;
/// Normal memory, shared by all CPUs, accessed, of one address space, never run by EL1.
const MEMORY: u64 = 3 << 8 | 1 << 10 | 1 << 11 | 1 << 53;
/// In its place for what is no memory: accesses in order, each as it was asked for.
const DEVICE: u64 = 1 << 2 | MEMORY;
const NEVER_RUNS: u64 = 1 << 54;
/// A bit that the CPU leaves to us: the system's own page, which can be run.
const ITSELF: u64 = 1 << 55;
/// Another: the system says that the mapping is global. For the CPU none is, as each program's tables are apart.
const GLOBAL: u64 = 1 << 56;
const ADDRESS: u64 = 0x0000_ffff_ffff_f000;

const BLOCK_BITS: u32 = 21;
/// The guest's largest page. What is dropped is never less.
const LEAST: u64 = 1 << 16;
const FRAME: Layout = match Layout::from_size_align(PAGE as usize, PAGE as usize) {
    Ok(layout) => layout,
    Err(_) => unreachable!(),
};
const SETS: usize = 32;
/// The guest's mappings larger than [`LEAST`] that something here is a part of. With more, all goes.
const LARGE: usize = 1024;
/// So many of a vCPU's frames the kernel's half always leaves to programs, or half of all if that is less. As on x86-64: `mmu`'s
/// `Shadow` says why.
const LOW_FRAMES: usize = 1024;
/// The most frames that one mapping or a new set takes: a table of each level below the root, or two roots.
const AT_ONCE: usize = 3;

/// The frames that each vCPU may have for tables: a quarter of the monitor's memory is for those of all. A macOS kernel's half
/// alone comes to 5,500, 21 MiB.
fn most() -> usize {
    let boot = start::boot();
    (boot.own / 4 / boot.cpus.max(1) / PAGE) as usize
}

/// A table: 512 entries, at an address of the monitor's.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Frame(u64);

impl Frame {
    fn new() -> Frame {
        // SAFETY: the layout has a size.
        let at = unsafe { alloc_zeroed(FRAME) };
        if at.is_null() {
            log::crash(format_args!("no memory for page tables"));
        }
        Frame(at.addr() as u64)
    }

    fn physical(self) -> u64 {
        self.0 - HERE
    }

    fn entry(self, index: u64) -> &'static AtomicU64 {
        let at = (self.0 + index % 512 * 8) as *mut u64;
        // SAFETY: inside the frame. The CPU's walks read it at any time, and so it is only accessed as an
        // atomic. Nobody keeps an entry beyond the call that asked for it.
        unsafe { AtomicU64::from_ptr(at) }
    }

    /// Of a table's descriptor.
    fn under(entry: u64) -> Frame {
        Frame((entry & ADDRESS) + HERE)
    }

    /// Gives back the frame, and with `level` those below it, and says how many, once no walk can come to them any more. The
    /// monitor's own slot is not among them.
    fn free(self, level: u32, _: &Forgotten) -> usize {
        fn all(frame: Frame, level: u32) -> usize {
            let mut count = 1;
            if level > 1 {
                for index in 0..512 {
                    let entry = frame.entry(index).load(Relaxed);
                    let own = level == 4 && index as usize == SLOT && entry == start::slot();
                    if entry & (VALID | TABLE) == VALID | TABLE && !own {
                        count += all(Frame::under(entry), level - 1);
                    }
                }
            }
            // SAFETY: it came from `new`, and no table leads to it any more.
            unsafe { dealloc(frame.0 as *mut u8, FRAME) };
            count
        }
        all(self, level)
    }
}

fn shift(level: u32) -> u32 {
    12 + 9 * (level - 1)
}

const fn global(leaf: &Leaf) -> u64 {
    if leaf.allows.global { GLOBAL } else { 0 }
}

fn is_high(va: u64) -> bool {
    va >> 63 != 0
}

/// Where the page of `va` can be read whatever is at `va`, if the system's addresses have 47 bits at most. `None`: such loads
/// are done by hand.
pub(crate) fn other_view(va: u64) -> Option<u64> {
    let at = va ^ OTHER;
    let is_ours = is_high(at) && at >> 39 & 511 == SLOT as u64;
    (!is_ours && !is_edge(va)).then_some(at)
}

/// Whether a stub's load that should fault or read elsewhere could end up here: see [`EDGE`]. With another view, these pages are
/// mapped in neither.
pub(crate) fn is_edge(va: u64) -> bool {
    let at = va & (OTHER - 1);
    !(EDGE..OTHER - EDGE).contains(&at)
}

struct Set {
    key: Key,
    low: Frame,
    high: Frame,
    /// When it was last put to use.
    used: u64,
}

static EVERY: [Lock<Option<Tables>>; CPUS] = [const { Lock::new(None) }; CPUS];

/// vCPU `number` has tables from now on.
pub(crate) fn begin(number: usize) {
    *EVERY[number].lock() = Some(Tables::new(number));
}

/// Works on the tables of vCPU `number`, which is this one, with all others kept off.
pub(crate) fn of<T>(number: usize, work: impl FnOnce(&mut Tables) -> T) -> T {
    match &mut *EVERY[number].lock() {
        Some(tables) => work(tables),
        None => log::crash(format_args!("vCPU {number} has no tables")),
    }
}

/// Whether EL1's tables have nothing in the low half that programs may not touch: then a plain access of the kernel's
/// there has a program's rights too, as LDTR and STTR ask.
static PROGRAMS_ALONE: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_kernel_kept_out() -> bool {
    PROGRAMS_ALONE.load(Acquire)
}

/// Keeps the kernel's own pages out of the low half from now on: it is the monitor that accesses them. A kernel has
/// some there while it starts, before its first LDTR.
pub(crate) fn keep_kernel_out() {
    PROGRAMS_ALONE.store(true, Release);
    clear_all();
}

/// Works on the tables of every vCPU, one after the other.
pub(crate) fn all(mut work: impl FnMut(&mut Tables)) {
    for one in &EVERY {
        if let Some(tables) = &mut *one.lock() {
            work(tables);
        }
    }
}

/// Takes every mapping out of every vCPU's tables.
pub(crate) fn clear_all() {
    all(|tables| {
        tables.clear();
    });
}

pub(crate) struct Tables {
    /// The place in it is a part of the space's number for the TLB.
    sets: [Option<Set>; SETS],
    now: usize,
    /// The one before `now`: a system call goes to and fro between two.
    before: usize,
    /// Whether the CPU uses the set at `now`.
    entered: bool,
    clock: u64,
    /// The high half of EL1.
    kernel: Frame,
    /// The space that `kernel` is of, if it has mappings that are not global.
    private: Option<u16>,
    /// Some low half has had a mapping that is global for the guest.
    low_global: bool,
    large: Vec<(u64, u32)>,
    /// Whether anything is mapped in the other view.
    others: bool,
    /// How many frames there are, and how many of them are the kernel's half, their roots left out.
    frames: usize,
    kernels: usize,
    number: usize,
}

fn high_half() -> Frame {
    let root = Frame::new();
    root.entry(SLOT as u64).store(start::slot(), Relaxed);
    root
}

/// What is mapped at an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mapped {
    Nothing,
    /// The memory itself.
    Memory,
    /// The memory itself, to be run as well.
    Code,
    /// A copy of its code.
    Copy,
}

impl Tables {
    pub(crate) fn new(number: usize) -> Tables {
        Tables {
            sets: [const { None }; SETS],
            now: 0,
            before: 0,
            entered: false,
            clock: 0,
            kernel: high_half(),
            private: None,
            low_global: false,
            large: Vec::new(),
            others: false,
            frames: 0,
            kernels: 0,
            number,
        }
    }

    /// The number that the TLB knows set `place` by: another one on each vCPU, as two may share a CPU.
    fn asid(&self, place: usize) -> u16 {
        (1 + self.number * SETS + place) as u16
    }

    /// Has the CPU use the tables of `key`.
    pub(crate) fn enter(&mut self, key: Key) {
        if self.entered
            && self.sets[self.now]
                .as_ref()
                .is_some_and(|set| set.key == key)
        {
            return;
        }
        self.clock += 1;
        if self.private.is_some_and(|asid| asid != key.asid) {
            self.drop_kernel();
        }
        let known = |set: &Option<Set>| set.as_ref().is_some_and(|set| set.key == key);
        let place = Some(self.before).filter(|&place| known(&self.sets[place]));
        let place = place.or_else(|| self.sets.iter().position(known));
        let place = place.unwrap_or_else(|| {
            let used = |set: &Option<Set>| set.as_ref().map_or(0, |set| set.used);
            let place = (0..SETS).min_by_key(|&n| used(&self.sets[n])).unwrap_or(0);
            // The CPU must not use what goes now.
            self.leave();
            self.discard(place);
            self.make_room();
            self.frames += if key.el0 { 2 } else { 1 };
            self.sets[place] = Some(Set {
                key,
                low: Frame::new(),
                high: if key.el0 { high_half() } else { self.kernel },
                used: 0,
            });
            place
        });
        let asid = self.asid(place);
        if let Some(set) = &mut self.sets[place] {
            set.used = self.clock;
            let (low, high) = (set.low.physical(), set.high.physical());
            if place != self.now {
                self.before = self.now;
                self.now = place;
            }
            // SAFETY: it has only what this level of the guest may touch.
            unsafe { way::write!("ttbr0_el1", low | u64::from(asid) << 48) };
            // SAFETY: the same, and the monitor's slot.
            unsafe { way::write!("ttbr1_el1", high) };
            way::synchronize();
            self.entered = true;
        }
    }

    /// Has the CPU use no low half and only the monitor's own of the high one.
    fn leave(&mut self) {
        self.entered = false;
        // SAFETY: the monitor needs nothing of the low half.
        unsafe { way::write!("ttbr0_el1", start::nothing()) };
        // SAFETY: the monitor runs in its slot, which `kernel` has.
        unsafe { way::write!("ttbr1_el1", self.kernel.physical()) };
        way::synchronize();
    }

    fn discard(&mut self, place: usize) {
        if let Some(set) = self.sets[place].take() {
            let forgotten = way::forget_space(self.asid(place));
            self.frames -= set.low.free(4, &forgotten);
            if set.key.el0 {
                self.frames -= set.high.free(4, &forgotten);
            }
        }
    }

    fn drop_kernel(&mut self) {
        self.private = None;
        let gone = empty(self.kernel);
        self.frames -= gone;
        self.kernels -= gone;
    }

    /// Sees to it that one more mapping has the frames that it may need. What goes is the dearest last: the set that was in use the
    /// longest time ago, and the tables of the one in use if there is no other. The kernel's half stays, as every program needs it,
    /// but for one that leaves the others too little. Once all else is gone it leaves [`LOW_FRAMES`], so this comes to an end.
    fn make_room(&mut self) {
        let most = most();
        while self.frames + AT_ONCE > most {
            if self.kernels > most - LOW_FRAMES.min(most / 2) {
                self.drop_kernel();
                continue;
            }
            let used = |n: &usize| self.sets[*n].as_ref().map(|set| set.used);
            let asleep = (0..SETS).filter(|n| *n != self.now || !self.entered);
            let oldest = asleep.filter_map(|n| Some((used(&n)?, n))).min();
            if let Some((_, place)) = oldest {
                self.discard(place);
            } else if let Some(set) = &self.sets[self.now] {
                self.frames -= empty(set.low);
                if set.key.el0 {
                    self.frames -= empty(set.high);
                }
            } else {
                return;
            }
        }
    }

    /// Every mapping goes. The tables stay. Whether there was code among them.
    pub(crate) fn clear(&mut self) -> bool {
        let mut code = clear(self.kernel, 4, 0, u64::MAX, 0, &mut |_| {});
        for set in self.sets.iter().flatten() {
            code |= clear(set.low, 4, 0, u64::MAX, 0, &mut |_| {});
            if set.key.el0 {
                code |= clear(set.high, 4, 0, u64::MAX, 0, &mut |_| {});
            }
        }
        self.large.clear();
        way::forget_everywhere();
        code
    }

    /// Everything goes, tables and all. [`Tables::enter`] has to follow. Only for the vCPU whose they are.
    pub(crate) fn drop_all(&mut self) {
        self.leave();
        for place in 0..SETS {
            self.discard(place);
        }
        self.drop_kernel();
        self.large.clear();
    }

    /// The root for an address in the tables in use.
    fn root(&self, va: u64) -> Frame {
        let set = self.sets[self.now].as_ref();
        let Some(set) = set else {
            log::crash(format_args!("no address space is in use"))
        };
        if is_high(va) { set.high } else { set.low }
    }

    /// The entry for `va` of the table of `level`, 1 being the last, if there is one down to it, and whether
    /// that is a block above.
    fn find(&self, va: u64) -> (u64, u32) {
        let mut table = self.root(va);
        let mut level = 4;
        loop {
            let entry = table.entry(va >> shift(level)).load(Relaxed);
            if level == 1 || entry & (VALID | TABLE) != VALID | TABLE {
                return (entry, level);
            }
            table = Frame::under(entry);
            level -= 1;
        }
    }

    pub(crate) fn mapped(&self, va: u64) -> Mapped {
        let (entry, _) = self.find(va);
        match entry {
            _ if entry & VALID == 0 => Mapped::Nothing,
            _ if entry & NEVER_RUNS != 0 => Mapped::Memory,
            _ if entry & ITSELF != 0 => Mapped::Code,
            _ => Mapped::Copy,
        }
    }

    /// The table of `level` for `va`, made with those above it, for which there is [room](Self::make_room). A block in the way
    /// becomes pages.
    fn table(&mut self, va: u64, level: u32) -> Frame {
        let mut table = self.root(va);
        let of_kernel = table == self.kernel;
        for at in (level + 1..=4).rev() {
            let place = table.entry(va >> shift(at));
            let entry = place.load(Relaxed);
            if entry & (VALID | TABLE) == VALID | TABLE {
                table = Frame::under(entry);
                continue;
            }
            let new = Frame::new();
            self.frames += 1;
            self.kernels += usize::from(of_kernel);
            if entry & VALID != 0 {
                for n in 0..512 {
                    let page = (entry + n * PAGE) | TABLE;
                    new.entry(n).store(page, Relaxed);
                }
                place.store(0, Relaxed);
                way::forget(va);
            }
            place.store(new.physical() | VALID | TABLE, Relaxed);
            table = new;
        }
        table
    }

    /// Notes a mapping of the guest's that is about to have a part here, and makes room for it.
    fn note(&mut self, leaf: &Leaf) {
        self.make_room();
        // First, as it may take the set in use away with what is noted of it.
        let mapping = (leaf.va, leaf.bits);
        if 1 << leaf.bits > LEAST && !self.large.contains(&mapping) {
            if self.large.len() == LARGE {
                let key = self.sets[self.now].as_ref().map(|set| set.key);
                self.drop_all();
                if let Some(key) = key {
                    self.enter(key);
                }
            }
            self.large.push(mapping);
        }
        self.low_global |= leaf.allows.global && !is_high(leaf.va);
        if is_high(leaf.va)
            && !leaf.allows.global
            && let Some(set) = &self.sets[self.now]
            && !set.key.el0
        {
            self.private = Some(set.key.asid);
        }
    }

    /// Maps the memory at `va`, whose mapping is `leaf`, with the rights that `leaf` gives the present level:
    /// 2 MiB of it where that much is one piece, or the guest's page. Copies in it stay.
    pub(crate) fn map(&mut self, va: u64, leaf: &Leaf, user: bool) {
        self.note(leaf);
        let mut flags = VALID | MEMORY | NEVER_RUNS | USER;
        if !leaf.allows.write || user && !leaf.allows.user {
            flags |= READ_ONLY;
        }
        flags |= global(leaf);
        let writes = flags & READ_ONLY == 0;
        let block = va & !((1 << BLOCK_BITS) - 1);
        let has_edge = is_edge(block) || is_edge(block + (1 << BLOCK_BITS) - 1);
        if leaf.bits >= BLOCK_BITS
            && !has_edge
            && !(writes && regions::any_watched(leaf.at(block), 1 << BLOCK_BITS))
            && crate::memory::ram(leaf.at(block) + (1 << BLOCK_BITS) - 1).is_some()
        {
            let place = self.table(va, 2).entry(va >> BLOCK_BITS);
            if place.load(Relaxed) & VALID == 0 {
                place.store(leaf.at(block) | flags, Relaxed);
                way::store_is_seen();
                return;
            }
        }
        let bits = leaf.bits.min(14);
        let first = va & !((1 << bits) - 1);
        let table = self.table(va, 1);
        for page in (first..).step_by(PAGE as usize).take(1 << (bits - 12)) {
            let place = table.entry(page >> 12);
            let before = place.load(Relaxed);
            let is_wanted = page == va & !(PAGE - 1);
            let is_code = before & VALID != 0 && before & NEVER_RUNS == 0;
            if !is_wanted && (is_code || is_edge(page)) {
                continue;
            }
            let mut new = leaf.at(page) | flags | TABLE;
            if writes && regions::is_watched(leaf.at(page)) {
                new |= READ_ONLY;
            }
            if before != 0 && before != new {
                place.store(0, Relaxed);
                way::forget(page);
            }
            place.store(new, Relaxed);
        }
        way::store_is_seen();
    }

    /// Maps the memory of `va`, whose mapping is `leaf`, in the other view, at `at`, to be read. Up to 16 KiB of it.
    pub(crate) fn map_other(&mut self, va: u64, at: u64, leaf: &Leaf) {
        self.note(leaf);
        self.others = true;
        let bits = leaf.bits.min(14);
        let table = self.table(at, 1);
        let first = va & !((1 << bits) - 1);
        for page in (first..).step_by(PAGE as usize).take(1 << (bits - 12)) {
            let place = table.entry(page >> 12);
            // Only what the system maps elsewhere meanwhile, with a `TLBI` between, comes at the same address.
            if place.load(Relaxed) & VALID == 0 && !is_edge(page) {
                let rights = NEVER_RUNS | USER | READ_ONLY | global(leaf);
                place.store(leaf.at(page) | VALID | TABLE | MEMORY | rights, Relaxed);
            }
        }
        way::store_is_seen();
    }

    /// Maps the page of a device at `va`, whose mapping is `leaf`, so that the machine sees the accesses to it. As with any
    /// system under KVM, one that is not of a single general register ends the machine.
    pub(crate) fn map_device(&mut self, va: u64, leaf: &Leaf, user: bool) {
        self.note(leaf);
        let writes = leaf.allows.write && (!user || leaf.allows.user);
        let rights = if writes { USER } else { USER | READ_ONLY };
        let page = leaf.at(va & !(PAGE - 1));
        let place = self.table(va, 1).entry(va >> 12);
        if place.swap(0, Relaxed) & VALID != 0 {
            way::forget(va);
        }
        let flags = VALID | TABLE | DEVICE | NEVER_RUNS | global(leaf);
        place.store(page | flags | rights, Relaxed);
        way::store_is_seen();
    }

    /// Maps the page of `va` itself, whose mapping is `leaf`, to be run. `loads`: this level may load from it as well.
    pub(crate) fn map_code(&mut self, va: u64, leaf: &Leaf, user: bool, loads: bool) {
        self.note(leaf);
        let page = leaf.at(va & !(PAGE - 1));
        let writes =
            loads && leaf.allows.write && (!user || leaf.allows.user) && !regions::is_watched(page);
        let rights = if loads { USER } else { 0 } | if writes { 0 } else { READ_ONLY };
        let place = self.table(va, 1).entry(va >> 12);
        if place.swap(0, Relaxed) & VALID != 0 {
            way::forget(va);
        }
        let flags = VALID | TABLE | MEMORY | ITSELF | global(leaf);
        place.store(page | flags | rights, Relaxed);
        way::store_is_seen();
    }

    /// Maps the copy at physical address `copy` at the page of `va`, whose mapping is `leaf`.
    pub(crate) fn map_copy(&mut self, va: u64, leaf: &Leaf, copy: u64) {
        self.note(leaf);
        let place = self.table(va, 1).entry(va >> 12);
        if place.swap(0, Relaxed) & VALID != 0 {
            way::forget(va);
        }
        // Without `USER`, EL0 may not load, and yet run it.
        let flags = VALID | TABLE | MEMORY | READ_ONLY | global(leaf);
        place.store(copy | flags, Relaxed);
        way::store_is_seen();
    }

    /// Maps a page of the monitor's own at `va`, where the system has nothing: to be run, or to be loaded and stored.
    pub(crate) fn map_own(&mut self, va: u64, page: u64, run: bool) {
        self.make_room();
        let rights = if run { READ_ONLY } else { USER | NEVER_RUNS };
        let new = page | VALID | TABLE | MEMORY | rights;
        let place = self.table(va, 1).entry(va >> 12);
        let before = place.load(Relaxed);
        if before == new {
            return;
        }
        if before & VALID != 0 {
            place.store(0, Relaxed);
            way::forget(va);
        }
        place.store(new, Relaxed);
        way::store_is_seen();
    }

    /// Drops what a `TLBI` names, before the next guest instruction. Whether there was code among it.
    pub(crate) fn invalidate(&mut self, op: Op) -> bool {
        match op {
            Op::All => self.clear(),
            Op::Space(asid) => {
                let mut code = false;
                if self.private == Some(asid) {
                    code |= clear(self.kernel, 4, 0, u64::MAX, 0, &mut |_| {});
                    way::forget_everywhere();
                }
                for place in 0..SETS {
                    if let Some(set) = &self.sets[place]
                        && set.key.asid == asid
                    {
                        code |= clear(set.low, 4, 0, u64::MAX, 0, &mut |_| {});
                        way::forget_space(self.asid(place));
                    }
                }
                code
            }
            Op::Range { asid, va, len } => {
                let mut range = (va & !(LEAST - 1), va.saturating_add(len - 1) | (LEAST - 1));
                self.large.retain(|&(at, bits)| {
                    let last = at + ((1 << bits) - 1);
                    let inside = at <= va.saturating_add(len - 1) && last >= va;
                    if inside {
                        range = (range.0.min(at), range.1.max(last));
                    }
                    !inside
                });
                self.drop_range(asid, range.0, range.1)
            }
        }
    }

    fn drop_range(&mut self, asid: Option<u16>, first: u64, last: u64) -> bool {
        let code = self.drop_view(asid, first, last);
        if self.others {
            // Whatever goes beyond the 47 bits is half of everything.
            let (first, last) = if (first ^ last) & (1 << 63 | OTHER) == 0 {
                (first ^ OTHER, last ^ OTHER)
            } else if is_high(first) {
                (!0 << 48, u64::MAX)
            } else {
                (0, u64::MAX >> 16)
            };
            self.drop_view(asid, first, last);
        }
        code
    }

    fn drop_view(&mut self, asid: Option<u16>, first: u64, last: u64) -> bool {
        let (mut count, mut code) = (0, false);
        let mut forget = |va| {
            count += 1;
            if count <= 64 {
                way::forget(va);
            }
        };
        if is_high(first) {
            code |= clear(self.kernel, 4, first, last, 0, &mut forget);
        }
        for set in self.sets.iter().flatten() {
            if is_high(first) {
                if set.key.el0 {
                    code |= clear(set.high, 4, first, last, 0, &mut forget);
                }
            } else if asid.is_none_or(|asid| asid == set.key.asid) {
                code |= clear(set.low, 4, first, last, 0, &mut forget);
            } else if self.low_global {
                // A `TLBI` for an address is also for what is global there, whatever ASID it names.
                code |= clear(set.low, 4, first, last, GLOBAL, &mut forget);
            }
        }
        if count > 64 {
            way::forget_everywhere();
        }
        code
    }

    /// Drops the page at `va` wherever it is mapped: its copy is gone.
    pub(crate) fn drop_page(&mut self, va: u64) {
        self.drop_range(None, va, va + (PAGE - 1));
    }
}

/// Takes everything out of a root but the monitor's slot, and says how many frames were freed.
fn empty(root: Frame) -> usize {
    let mut gone = 0;
    for index in 0..512 {
        let entry = root.entry(index);
        let before = entry.load(Relaxed);
        if before & VALID != 0 && !(index as usize == SLOT && before == start::slot()) {
            entry.store(0, Relaxed);
            gone += Frame::under(before).free(3, &way::forget_all());
        }
    }
    gone
}

/// Takes out the mappings of `first..=last` that have the bits `only`, and tells the address of each. The tables stay.
/// Whether one of them could be run.
fn clear(
    table: Frame,
    level: u32,
    first: u64,
    last: u64,
    only: u64,
    gone: &mut impl FnMut(u64),
) -> bool {
    let mut code = false;
    let size = 1 << shift(level);
    let mut at = first & !(size - 1);
    // Beyond the table's own part of the addresses is another table's.
    for _ in 0..512 {
        let entry = table.entry(at >> shift(level));
        let value = entry.load(Relaxed);
        if value & VALID != 0 {
            if level > 1 && value & TABLE != 0 {
                if !(level == 4 && value == start::slot()) {
                    let end = at + (size - 1);
                    code |= clear(
                        Frame::under(value),
                        level - 1,
                        at.max(first),
                        end.min(last),
                        only,
                        gone,
                    );
                }
            } else if value & only == only {
                entry.store(0, Relaxed);
                code |= value & NEVER_RUNS == 0;
                gone(at);
            }
        }
        match at.checked_add(size) {
            Some(next) if next <= last => at = next,
            _ => break,
        }
    }
    code
}
