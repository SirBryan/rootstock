//! Translated code in memory (docs/interfaces.md, section 7): units are placed, found, linked to one
//! another and dropped, and their space is used again once no vCPU can be in it.
//!
//! How a vCPU uses it, in the order that keeps rules 3 to 6 of section 9:
//!
//! 1. [`Cache::look_up`]: where translated code would go by itself, the vCPU can go as it is. If that
//!    finds nothing, [`Cache::now`], then walk the ARM page tables and copy the page, then
//!    [`Cache::find`]; if there is nothing, translate and [`Cache::place`]. If a drop overtook the
//!    copy, start again. If there is no room, [`Cache::make_room`], and wait until it has passed.
//! 2. [`Cache::enter`] or [`Cache::link`], so that translated code gets there by itself next time.
//! 3. When asked, leave translated code, empty the return stacks and call [`Cache::quiet`]. From
//!    then on it uses nothing it had from the cache before: no address, [`Found`] or [`ExitId`], and a
//!    [`Table`] only if [`Cache::tables_dropped`] says that none was dropped.
//!    Before it runs translated code again, it runs a serializing instruction, as `iret` is.
//!
//! The locks inside are held with interrupts off in the monitor: its caller sees to that.
//! Hot paths are [`Cache::look_up`], [`Cache::origin`] and [`Cache::behind`], which take no lock, and
//! [`Cache::find`], [`Cache::link`], [`Cache::enter`], and a drop that finds nothing, as nearly every one
//! does. None of them allocates, and those that take the lock hold it for a few reads and writes.
//! Whatever has more to do gives the lock up after each page's units, so that others get it.
#![no_std]
extern crate alloc;

mod area;
mod chunks;
mod extents;
mod image;
mod lock;
mod lookups;
mod maps;
#[cfg(test)]
mod model;
mod moments;
#[cfg(feature = "orders")]
pub mod orders;
#[cfg(not(feature = "orders"))]
mod orders;
mod placed;
mod queue;
mod reader;
pub mod sha256;
mod side;
mod source;
pub mod store;
#[cfg(test)]
mod tests;
mod x86;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use core::ops::{Bound, RangeInclusive};
use core::sync::atomic::{AtomicU64, Ordering};

use unit::{Ctx, EntryPoint, RegisterMap, Row, SpaceId, Stub, Words};

use area::Entries;
pub use area::{Area, Entry};
use chunks::Chunks;
use extents::{Extents, GRAIN};
pub use image::Image;
use image::{View, block};
pub use lock::Waits;
use lock::{Guard, Line, Lock};
use lookups::{Lookup, Lookups, Whose};
pub use moments::Moment;
use moments::{Dropped, Moments, Recent};
use placed::{Left, Placed, Units};
use queue::Queue;
use store::PageDigest;
pub use x86::GATE_SHUT;
use x86::{
    EXIT_STUB_LEN, GATE_LEN, GATE_OPCODE, behind_gate, displacement, gate_to, relocate, write_exit,
};

/// So many entries of a unit are put at their places among the page's one by one.
const FEW: usize = 8;

/// The largest ARM page.
pub const PAGE: u64 = 16384;

/// The name of a page of ARM code by its physical address `at` and how many words it has: [`PAGE`] or 4 KiB of them. A larger page may
/// begin where a smaller one does, for a kernel that joins pages and splits them again. Its code goes on behind the smaller one's
/// end, where the next page is another now. So the two are different frames.
#[must_use]
pub const fn frame(at: u64, words: usize) -> u64 {
    let len = words as u64 * 4;
    let is_small = if len < PAGE { 1 } else { 0 };
    at & !(len - 1) | is_small
}

/// What a unit was translated from: a frame, mapped at an address, in a context and a space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    /// The page, as [`frame`] names it.
    pub frame: u64,
    /// The address it is mapped at.
    pub va_page: u64,
    pub ctx: Ctx,
    /// [`SpaceId::GLOBAL`] for the kernel and Apple's shared region.
    pub space: SpaceId,
}

/// What the walk of ARM's tables that led to a [`Key`] says beside it.
#[derive(Clone, Copy, Debug)]
pub struct Walk {
    /// The walk began after this. An older one may tell of a mapping that is gone.
    pub since: Moment,
    /// The mapping is for every ASID, though the page is in a program's own space.
    pub for_all: bool,
}

impl From<Moment> for Walk {
    /// Of a mapping that is for the key's space.
    fn from(since: Moment) -> Walk {
        Walk {
            since,
            for_all: false,
        }
    }
}

impl Key {
    /// Whether its units are a region's, whose code a vCPU of another program may not run: from elsewhere they are entered
    /// by a gate, which asks.
    const fn is_gated(&self) -> bool {
        self.space.as_region().is_some() && !self.ctx.has(Ctx::EL1)
    }

    /// The ARM physical address of a word of the page.
    #[must_use]
    pub const fn at(&self, word: u32) -> u64 {
        (self.frame & !3) + word as u64 * 4
    }

    /// The ARM address of a word of the page.
    fn pc(&self, word: u32) -> u64 {
        self.va_page.wrapping_add(u64::from(word) * 4)
    }
}

/// A placed unit. It never names another one, even after its own is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitId {
    slot: u32,
    generation: u32,
}

/// An entry of a placed unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub unit: UnitId,
    /// The ARM address.
    pub pc: u64,
    /// Its code, for a vCPU whose way there has just been looked at. [`Cache::enter`] and [`Cache::link`] send others by a
    /// gate if it is a region's.
    pub host: u64,
}

/// What the code at a host address was made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub unit: UnitId,
    pub key: Key,
    pub row: Row,
    /// The host address of the row's first byte.
    pub start: u64,
    /// Where the registers are at the row's start; `None`: where the plan puts them.
    pub map: Option<RegisterMap>,
    /// The ARM instruction's address, and its word. `None` for integer arithmetic and branches: they are always
    /// done by their code.
    pub pc: u64,
    pub instruction: Option<u32>,
}

impl Origin {
    /// Where a vCPU that left the row at `host` for a fault goes on once that is mended: at its start, as the registers of
    /// then are not all that the row has made (the upper halves of `ymm` are lost). But behind what is done only once, as a
    /// store that others may have seen, it goes on where it was, and there nothing needs them.
    #[must_use]
    pub fn mended(&self, host: u64) -> u64 {
        if host.wrapping_sub(self.start) < self.row.commit.into() {
            self.start
        } else {
            host
        }
    }
}

/// An exit of a placed unit, as its stub gets it in `rax`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct ExitId(pub u32);

/// A lookup table, for `lookup` and `lookup_mask`. The entry of an ARM address `pc` is `pc << 2 &
/// mask` bytes from `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    pub at: u64,
    pub mask: u64,
    space: SpaceId,
    ctx: Ctx,
    /// Of its record in [`Lookups`].
    number: u32,
}

impl Table {
    /// What it was asked for.
    #[must_use]
    pub const fn space(&self) -> SpaceId {
        self.space
    }

    #[must_use]
    pub const fn ctx(&self) -> Ctx {
        self.ctx
    }
}

/// Why a unit was not placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceError {
    /// The page was dropped after `since`: copy it again and translate it again.
    Overtaken,
    /// There is no room, though everything that could be used again was.
    Full,
    /// A stub or function is unknown, or further than 2 GiB from the code.
    OutOfReach,
}

/// Where units find the runtime. EL0's and EL1's code each have addresses of their own.
pub trait Addresses {
    fn stub(&self, stub: Stub, ctx: Ctx) -> Option<u64>;
    fn known(&self, id: u32, ctx: Ctx) -> Option<u64>;
    /// For the units of regions. None: there are no regions.
    fn gates(&self) -> Option<Gates> {
        None
    }
}

/// What the units of regions need.
#[derive(Clone, Copy, Debug)]
pub struct Gates {
    /// How far from the state register the bytes are that say whether a vCPU may enter the region's code in a
    /// [part](SpaceId::part): the first of them.
    pub flags: u32,
    /// [`Stub::Walk`].
    pub walk: u64,
    /// [`Stub::Lookup`] for them, which looks into the tables of others than theirs.
    pub lookup: u64,
}

/// The memory for one exception level.
pub struct Level {
    pub code: Area,
    pub tables: Area,
}

/// Translated code, for every vCPU of a machine.
pub struct Cache {
    moments: Moments,
    /// The memory of the tables for EL0 and EL1. It lives as long as `inner`, which has the areas.
    entries: [Entries; 2],
    left: Left,
    /// How often lookup tables may have been taken from the vCPUs that have them.
    tables_dropped: Line<AtomicU64>,
    inner: Lock<Inner>,
}

struct Pool {
    area: Area,
    extents: Extents,
}

impl Pool {
    fn new(area: Area) -> Pool {
        Pool {
            extents: area.extents(),
            area,
        }
    }

    /// The bytes in use.
    fn taken(&self) -> u64 {
        u64::from(self.area.len()) - self.extents.free()
    }
}

struct Inner {
    /// EL0's, EL1's.
    code: [Pool; 2],
    tables: [Pool; 2],
    /// Bytes of a lookup table, a power of two: of a space's own, and of one that many spaces share.
    table_len: [u32; 2],
    /// The units, and what changes about them, at the same places.
    placed: Units,
    slots: Chunks<Slot>,
    /// Known once a region has had a unit.
    gates: Option<Gates>,
    /// The first of the slots that are free, or [`NONE`].
    free_slots: u32,
    exits: Chunks<ExitRecord>,
    /// The first of the exits that are free, or [`NONE`].
    free_exits: u32,
    /// The pages with live units.
    pages: BTreeMap<Key, Page>,
    places: Places,
    /// Units that have gone, by [`Why`].
    gone: [u64; 5],
    slept: u64,
    taken_over: u64,
    /// The keys of `pages`, for those awake and those asleep, of EL0 and EL1, in the order they came, woke or
    /// fell asleep.
    by_age: [[BTreeMap<u64, Key>; 2]; 2],
    /// How often a page has.
    ages: u64,
    /// The digests of pages that `make_room` or `met` dropped, until their frames change.
    made_room: BTreeMap<Key, PageDigest>,
    /// For each frame, the words that met an address with a tag and are to take tags out, in order.
    tagged: BTreeMap<u64, Vec<u16>>,
    /// The frames with units whose bytes may be others since then. The units are right only for whoever finds
    /// that they are not, and all of their pages are asleep until then.
    changed: BTreeMap<u64, Changed>,
    /// Where the last access by hand for a tag was, at a place by its ARM physical address.
    met: Box<[u64]>,
    lookup: Lookups,
    /// How often a table was asked for.
    asked: u64,
    /// For EL0 and EL1, the tables that are idle, those first that were first.
    idle: [BTreeSet<(Moment, SpaceId, Ctx)>; 2],
    /// In the order of their moments.
    retired: Queue<(Moment, Retired)>,
    /// The bytes its units take in the code areas of EL0 and EL1.
    unfreed: [u32; 2],
    /// Units that have a slot.
    units: usize,
    /// The bytes of what is kept about pages and units, but for the [`Chunks`] and `retired`, and how many of
    /// these are of units in `retired`.
    notes: usize,
    unfreed_notes: usize,
    /// What [`Inner::noted`] is to stay below.
    most_notes: usize,
    recent: Recent,
}

struct Changed {
    /// Which of all such notes it is: someone may compare the frame, and the next drop make another.
    number: u64,
    /// The last time that was said.
    since: Moment,
    /// The drop has been through all of its pages, so the next one need not.
    all_asleep: bool,
}

/// Why units go.
#[derive(Clone, Copy)]
enum Why {
    Notes,
    Code,
    Changed,
    Tagged,
    Dropped,
}

/// What [`Cache::tally`] says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub units: u64,
    pub pages: u64,
    /// Of these, those that no address leads to at the moment.
    pub asleep: u64,
    /// Bytes that what is kept about units takes, and how many it may.
    pub notes: u64,
    pub most_notes: u64,
    /// Bytes of code for EL0 and EL1, and how many there may be.
    pub code: [u64; 2],
    pub most_code: [u64; 2],
    /// The same for lookup tables.
    pub tables: [u64; 2],
    pub most_tables: [u64; 2],
    /// How often a page was put to sleep, and how often one of a space went to another.
    pub slept: u64,
    pub taken_over: u64,
    /// Units that went to make room for what is kept about others, or for the code of others.
    pub gone_for_notes: u64,
    pub gone_for_code: u64,
    /// Those made from words that are others now, and those made again as an address turned out to have a tag.
    pub changed: u64,
    pub tagged: u64,
    /// Those of a frame that was dropped.
    pub dropped: u64,
}

/// The keys of the pages that a drop of their addresses is for.
#[derive(Default)]
struct Places {
    /// (address, space, frame, context) of all but the regions'.
    by_va: BTreeSet<(u64, SpaceId, u64, Ctx)>,
    /// The same of all, with the space first.
    by_space: BTreeSet<(SpaceId, u64, u64, Ctx)>,
    /// Those of `by_va`, in the spaces of programs, that a walk has led to since they last woke by a mapping for every ASID.
    /// A drop for another program is for them too.
    for_all: BTreeSet<(u64, SpaceId, u64, Ctx)>,
}

impl Places {
    /// Has the drops of addresses find a page.
    fn list(&mut self, key: &Key) {
        if key.space.as_region().is_none() {
            self.by_va.insert(by_va(key));
        }
        self.by_space.insert(by_space(key));
    }

    fn unlist(&mut self, key: &Key) {
        self.by_va.remove(&by_va(key));
        self.by_space.remove(&by_space(key));
        self.for_all.remove(&by_va(key));
    }

    /// The pages of a space that begin at these addresses, the last first.
    fn at(&self, space: SpaceId, first: u64, last: u64) -> impl Iterator<Item = Key> {
        let (first, last) = (
            (space, first, 0, Ctx(0)),
            (space, last, u64::MAX, Ctx(u32::MAX)),
        );
        let pages = self.by_space.range(first..=last).rev();
        pages.map(|&(space, va_page, frame, ctx)| Key {
            frame,
            va_page,
            ctx,
            space,
        })
    }

    /// The page after `after` with one of these addresses, of what belongs to no region.
    fn next_own(&self, (first, last): (u64, u64), after: Option<Key>) -> Option<Key> {
        let start = (first, SpaceId(0), 0, Ctx(0));
        let from = after.map_or(Bound::Included(start), |key| Bound::Excluded(by_va(&key)));
        if first > last {
            return None;
        }
        let last = (last, SpaceId::GLOBAL, u64::MAX, Ctx(u32::MAX));
        let mut keys = self.by_va.range((from, Bound::Included(last)));
        keys.next().map(|&(va_page, space, frame, ctx)| Key {
            frame,
            va_page,
            ctx,
            space,
        })
    }

    fn is_for_all(&self, key: &Key) -> bool {
        self.for_all.contains(&by_va(key))
    }

    /// The page after `after` with one of these addresses, of those that go with a drop for any program. None of `but`.
    fn next_for_all(
        &self,
        (first, last): (u64, u64),
        after: Option<Key>,
        but: &RangeInclusive<SpaceId>,
    ) -> Option<Key> {
        let start = (first, SpaceId(0), 0, Ctx(0));
        let from = after.map_or(Bound::Included(start), |key| Bound::Excluded(by_va(&key)));
        if first > last {
            return None;
        }
        let end = (last, SpaceId::GLOBAL, u64::MAX, Ctx(u32::MAX));
        let mut keys = self.for_all.range((from, Bound::Included(end)));
        let next = keys.find(|(_, space, ..)| !but.contains(space));
        next.map(|&(va_page, space, frame, ctx)| Key {
            frame,
            va_page,
            ctx,
            space,
        })
    }

    /// All in some spaces that come after a page.
    fn of(
        &self,
        spaces: &RangeInclusive<SpaceId>,
        after: Option<Key>,
    ) -> impl Iterator<Item = Key> {
        let from = after.map_or(Bound::Included((*spaces.start(), 0, 0, Ctx(0))), |key| {
            Bound::Excluded(by_space(&key))
        });
        let end = Bound::Included((*spaces.end(), u64::MAX, u64::MAX, Ctx(u32::MAX)));
        let keys = self.by_space.range((from, end));
        keys.map(|&(space, va_page, frame, ctx)| Key {
            frame,
            va_page,
            ctx,
            space,
        })
    }

    /// The same in some spaces. It passes no page of another: programs have the same libraries at the same
    /// addresses, so there may be very many.
    fn next_in(
        &self,
        spaces: &RangeInclusive<SpaceId>,
        (first, last): (u64, u64),
        after: Option<Key>,
    ) -> Option<Key> {
        if first > last {
            return None;
        }
        let mut from = after.filter(|key| spaces.contains(&key.space)).map_or(
            Bound::Included((*spaces.start(), first, 0, Ctx(0))),
            |key| Bound::Excluded(by_space(&key)),
        );
        let end = Bound::Included((*spaces.end(), u64::MAX, u64::MAX, Ctx(u32::MAX)));
        loop {
            let &(space, va_page, frame, ctx) = self.by_space.range((from, end)).next()?;
            from = if va_page < first {
                Bound::Included((space, first, 0, Ctx(0)))
            } else if va_page > last {
                // On to the next space.
                Bound::Excluded((space, u64::MAX, u64::MAX, Ctx(u32::MAX)))
            } else {
                return Some(Key {
                    frame,
                    va_page,
                    ctx,
                    space,
                });
            };
        }
    }
}

/// No exit, or no slot.
const NONE: u32 = u32::MAX;

#[derive(Default)]
struct Page {
    /// Every entry of its live units, sorted by word. There is at least one.
    starts: Vec<Start>,
    digest: Option<PageDigest>,
    /// Its place in `by_age`.
    age: u64,
    /// Its address, or its space, was dropped, and nothing leads to its units. They are right for whoever
    /// finds the same frame there again, in a walk begun after every drop of it. Until then a TLBI
    /// passes it by, as it is not in `places`.
    asleep: bool,
    /// When it last fell asleep, with every cut written.
    slept: Moment,
}

/// Where a live unit can be entered.
#[derive(Clone, Copy)]
struct Start {
    word: u32,
    /// Offset of its code in the area, or with [`Start::GATE`] that of the gate in front of it.
    host: u32,
    slot: u32,
}

impl Start {
    /// No area is so long.
    const GATE: u32 = 1 << 31;

    /// Where the gate is, if anybody has come from elsewhere yet.
    fn gate(&self) -> Option<u32> {
        (self.host & Start::GATE != 0).then_some(self.host & !Start::GATE)
    }
}

/// What changes about a unit, and what is asked for when it does. Without a unit only `next` counts.
struct Slot {
    /// It can still be found. A dropped unit stays until no vCPU can be in it.
    live: bool,
    /// Its bytes, with the stubs of its exits.
    len: u32,
    /// Its first exit, or [`NONE`].
    exits: u32,
    /// The first of the exits linked to it, or [`NONE`].
    linked_here: u32,
    /// Of a dropped unit the next one that was dropped with it, of a free slot the next free one, or [`NONE`].
    next: u32,
    /// The bytes of its own allocations.
    notes: u32,
    /// Its last block of gates, or [`NONE`].
    gates: u32,
}

/// A place for two gates of a unit. In front of them is how many it has, and the unit's block before it.
struct Block;

impl Block {
    const LEN: u32 = GRAIN;
    const GATES: u32 = 2;

    /// Offsets are multiples of the length, and so is what stands for [`NONE`].
    const fn head(before: u32, gates: u32) -> u32 {
        before & !(Block::LEN - 1) | gates
    }

    /// The block before this one, and how many gates it has.
    fn read(area: &Area, block: u32) -> (u32, u32) {
        let head = area.load(block);
        let before = head & !(Block::LEN - 1);
        let none = before == Block::head(NONE, 0);
        (if none { NONE } else { before }, head & (Block::LEN - 1))
    }

    const fn gate(block: u32, n: u32) -> u32 {
        block + 4 + n * GATE_LEN
    }
}

const _: () = assert!(Block::gate(0, Block::GATES) <= Block::LEN);

/// How far into a gate the host address is, if it is in one, for an address in the code's area that no unit has. `byte` reads the
/// area. From [`GATE_SHUT`] on, the gate was shut.
#[must_use]
pub fn in_gate(host: u64, byte: impl Fn(u64) -> u8) -> Option<u32> {
    let block = host & !(u64::from(Block::LEN) - 1);
    let gates = (0..Block::GATES).map(|n| block + u64::from(Block::gate(0, n)));
    let mut gates = gates.filter(|gate| (*gate..gate + u64::from(GATE_LEN)).contains(&host));
    let gate = gates.next()?;
    let is_one = GATE_OPCODE
        .into_iter()
        .zip(gate..)
        .all(|(opcode, at)| byte(at) == opcode);
    is_one.then_some((host - gate) as u32)
}

/// Dropped, with memory that a vCPU may still be using.
enum Retired {
    /// Of one key, the slot of the first, or [`NONE`] if its page only fell asleep, and whether it is in [`Places::for_all`].
    Units(Key, u32, bool),
    Table {
        level: usize,
        at: u32,
        len: u32,
    },
}

/// An exit of a placed unit, or a free one, of which only `next` counts.
struct ExitRecord {
    /// The next exit of the same unit, or the next free one, or [`NONE`].
    next: u32,
    /// Offset of the displacement in the area.
    displacement: u32,
    /// Offset of the stub that asks for the link.
    stub: u32,
    /// The displacement to [`Stub::Lookup`], if it may go there: [`unit::Exit::in_rax`]. Otherwise 0.
    lookup: u32,
    /// The slot it is linked to, or [`NONE`]. The exits linked to one slot are a list, as thousands
    /// may be linked to one function: this one's neighbours in it, or [`NONE`].
    to: u32,
    before: u32,
    after: u32,
}

/// The bytes that a unit takes besides its own allocations: in the trees of free ranges.
const UNIT_NOTES: usize = 64;

/// The bytes that a page takes besides its units': in five trees, whose nodes may be half empty, and the
/// first of its entries.
const PAGE_NOTES: usize = 512;

/// The share of the code area, or of the bytes for notes, that is made free at once. Each time every vCPU is asked to let go, so it
/// is not to be often.
const ROOM: u32 = 8;

/// How many digests of dropped pages are kept at most, in some 3 MiB, and how many frames' words that met tags.
/// Past that all are forgotten. Neither takes more than a 16th of the bytes for notes.
const REMEMBERED: usize = 1 << 16;

/// The places in [`Inner::met`]. Two words at one place that take turns are met for ever, so there are more
/// than a program has at work at once.
const MET: usize = 1 << 10;

/// At how many spaces' pages of one frame somebody looks who wants to take one over.
const LOOKED_AT: usize = 32;

/// How many units `drop_changed` compares at one taking of the lock.
const COMPARED_AT_ONCE: usize = 64;

/// How many pages [`Cache::look_over`] looks at at one taking of the lock: some microseconds.
const LOOKED_AT_ONCE: usize = 512;

fn level(ctx: Ctx) -> usize {
    usize::from(ctx.has(Ctx::EL1))
}

/// Whether many programs share the units of a space, or many parts of one kernel.
fn is_of_many(space: SpaceId) -> bool {
    space == SpaceId::GLOBAL || space.as_region().is_some()
}

impl Cache {
    /// A cache for vCPUs 0 to `cpus` less one, each of them away, with lookup tables of
    /// `entries`, rounded up to a power of two: so many for a space's own units, and for those that many spaces share.
    #[must_use]
    pub fn new(user: Level, kernel: Level, cpus: usize, entries: [u32; 2]) -> Cache {
        let table_len = |entries: u32| {
            entries.clamp(4, 1 << 24).next_power_of_two() * size_of::<Entry>() as u32
        };
        let placed = Units::new([&user.code, &kernel.code]);
        Cache {
            moments: Moments::new(cpus),
            entries: [user.tables.entries(), kernel.tables.entries()],
            left: placed.left(),
            tables_dropped: Line(AtomicU64::new(0)),
            inner: Lock::new(Inner {
                code: [Pool::new(user.code), Pool::new(kernel.code)],
                tables: [Pool::new(user.tables), Pool::new(kernel.tables)],
                table_len: entries.map(table_len),
                placed,
                slots: Chunks::new(),
                gates: None,
                free_slots: NONE,
                exits: Chunks::new(),
                free_exits: NONE,
                pages: BTreeMap::new(),
                places: Places::default(),
                gone: [0; 5],
                slept: 0,
                taken_over: 0,
                by_age: Default::default(),
                ages: 0,
                made_room: BTreeMap::new(),
                tagged: BTreeMap::new(),
                changed: BTreeMap::new(),
                met: alloc::vec![0; MET].into(),
                lookup: Lookups::new(cpus),
                asked: 0,
                idle: [BTreeSet::new(), BTreeSet::new()],
                retired: Queue::new(),
                unfreed: [0; 2],
                units: 0,
                notes: 0,
                unfreed_notes: 0,
                most_notes: usize::MAX,
                recent: Recent::new(),
            }),
        }
    }

    /// The same cache, but what it keeps about units takes no more than about `bytes` from the allocator: past
    /// that, pages make room.
    #[must_use]
    pub fn taking(self, bytes: usize) -> Cache {
        self.inner.lock().most_notes = bytes;
        self
    }

    /// The same cache, for vCPUs that the host may put off their CPUs: one that waits for others may leave its CPU to them.
    #[must_use]
    pub fn waiting_by(self, waits: Waits) -> Cache {
        Cache {
            inner: self.inner.waiting_by(waits),
            ..self
        }
    }

    /// One turn of a loop that waits for other vCPUs, for [`Cache::passed`] say.
    pub fn pause(&self) {
        (self.inner.waits().pause)(0);
    }

    /// The moment to give [`Cache::place`]. Take it before the walk and the copy of the page.
    #[must_use]
    pub fn now(&self) -> Moment {
        self.moments.now()
    }

    /// The code of a page's word, counted from the page's first. `key` comes from `walk`.
    #[must_use]
    pub fn find(&self, key: &Key, word: u32, walk: impl Into<Walk>) -> Option<Found> {
        let walk = walk.into();
        let mut inner = self.inner.lock();
        // Nearly always there is a page, and this is asked very often.
        inner.find(key, word, walk).or_else(|| {
            let took = inner.take_over(key, &self.moments);
            took.then(|| inner.find(key, word, walk)).flatten()
        })
    }

    /// Compares what was made from a frame, if its bytes were said to change, with `words`, a copy taken
    /// after `since`: drops the units that were made from others, and [`Cache::find`] finds those that
    /// are left. A kernel says so of each page of code it brings in, and most have the bytes they had. False if
    /// nobody said so, or somebody else has compared them, and there is nothing new to find.
    pub fn compare(&self, frame: u64, since: Moment, words: &[u32]) -> bool {
        let mut inner = self.inner.lock();
        if inner
            .changed
            .get(&frame)
            .is_none_or(|changed| since < changed.since)
        {
            return false;
        }
        inner.changed.remove(&frame);
        let mut last = Bound::Included(first_of(frame));
        while let Some((&key, page)) = inner.pages.range((last, Bound::Unbounded)).next()
            && key.frame == frame
        {
            last = Bound::Excluded(key);
            for slot in slots_of(&page.starts) {
                if inner.placed.of(slot).notes().source.is_of(words) {
                    continue;
                }
                inner.tagged.remove(&frame);
                self.cut(&mut inner, key, Some(slot), Why::Changed);
            }
        }
        true
    }

    /// Copies a unit into memory. It is made from the words that the page had after
    /// the walk's `since`, and `digest` is theirs, if
    /// anybody will ask for it. Returns the unit and the address of its first byte, which is where a vCPU that has found
    /// nothing may go.
    pub fn place(
        &self,
        key: Key,
        walk: impl Into<Walk>,
        digest: Option<PageDigest>,
        image: &Image,
        addresses: &dyn Addresses,
    ) -> Result<(UnitId, u64), PlaceError> {
        let walk = walk.into();
        let ready = Ready::new(image).ok_or(PlaceError::Full)?;
        let mut inner = self.inner.lock();
        // Units of a frame that nobody has compared since are asleep, all of them.
        if inner.changed.contains_key(&key.frame) || inner.recent.overtook(&key, walk) {
            return Err(PlaceError::Overtaken);
        }
        self.reclaim(&mut inner);
        let level = level(key.ctx);
        let at = loop {
            let extents = &mut inner.code[level].extents;
            let at = extents.take(ready.len);
            // One alone may take more than there is for all.
            let much =
                inner.units > 0 && inner.noted() + ready.kept + PAGE_NOTES > inner.most_notes;
            if let (Some(at), true) = (at, much) {
                inner.code[level].extents.give(at, ready.len);
            }
            match at.filter(|_| !much) {
                Some(at) => break at,
                None if self.reclaim(&mut inner) => {}
                None => return Err(PlaceError::Full),
            }
        };
        let len = ready.len;
        let placed = inner.place(key, at, ready, addresses);
        let Some(placed) = placed else {
            inner.code[level].extents.give(at, len);
            return Err(PlaceError::OutOfReach);
        };
        inner.wake(&key, walk.for_all);
        if let Some(page) = inner.pages.get_mut(&key) {
            page.digest = digest.or(page.digest);
        }
        Ok((placed, inner.code[level].area.run(at)))
    }

    /// Whether there are no units of a page yet: neither awake nor asleep.
    #[must_use]
    pub fn is_new(&self, key: &Key) -> bool {
        !self.inner.lock().pages.contains_key(key)
    }

    /// Puts more units in place of a page that has some. Nobody has asked for these, so nothing goes to make room for them.
    /// One is left out if there is another at each of its entries. False: the page is to get no more, as it changed or
    /// went after the walk, or as there is little room.
    pub fn place_more(
        &self,
        key: Key,
        walk: impl Into<Walk>,
        images: &[Image],
        addresses: &dyn Addresses,
    ) -> bool {
        let walk = walk.into();
        let ready: Vec<_> = images.iter().filter_map(Ready::new).collect();
        let level = level(key.ctx);
        let mut inner = self.inner.lock();
        self.reclaim(&mut inner);
        for ready in ready {
            // `place` may have made room for others meanwhile.
            let stays = inner.pages.get(&key).is_some_and(|page| !page.asleep)
                && !inner.changed.contains_key(&key.frame)
                && !inner.recent.overtook(&key, walk);
            // So nothing has to go for them soon either.
            let spare = |what| inner.stays(what, level) < inner.most(what, level) / 4 * 3;
            if !stays || !spare(Why::Notes) || !spare(Why::Code) {
                return false;
            }
            let is_there = |entry: EntryPoint| inner.start(&key, entry.word).is_some();
            if ready.view.entries().all(is_there) {
                continue;
            }
            let len = ready.len;
            let Some(at) = inner.code[level].extents.take(len) else {
                return false;
            };
            if inner.place(key, at, ready, addresses).is_none() {
                inner.code[level].extents.give(at, len);
            }
        }
        true
    }

    /// Links the units of a page to one another and to what is there of others, as their first jumps would.
    pub fn link_page(&self, key: &Key) {
        /// So many units at one hold of the lock.
        const AT_ONCE: usize = 32;
        let mut inner = self.inner.lock();
        let Some(page) = inner.pages.get(key) else {
            return;
        };
        for slots in slots_of(&page.starts).chunks(AT_ONCE) {
            if inner.pages.get(key).is_none_or(|page| page.asleep) {
                return;
            }
            for &slot in slots {
                inner.link_own(key, slot);
            }
            inner = inner.give_way();
        }
    }

    /// The digest of a page's words that came with its units, here or in another space, as long as it has some,
    /// and mostly also once they had to make room: until its frame changes. Someone may have changed the words
    /// since, so it says where to look for units, and not whether they are the right ones.
    #[must_use]
    pub fn digest(&self, key: &Key) -> Option<PageDigest> {
        let inner = self.inner.lock();
        let first = first_of(key.frame);
        let same = |its_key: &Key| its_key.frame == key.frame;
        let pages = inner.pages.range(first..);
        let mut pages = pages.take_while(|(its_key, _)| same(its_key));
        pages.find_map(|(_, page)| page.digest).or_else(|| {
            let (its_key, digest) = inner.made_room.range(first..).next()?;
            same(its_key).then_some(*digest)
        })
    }

    /// The runtime had to help the instruction `origin` for nothing but its address: an access with a tag in it, or a
    /// branch by a pointer that led elsewhere when its unit was made. True: the unit is dropped, as one made from now
    /// on is to do without help, and [`Cache::tagged`] says so.
    ///
    /// The first time it is only noted, as making a unit costs as much as helping some three times. A unit
    /// from before the word was in [`Cache::tagged`] is dropped at once.
    pub fn met(&self, origin: &Origin) -> bool {
        let frame = origin.key.frame;
        let Ok(word) = u16::try_from(origin.row.word) else {
            return false;
        };
        let mut inner = self.inner.lock();
        let words = inner.tagged.get(&frame);
        if words.is_none_or(|words| words.binary_search(&word).is_err()) {
            let at = frame + u64::from(word) * 4;
            // No address of an instruction is odd, and a place that was never used is 0.
            // Spread, as copies of a program have their words at the same offsets.
            let place = at.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (u64::BITS - MET.ilog2());
            let last = core::mem::replace(&mut inner.met[place as usize], at | 1);
            if last != at | 1 {
                return false;
            }
            if inner.tagged.len() >= inner.most_remembered() {
                inner.tagged.clear();
            }
            let words = inner.tagged.entry(frame).or_default();
            if let Err(at) = words.binary_search(&word) {
                words.insert(at, word);
            }
        }
        if inner.live(origin.unit).is_some() {
            // The page may go with it, and the file that has such a unit is told of it by the digest.
            inner.remember(&origin.key);
            self.cut(&mut inner, origin.key, Some(origin.unit.slot), Why::Tagged);
        }
        true
    }

    /// Writes to `to` the words of a frame of which [`Cache::met`] said true, in order. A unit is right
    /// without them.
    pub fn tagged(&self, frame: u64, to: &mut Vec<u16>) {
        to.clear();
        if let Some(words) = self.inner.lock().tagged.get(&frame) {
            to.extend(words);
        }
    }

    /// Adds to `to` the words of a page that its units can be entered at.
    pub fn known(&self, key: &Key, to: &mut Words) {
        let inner = self.inner.lock();
        let starts = inner.pages.get(key).map(|page| page.starts.as_slice());
        for start in starts.unwrap_or_default() {
            to.add(start.word);
        }
    }

    /// Where an exit goes. It answers for a dropped unit too.
    ///
    /// And the code there, if its page is awake: then somebody has walked to it since it was last dropped, so the
    /// vCPU may go there without a walk of its own, as by a link. The exit is linked to it, if it can be.
    ///
    /// `may` says whether this vCPU may enter its region's code at an address, as a gate would: `state::Parts::has`.
    ///
    /// It takes the lock only if nobody went there lately. To link an exit is no reason to wait for the lock: a vCPU
    /// that comes again finds it as quickly.
    ///
    /// # Safety
    ///
    /// This vCPU has just left a unit by that exit, and has not been [`Cache::quiet`] or away since.
    #[must_use]
    pub unsafe fn follow(
        &self,
        exit: ExitId,
        may: impl Fn(u64) -> bool,
    ) -> Option<(u64, Option<Found>)> {
        // SAFETY: whoever frees the unit waits for this vCPU.
        let (Key { space, ctx, .. }, pc) = unsafe { self.left.exit(exit.0) }?;
        // SAFETY: it is in a unit.
        if let Some(to) = unsafe { self.left.known(space, ctx, pc, &may) } {
            if let Some(mut inner) = self.inner.try_lock() {
                inner.link(exit, to);
            }
            return Some((pc, Some(to)));
        }
        let mut inner = self.inner.lock();
        let to = inner.awake(space, ctx, pc, may);
        if let Some(to) = to {
            inner.know(to);
            inner.link(exit, to);
        }
        Some((pc, to))
    }

    /// Makes an exit jump straight to `to`. False, and nothing changes, if either unit is gone, `to`
    /// is not where the exit goes, or rule 4 forbids the link; but then an exit that has its address in `rax` goes to
    /// [`Stub::Lookup`] from now on.
    pub fn link(&self, exit: ExitId, to: Found) -> bool {
        let mut inner = self.inner.lock();
        let linked = inner.link(exit, to);
        if linked {
            inner.know(to);
        }
        linked
    }

    /// The lookup table for a space and a context, made when first asked for. That of
    /// [`SpaceId::GLOBAL`] is good in every space, as only units of GLOBAL are in it. `None` if there is
    /// no room: [`Cache::drop_tables`] makes some.
    ///
    /// From then on vCPU `cpu` uses no other table of this exception level, but for those that many spaces share: drops leave
    /// in it what they drop.
    #[must_use]
    pub fn table(&self, cpu: usize, space: SpaceId, ctx: Ctx) -> Option<Table> {
        let mut inner = self.inner.lock();
        loop {
            let table = inner.table(space, ctx, &self.moments);
            if let Some(table) = &table {
                inner.go_to(cpu, table);
            }
            if table.is_some() || !self.reclaim(&mut inner) {
                return table;
            }
        }
    }

    /// How often a drop may have taken tables away. Read after a `quiet`: a [`Table`] that was asked for after the
    /// same number was read is still good.
    #[must_use]
    pub fn tables_dropped(&self) -> u64 {
        orders::step();
        self.tables_dropped.0.load(Ordering::SeqCst)
    }

    /// The tables for units of a space's own and for those it [shares](SpaceId::shared). The first may have the shared ones
    /// as well. `None` as for [`Cache::table`], and the vCPU uses these two from then on.
    #[must_use]
    pub fn tables(&self, cpu: usize, space: SpaceId, ctx: Ctx) -> Option<[Table; 2]> {
        let mut inner = self.inner.lock();
        loop {
            let own = inner.table(space, ctx, &self.moments);
            let shared = inner.table(space.shared(), ctx, &self.moments);
            if let (Some(own), Some(shared)) = (own, shared) {
                inner.go_to(cpu, &own);
                return Some([own, shared]);
            }
            if !self.reclaim(&mut inner) {
                return None;
            }
        }
    }

    /// A moment behind all that was written before. A vCPU that has been quiet since then has seen it.
    #[must_use]
    pub fn moment(&self) -> Moment {
        let _inner = self.inner.lock();
        self.moments.next()
    }

    /// The host address that translated code would find for `pc` in a lookup table, if there is one. It is
    /// good for as long as that code's own finds are: until this vCPU's next `quiet`.
    #[must_use]
    pub fn look_up(&self, table: Table, pc: u64) -> Option<u64> {
        self.look_up_at(table.ctx, table.at, table.mask, pc)
    }

    /// The same by `lookup` and `lookup_mask`, for whoever has no [`Table`] at hand.
    #[must_use]
    pub fn look_up_at(&self, ctx: Ctx, at: u64, mask: u64, pc: u64) -> Option<u64> {
        let at = at.wrapping_add(pc << 2 & mask);
        // SAFETY: the area is this cache's, and lives as long.
        let entry = unsafe { self.entries[level(ctx)].load(at) }?;
        (entry.pc == pc).then_some(entry.host)
    }

    /// Writes `to` into a lookup table. False, and nothing changes, if the unit or the table is gone
    /// or the unit is of another space or context.
    pub fn enter(&self, table: Table, to: Found) -> bool {
        self.inner.lock().enter(table, to)
    }

    /// Writes what the second of a space's [`Cache::tables`] has for an address into the first as well. False, and nothing
    /// changes, if it has nothing, or a table is gone.
    pub fn enter_shared(&self, [own, shared]: [Table; 2], pc: u64) -> bool {
        self.inner.lock().enter_shared(own, shared, pc)
    }

    /// The code of an address that is in neither of a vCPU's `tables`, as [`Cache::follow`] finds it: for a space's own
    /// units. It is in them from then on, if nobody has the lock or it takes it in any case.
    ///
    /// # Safety
    ///
    /// This vCPU is not away, and what is returned is of no use to it after its next [`Cache::quiet`].
    #[must_use]
    pub unsafe fn follow_in(
        &self,
        tables: [Table; 2],
        pc: u64,
        may: impl Fn(u64) -> bool,
    ) -> Option<Found> {
        // The kernel's own units are in the second.
        let [first, second] = tables;
        let its = if first.space == SpaceId::GLOBAL {
            second
        } else {
            first
        };
        // SAFETY: the caller's word.
        if let Some(to) = unsafe { self.left.known(its.space, its.ctx, pc, &may) } {
            if let Some(mut inner) = self.inner.try_lock() {
                inner.enter_both(tables, to);
            }
            return Some(to);
        }
        let mut inner = self.inner.lock();
        let to = inner.awake(its.space, its.ctx, pc, may)?;
        inner.enter_both(tables, to).then_some(to)
    }

    /// The bytes of a frame may have changed (`ic ivau`): what was made from it is not found any more
    /// before [`Cache::compare`] has said that it is still right.
    pub fn drop_frame(&self, frame: u64) -> Moment {
        self.drop_frames(frame..=frame)
    }

    /// The same for every frame that begins in a range.
    pub fn drop_frames(&self, frames: RangeInclusive<u64>) -> Moment {
        let (first, last) = (first_of(*frames.start()), *frames.end());
        self.drop_pages(&Dropped::Frames(frames), |inner, after| {
            let from = after.map_or(Bound::Included(first), Bound::Excluded);
            let mut keys = inner.pages.range((from, Bound::Unbounded));
            keys.next()
                .map(|(&key, _)| key)
                .filter(|key| key.frame <= last)
        })
    }

    /// Bytes changed, nobody says where (`ic iallu`): drops each unit whose words are no longer the ones it was
    /// made from. `read` copies those of a page from the given one on, or says that it can't. Every page
    /// copied before this has to be copied again.
    pub fn drop_changed(&self, mut read: impl FnMut(&Key, u32, &mut [u32]) -> bool) -> Moment {
        let mut page = vec![0; PAGE as usize / 4];
        let mut inner = self.inner.lock();
        // First, so that a unit placed from here on is made of a copy taken from here on.
        inner.recent.note(self.moments.next(), Dropped::Everything);
        inner.made_room.clear();
        inner.tagged.clear();
        let mut from = 0;
        loop {
            self.reclaim(&mut inner);
            let to = inner.slots.len().min(from + COMPARED_AT_ONCE);
            for slot in from as u32..to as u32 {
                let live = inner.slots[slot].live;
                let changed = inner.placed.get(slot).filter(|_| live);
                let changed = changed.and_then(|unit| {
                    let source = unit.notes().source;
                    let read = source.ranges().all(|(start, end)| {
                        let words = page.get_mut(start as usize..end as usize);
                        words.is_some_and(|words| read(&unit.key, start, words))
                    });
                    (!read || !source.is_of(&page)).then_some(unit.key)
                });
                if let Some(key) = changed {
                    self.cut(&mut inner, key, Some(slot), Why::Changed);
                }
            }
            if to == inner.slots.len() {
                // Which of the units that others dropped meanwhile had changed, nobody knows.
                return inner.last_retired(&Dropped::Everything);
            }
            from = to;
            inner = inner.give_way();
        }
    }

    /// Addresses mean something else now (`tlbi`): drops what was reached by them, in `spaces` and the global one, and in
    /// others by a mapping [for all](Walk::for_all), or in every space if `None`. But what is a region's stays, unless `spaces` is that: the caller sees for
    /// itself which of the mappings there are others now, as few ever are.
    pub fn drop_mapping(
        &self,
        spaces: Option<RangeInclusive<SpaceId>>,
        va: RangeInclusive<u64>,
    ) -> Moment {
        const GLOBAL: RangeInclusive<SpaceId> = SpaceId::GLOBAL..=SpaceId::GLOBAL;
        let at = (va.start() & !(PAGE - 1), *va.end());
        let dropped = Dropped::Mapping(spaces.clone(), va);
        let Some(spaces) = spaces else {
            return self.drop_pages(&dropped, |inner, after| inner.places.next_own(at, after));
        };
        self.drop_pages(&dropped, |inner, after| {
            if spaces.start().as_region().is_some() {
                return inner.places.next_in(&spaces, at, after);
            }
            let past = after.is_some_and(|key| key.space == SpaceId::GLOBAL);
            let of_others = after.filter(|key| !past && !spaces.contains(&key.space));
            if of_others.is_some() {
                return inner.places.next_for_all(at, of_others, &spaces);
            }
            let own = (!past).then(|| inner.places.next_in(&spaces, at, after));
            own.flatten()
                .or_else(|| inner.places.next_in(&GLOBAL, at, after))
                .or_else(|| inner.places.next_for_all(at, None, &spaces))
        })
    }

    /// A vCPU alone has done a `TLBI`, and may run what is here of `spaces` if its own tables lead there now: `still`
    /// says so of a page by its key, for each that can be reached, in the order of the spaces and addresses, and whether
    /// by a mapping [for all](Walk::for_all). The others are dropped. What is found from here on is by a walk that is later than this.
    ///
    /// That vCPU is in no translated code meanwhile, and is [quiet](Cache::quiet) before it goes on.
    pub fn look_over(
        &self,
        spaces: &RangeInclusive<SpaceId>,
        mut still: impl FnMut(&Key) -> Option<bool>,
    ) {
        let mut inner = self.inner.lock();
        let moment = self.moments.next();
        inner.recent.note(moment, Dropped::Spaces(spaces.clone()));
        let mut last = None;
        loop {
            let pages = inner.places.of(spaces, last).take(LOOKED_AT_ONCE);
            let (mut news, mut count) = (None, 0);
            for key in pages {
                (last, count) = (Some(key), count + 1);
                let for_all = still(&key);
                if for_all.is_none() || for_all == Some(true) && !inner.places.is_for_all(&key) {
                    news = Some((key, for_all.is_some()));
                    break;
                }
            }
            match news {
                // The walk was under the lock, so no drop has overtaken it.
                Some((key, true)) => inner.wake(&key, true),
                Some((key, false)) => self.put_to_sleep(&mut inner, key),
                None if count < LOOKED_AT_ONCE => return,
                None => {}
            }
            inner = inner.give_way();
        }
    }

    /// Drops the pages that came first, so that there is room for units of `ctx` once every vCPU has been
    /// quiet since the moment returned. What still waits for that counts as room.
    pub fn make_room(&self, ctx: Ctx) -> Moment {
        let inner = self.inner.lock();
        // Which of the two ran out. Notes are those of both levels.
        if inner.noted() - inner.waiting() > inner.most_notes - inner.much() {
            return self.drop_noted(inner);
        }
        let level = level(ctx);
        let enough = (inner.code[level].area.len() / ROOM).max(1);
        let lacks = |inner: &Inner| inner.unfreed[level] < enough;
        self.drop_oldest(inner, level..level + 1, Why::Code, lacks)
    }

    /// The same for the host: gives back an eighth of the bytes that notes may take, though there may be room for
    /// more of them.
    pub fn give_back(&self) -> Moment {
        self.drop_noted(self.inner.lock())
    }

    fn drop_noted(&self, inner: Guard<'_, Inner>) -> Moment {
        let enough = inner.much();
        self.drop_oldest(inner, 0..2, Why::Notes, |inner| inner.waiting() < enough)
    }

    /// Drops the pages of these levels that came first, while `lacks` says that it isn't enough.
    fn drop_oldest(
        &self,
        mut inner: Guard<'_, Inner>,
        levels: core::ops::Range<usize>,
        why: Why,
        lacks: impl Fn(&Inner) -> bool,
    ) -> Moment {
        while lacks(&inner)
            && let Some(key) = inner.oldest(levels.clone())
        {
            inner.remember(&key);
            self.cut(&mut inner, key, None, why);
            inner = inner.give_way();
        }
        let last = inner.retired.back();
        last.map_or(Moment::PAST, |&(moment, _)| moment)
    }

    /// The addresses of these spaces mean something else now: drops their own units. Their lookup tables
    /// stay, as what is left in them leads to units they share.
    pub fn drop_spaces(&self, spaces: RangeInclusive<SpaceId>) -> Moment {
        self.drop_pages(&Dropped::Spaces(spaces.clone()), |inner, after| {
            inner.places.next_in(&spaces, (0, u64::MAX), after)
        })
    }

    /// Takes the lookup tables out of use that were asked for longest ago, so that there is room for others
    /// once every vCPU has been quiet after the moment returned. Each vCPU asks for its own again after a
    /// `quiet`, and it fills by itself.
    pub fn drop_tables(&self) -> Moment {
        let mut inner = self.inner.lock();
        let tables = inner.take_oldest_tables();
        orders::step();
        self.tables_dropped.0.fetch_add(1, Ordering::SeqCst);
        let moment = self.moments.next();
        for table in tables {
            inner.retired.push_back((moment, table));
        }
        moment
    }

    /// Puts the pages to sleep that `next` names, each the first after the one it is given. Returns the
    /// moment every vCPU must be quiet after: that of the last unit cut or put to sleep that `dropped`
    /// is for. It may have been earlier, for another reason, with a vCPU still in it.
    fn drop_pages(
        &self,
        dropped: &Dropped,
        next: impl Fn(&Inner, Option<Key>) -> Option<Key>,
    ) -> Moment {
        let mut inner = self.inner.lock();
        // Before `moment`, so that whoever has been quiet since then has seen it.
        if let Dropped::Spaces(_) = dropped {
            orders::step();
            self.tables_dropped.0.fetch_add(1, Ordering::SeqCst);
        }
        let moment = self.moments.next();
        match dropped {
            Dropped::Frames(frames) => inner.forget(frames),
            Dropped::Spaces(spaces) => {
                let begun = |table: &mut Lookup| table.unused_since = Some(moment);
                inner.lookup.for_each_of(spaces, begun);
            }
            _ => {}
        }
        // First: a unit placed from here on was translated after the change this drop is for.
        inner.recent.note(moment, dropped.clone());
        // A kernel says it of each line of a page.
        if let Dropped::Frames(frames) = dropped
            && frames.start() == frames.end()
            && let Some(changed) = inner.changed.get_mut(frames.start())
            && changed.all_asleep
        {
            changed.since = moment;
            return inner.last_retired(dropped);
        }
        let (mut last, mut passed_by) = (None, 0);
        // The note about the last page's frame that has been there since the drop came to it. Without one somebody
        // has compared it meanwhile, and pages of it may be awake again.
        let mut noted = None;
        loop {
            self.reclaim(&mut inner);
            let to = next(&inner, last);
            if let (Dropped::Frames(_), Some(Key { frame, .. })) = (dropped, last)
                && to.is_none_or(|key| key.frame != frame)
                && let Some(changed) = inner.changed.get_mut(&frame)
            {
                changed.all_asleep |= noted == Some(changed.number);
            }
            let Some(key) = to else {
                if let Dropped::Spaces(spaces) = dropped {
                    // Who asked for one of its tables before `moment` has not been quiet since then, or has
                    // it no more. Who asked later has marked it as used.
                    inner.rest_tables(spaces, moment);
                }
                return inner.last_retired(dropped);
            };
            let first = last.is_none_or(|last| last.frame != key.frame);
            last = Some(key);
            if let Dropped::Frames(_) = dropped {
                let inner = &mut *inner;
                if let Some(page) = inner.pages.get_mut(&key) {
                    page.digest = None;
                }
                let changed = inner.changed.entry(key.frame).or_insert_with(|| {
                    inner.ages += 1;
                    Changed {
                        number: inner.ages,
                        since: moment,
                        all_asleep: false,
                    }
                });
                // Another drop of it may have begun since this one.
                changed.since = changed.since.max(moment);
                noted = (first || noted == Some(changed.number)).then_some(changed.number);
            }
            if inner.pages.get(&key).is_some_and(|page| page.asleep) {
                passed_by += 1;
                if passed_by % COMPARED_AT_ONCE != 0 {
                    continue;
                }
            } else {
                self.put_to_sleep(&mut inner, key);
            }
            inner = inner.give_way();
        }
    }

    /// Cuts off a page that is awake, for whoever does not find it again by a walk.
    fn put_to_sleep(&self, inner: &mut Inner, key: Key) {
        let for_all = inner.places.is_for_all(&key);
        if inner.sleep(&key) {
            // When all is written, as for a cut. There is nothing to free then.
            let moment = self.moments.next();
            if let Some(page) = inner.pages.get_mut(&key) {
                page.slept = moment;
            }
            inner.slept += 1;
            let slept = Retired::Units(key, NONE, for_all);
            inner.retired.push_back((moment, slept));
        } else {
            self.cut(inner, key, None, Why::Dropped);
        }
    }

    /// Cuts off the units of a key, or one of them.
    fn cut(&self, inner: &mut Inner, key: Key, only: Option<u32>, why: Why) {
        let for_all = inner.places.is_for_all(&key);
        let (first, units) = inner.cut(&key, only);
        inner.gone[why as usize] += units as u64;
        // When every cut is written.
        let moment = self.moments.next();
        inner
            .retired
            .push_back((moment, Retired::Units(key, first, for_all)));
    }

    /// Frees the memory of the units dropped first, one page's, if every vCPU has been quiet since.
    /// Whoever drops a page or places a unit calls this, so what waits to be freed does not pile up.
    fn reclaim(&self, inner: &mut Inner) -> bool {
        while let Some((moment, first)) = inner.retired.front()
            && self.moments.passed(*moment)
        {
            let frees = !matches!(first, Retired::Units(_, NONE, _));
            inner.reclaim_first();
            if frees {
                return true;
            }
        }
        false
    }

    /// How full it is, and why units have gone since the start.
    pub fn tally(&self) -> Tally {
        let inner = self.inner.lock();
        let gone = |why: Why| inner.gone[why as usize];
        Tally {
            units: inner.units as u64,
            pages: inner.pages.len() as u64,
            asleep: inner.by_age[1].iter().map(|pages| pages.len() as u64).sum(),
            notes: inner.noted() as u64,
            most_notes: inner.most_notes as u64,
            code: inner.code.each_ref().map(Pool::taken),
            most_code: inner.code.each_ref().map(|pool| pool.area.len().into()),
            tables: inner.tables.each_ref().map(Pool::taken),
            most_tables: inner.tables.each_ref().map(|pool| pool.area.len().into()),
            slept: inner.slept,
            taken_over: inner.taken_over,
            gone_for_notes: gone(Why::Notes),
            gone_for_code: gone(Why::Code),
            changed: gone(Why::Changed),
            tagged: gone(Why::Tagged),
            dropped: gone(Why::Dropped),
        }
    }

    /// This vCPU is in no translated code, and its return stacks are empty.
    pub fn quiet(&self, cpu: usize) {
        self.moments.quiet(cpu);
    }

    /// The same, and it runs no translated code and uses nothing of the cache until its next
    /// [`Cache::quiet`], so nobody waits for it.
    pub fn away(&self, cpu: usize) {
        self.moments.away(cpu);
    }

    /// Whether every vCPU has been quiet since `moment`, so that the memory of what was dropped then may be used again.
    #[must_use]
    pub fn passed(&self, moment: Moment) -> bool {
        self.moments.passed(moment)
    }

    /// This vCPU is about to go into translated code. It has a full barrier next, and then asks
    /// [`Cache::missed`].
    pub fn go_in(&self, cpu: usize) {
        self.moments.go_in(cpu);
    }

    /// The latest moment that somebody waits for, or has, if this vCPU was not quiet since. Nobody waits for this one, so
    /// it goes into no unit that it took from the cache before, but to do the rest of an instruction.
    ///
    /// What was dropped to make room is not among these until it is waited for. If that kept vCPUs out as well, those that
    /// have room for one of them alone would take it from each other for ever, and none would run an instruction.
    #[must_use]
    pub fn missed(&self, cpu: usize) -> Option<Moment> {
        self.moments.missed(cpu)
    }

    /// This vCPU has come out of translated code. What it was in stays as it is until it is quiet.
    pub fn come_out(&self, cpu: usize) {
        self.moments.come_out(cpu);
    }

    /// Whether nobody runs what was dropped at `moment`, nor will: what a `dsb` waits for.
    #[must_use]
    pub fn let_go(&self, moment: Moment) -> bool {
        self.moments.let_go(moment)
    }

    /// Whether vCPU `cpu` is one that [`Cache::let_go`] still says no for.
    #[must_use]
    pub fn is_behind(&self, cpu: usize, moment: Moment) -> bool {
        self.moments.is_behind(cpu, moment)
    }

    /// The unit and the row that the host address `host` is in, if a unit's code is there. A dropped
    /// unit answers too, until its memory is used again.
    #[must_use]
    pub fn find_host(&self, host: u64) -> Option<(UnitId, Row)> {
        self.inner.lock().placed.find_host(host)
    }

    /// The row at the host address where a vCPU left a unit, with all it takes to tell the ARM CPU's state
    /// there. `None` if no unit's own code is there. The unit may have been dropped. It takes no lock.
    ///
    /// # Safety
    ///
    /// If `host` is in a code area, it is in a unit whose memory is not used again before this returns: this
    /// vCPU was in it and has not been [`Cache::quiet`] since, or nobody else uses the cache.
    #[must_use]
    pub unsafe fn origin(&self, host: u64) -> Option<Origin> {
        // SAFETY: a unit is freed once every vCPU has been quiet since its drop, by whoever uses the cache.
        unsafe { self.left.origin(host) }
    }

    /// The row behind one, where the code of an instruction ends that does not go elsewhere.
    ///
    /// # Safety
    ///
    /// What was said for [`Cache::origin`] still holds.
    #[must_use]
    pub unsafe fn behind(&self, origin: &Origin) -> Option<Origin> {
        // SAFETY: as in `origin`.
        unsafe { self.left.behind(origin) }
    }

    /// What a unit was made from.
    #[must_use]
    pub fn key(&self, id: UnitId) -> Option<Key> {
        self.inner.lock().placed(id).map(|unit| unit.key)
    }
}

impl Inner {
    fn placed(&self, id: UnitId) -> Option<&Placed> {
        let its = self.placed.generation(id.slot) == id.generation;
        self.placed.get(id.slot).filter(|_| its)
    }

    fn live(&self, id: UnitId) -> Option<&Placed> {
        self.placed(id).filter(|_| self.slots[id.slot].live)
    }

    /// Gives a space that has nothing of a page the units that another has of the same frame, if they are asleep and no
    /// vCPU can be in them: a process that ends leaves the code of its program to the next. True if it did.
    /// They stay asleep: whether the space may have them at all, `find` says.
    fn take_over(&mut self, key: &Key, moments: &Moments) -> bool {
        if key.space.0 >= SpaceId::FLAT.0 || self.pages.contains_key(key) {
            return false;
        }
        let idle = |(from, page): &(&Key, &Page)| {
            page.asleep
                && from.ctx == key.ctx
                && from.space.0 < SpaceId::FLAT.0
                && moments.passed(page.slept)
        };
        let there = Key {
            space: SpaceId(0),
            ..*key
        };
        let mut there = self.pages.range(there..).take(LOOKED_AT);
        let mut anywhere = self.pages.range(first_of(key.frame)..).take(LOOKED_AT);
        let from = there
            .find(|it| it.0.frame == key.frame && it.0.va_page == key.va_page && idle(it))
            .or_else(|| anywhere.find(|it| it.0.frame == key.frame && idle(it)));
        let Some(from) = from.map(|(from, _)| *from) else {
            return false;
        };
        let Some(page) = self.pages.remove(&from) else {
            return false;
        };
        let further = key.va_page.wrapping_sub(from.va_page);
        for slot in slots_of(&page.starts) {
            if further != 0 {
                let unit = self.placed.of(slot);
                for at in unit.notes().pcs() {
                    let at = unit.at + at;
                    self.code[level(key.ctx)].area.add(at, further);
                }
            }
            self.placed.give(slot, *key);
        }
        for slot in slots_of(&page.starts) {
            // What it leads to is awake in the other space, or shared, and right only from the same address.
            let mut own = self.slots[slot].exits;
            while own != NONE {
                let record = &self.exits[own];
                let (to, next) = (record.to, record.next);
                let stays = |to: Key| to == *key || further == 0 && key.space.leads_to(to.space);
                if to != NONE && !stays(self.placed.of(to).key) {
                    let (at, stub) = (record.displacement, record.stub);
                    self.unlink(own);
                    let distance = stub.wrapping_sub(at + 4);
                    self.code[level(key.ctx)].area.store(at, distance);
                }
                own = next;
            }
        }
        self.by_age[1][level(key.ctx)].insert(page.age, *key);
        self.pages.insert(*key, page);
        self.taken_over += 1;
        true
    }

    fn find(&mut self, key: &Key, word: u32, walk: Walk) -> Option<Found> {
        let asleep = self.pages.get(key)?.asleep;
        // A drop for another program passed a page by that is awake, if nobody had found that it is for all.
        let is_news = asleep || walk.for_all && !self.places.is_for_all(key);
        if is_news && (self.changed.contains_key(&key.frame) || self.recent.overtook(key, walk)) {
            return None;
        }
        self.wake(key, walk.for_all);
        self.start(key, word)
    }

    /// Lets addresses lead to a page's units again, if it is asleep, and notes a mapping for all.
    fn wake(&mut self, key: &Key, for_all: bool) {
        let Some(page) = self.pages.get_mut(key) else {
            return;
        };
        if for_all {
            self.places.for_all.insert(by_va(key));
        }
        if core::mem::take(&mut page.asleep) {
            let [awake, asleep] = &mut self.by_age;
            let from = core::mem::replace(&mut page.age, self.ages);
            asleep[level(key.ctx)].remove(&from);
            awake[level(key.ctx)].insert(self.ages, *key);
            self.ages += 1;
            self.places.list(key);
        }
    }

    /// The code of a page's word, whether the page is awake or not.
    fn start(&self, key: &Key, word: u32) -> Option<Found> {
        let starts = &self.pages.get(key)?.starts;
        let start = starts.get(starts.partition_point(|start| start.word < word))?;
        (start.word == word).then(|| Found {
            unit: UnitId {
                slot: start.slot,
                generation: self.placed.generation(start.slot),
            },
            pc: key.pc(word),
            host: self.host_of(level(key.ctx), start),
        })
    }

    /// The code itself of an entry, behind its gate.
    fn host_of(&self, level: usize, start: &Start) -> u64 {
        let area = &self.code[level].area;
        area.run(match start.gate() {
            Some(gate) => behind_gate(area, gate),
            None => start.host,
        })
    }

    /// The code of an address in the pages that are awake, of a space and of those that all of its vCPUs share.
    /// `may` as for [`Cache::follow`].
    fn awake(&self, space: SpaceId, ctx: Ctx, pc: u64, may: impl Fn(u64) -> bool) -> Option<Found> {
        let mut spaces = space
            .reaches()
            .filter(|space| space.as_region().is_none() || may(pc));
        spaces.find_map(|space| {
            let (first, last) = (pc & !(PAGE - 1), pc);
            self.places
                .at(space, first, last)
                .filter(|key| key.ctx == ctx)
                .find_map(|key| self.start(&key, ((pc - key.va_page) / 4) as u32))
        })
    }

    /// Writes a unit at `at`, where there is room. `None`, and nothing changes, if something it needs
    /// is out of reach.
    fn place(
        &mut self,
        key: Key,
        at: u32,
        ready: Ready<'_>,
        addresses: &dyn Addresses,
    ) -> Option<UnitId> {
        let Ready {
            view,
            len,
            notes,
            kept,
        } = ready;
        let code_len = view.code.len() as u32;
        let level = level(key.ctx);
        let base = self.code[level].area.run(at);
        let gates = if key.is_gated() {
            let gates = addresses.gates()?;
            displacement(base, gates.walk)?;
            self.gates = Some(gates);
            self.gates
        } else {
            None
        };
        let link = addresses.stub(Stub::Link, key.ctx)?;
        // Every displacement in the unit lies between these two.
        displacement(base, link)?;
        displacement(base + u64::from(len) - 4, link)?;
        let area = &mut self.code[level].area;
        area.copy(at, view.code);
        relocate(area, at, view.relocs().flatten(), &key, addresses, gates)?;

        let slot = match self.free_slots {
            NONE => self.slots.len() as u32,
            free => free,
        };
        if !self.placed.make(slot) {
            return None;
        }
        let lookup = match gates {
            Some(gates) => Some(gates.lookup),
            None => addresses.stub(Stub::Lookup, key.ctx),
        };
        let mut exits = NONE;
        for (index, exit) in (0..).zip(view.exits()) {
            let (displacement, stub) = (at + exit.host + 1, at + code_len + index * EXIT_STUB_LEN);
            let lookup = lookup.filter(|_| exit.in_rax);
            let lookup = lookup.and_then(|to| {
                let from = self.code[level].area.run(displacement);
                x86::displacement(from, to)
            });
            exits = self.add_exit(ExitRecord {
                next: exits,
                displacement,
                stub,
                lookup: lookup.unwrap_or(0),
                to: NONE,
                before: NONE,
                after: NONE,
            });
            self.placed.put_exit(exits, slot, exit.word);
            write_exit(
                &mut self.code[level].area,
                displacement,
                stub,
                ExitId(exits),
                link,
            );
        }

        let id = UnitId {
            slot,
            generation: self.placed.generation(slot),
        };
        self.units += 1;
        self.notes += kept;
        let state = Slot {
            live: true,
            len,
            exits,
            linked_here: NONE,
            next: NONE,
            notes: kept as u32,
            gates: NONE,
        };
        if slot as usize == self.slots.len() {
            self.slots.push(state);
        } else {
            self.free_slots = core::mem::replace(&mut self.slots[slot], state).next;
        }
        let placed = Placed {
            key,
            at,
            code_len,
            notes,
        };
        self.placed.put(slot, len, placed);
        let page = self.pages.entry(key).or_default();
        let starts = &mut page.starts;
        if starts.is_empty() {
            page.age = self.ages;
            self.ages += 1;
            self.by_age[0][level].insert(page.age, key);
            self.notes += PAGE_NOTES;
            self.places.list(&key);
        }
        let entries = view.entries();
        if starts.capacity() - starts.len() < entries.len() {
            // In small steps: a page has some hundred in the end, and is kept for long.
            starts.reserve_exact(entries.len().max(starts.len() / 8));
        }
        let new = entries.map(|entry| Start {
            word: entry.word,
            host: at + entry.host,
            slot,
        });
        // Behind what is there for the same word, which stays the one that is found.
        if new.len() > FEW {
            starts.extend(new);
            starts.sort_by_key(|start| start.word);
        } else {
            for new in new {
                let behind = starts.partition_point(|other| other.word <= new.word);
                starts.insert(behind, new);
            }
        }
        Some(id)
    }

    fn add_exit(&mut self, exit: ExitRecord) -> u32 {
        let id = self.free_exits;
        if id == NONE {
            return self.exits.push(exit);
        }
        self.free_exits = self.exits[id].next;
        self.exits[id] = exit;
        id
    }

    /// Notes where a vCPU goes. What is only linked beforehand is not noted: it would take the place of what runs.
    fn know(&mut self, to: Found) {
        if let Some(key) = self.live(to.unit).map(|unit| unit.key) {
            self.placed.know(&key, to);
        }
    }

    fn link(&mut self, exit: ExitId, to: Found) -> bool {
        let Some((slot, from, pc)) = self.placed.exit(exit.0) else {
            return false;
        };
        let Some(target) = self.live(to.unit) else {
            return false;
        };
        let reachable = from.key.space.leads_to(target.key.space);
        // Whoever is in a unit of a region may enter its others in that part, and nobody else may.
        let part = |key: &Key| (key.space, key.va_page >> SpaceId::PART_BITS);
        let straight = part(&from.key) == part(&target.key);
        let (from, target) = (from.key, target.key);
        // One context is one level, so both are in one area.
        if !self.slots[slot].live || pc != to.pc || from.ctx != target.ctx {
            return false;
        }
        let (level, record) = (level(from.ctx), &self.exits[exit.0]);
        let at = record.displacement;
        if !reachable {
            // It would ask in vain each time.
            if record.lookup != 0 && record.to == NONE {
                self.code[level].area.store(at, record.lookup);
            }
            return false;
        }
        let to_host = if straight {
            Some(to.host)
        } else {
            self.way_to(&target, to)
        };
        let run = self.code[level].area.run(at);
        let Some(distance) = to_host.and_then(|to| displacement(run, to)) else {
            return false;
        };
        self.unlink(exit.0);
        let after = core::mem::replace(&mut self.slots[to.unit.slot].linked_here, exit.0);
        if after != NONE {
            self.exits[after].before = exit.0;
        }
        let record = &mut self.exits[exit.0];
        (record.to, record.before, record.after) = (to.unit.slot, NONE, after);
        self.code[level].area.store(at, distance);
        true
    }

    /// Links the exits of a page's unit to what they lead to, if that is there and awake: a walk would find it.
    fn link_own(&mut self, key: &Key, slot: u32) {
        let is_its = self.placed.get(slot).is_some_and(|unit| unit.key == *key);
        if !is_its || !self.slots[slot].live {
            return;
        }
        let mut next = self.slots[slot].exits;
        while next != NONE {
            let exit = next;
            let record = &self.exits[exit];
            next = record.next;
            if record.to != NONE {
                continue;
            }
            let Some((_, _, pc)) = self.placed.exit(exit) else {
                continue;
            };
            let inside = pc.wrapping_sub(key.va_page);
            let to = if inside < PAGE {
                self.start(key, inside as u32 / 4)
            } else {
                // What programs share is behind a gate, which looks whether this one has it there.
                self.awake(key.space, key.ctx, pc, |_| true)
            };
            if let Some(to) = to {
                self.link(ExitId(exit), to);
            }
        }
    }

    /// Forgets where an exit is linked to. The jump itself stays.
    fn unlink(&mut self, exit: u32) {
        let record = &mut self.exits[exit];
        let to = core::mem::replace(&mut record.to, NONE);
        let (before, after) = (record.before, record.after);
        if to == NONE {
            return;
        }
        if after != NONE {
            self.exits[after].before = before;
        }
        if before == NONE {
            self.slots[to].linked_here = after;
        } else {
            self.exits[before].after = after;
        }
    }

    fn table(&mut self, space: SpaceId, ctx: Ctx, moments: &Moments) -> Option<Table> {
        let len = self.len_of(space);
        self.asked += 1;
        let number = if let Some(number) = self.lookup.number((space, ctx)) {
            number
        } else {
            let level = level(ctx);
            // Those are spaces' own.
            let idle = (!is_of_many(space)).then(|| self.take_idle(level, moments));
            let (at, empty) = match idle.flatten() {
                Some(Lookup { at, shared, .. }) => (at, !shared),
                None => (self.tables[level].extents.take(len)?, false),
            };
            if !empty {
                self.tables[level].area.empty_entries(at, len);
            }
            self.lookup.add(Lookup {
                whose: (space, ctx),
                at,
                shared: false,
                unused_since: None,
                asked: 0,
                idle: None,
                clear_to: self.lookup.gone[level].count(),
            })
        };
        let asked = self.asked;
        let lookup = self.use_table(number, (space, ctx))?;
        lookup.asked = asked;
        let at = lookup.at;
        let mask = u64::from(len - size_of::<Entry>() as u32);
        Some(Table {
            at: self.tables[level(ctx)].area.run(at),
            mask,
            space,
            ctx,
            number,
        })
    }

    /// A vCPU begins to use a table: clears it of the units that went while none did. In one of many spaces are only units
    /// of its own, which every drop clears it of.
    fn go_to(&mut self, cpu: usize, table: &Table) {
        if is_of_many(table.space) {
            return;
        }
        let level = level(table.ctx);
        let Some(from) = self.lookup.go(cpu, level, table.number) else {
            return;
        };
        let Some(&Lookup { at, .. }) = self.lookup.of((table.space, table.ctx)) else {
            return;
        };
        let (code, area) = (&self.code[level].area, &mut self.tables[level].area);
        let Some(gone) = self.lookup.gone[level].since(from) else {
            return area.empty_entries(at, self.table_len[0]);
        };
        for (offset, host) in gone {
            let offset = offset & table.mask as u32;
            area.clear_entry(at + offset, code.run(host), Entry::empty(offset));
        }
    }

    /// The end of a drop of spaces, whose tables may not be needed again: an ASID is given to one program
    /// after the other, and nothing says which drop is a program's end. If another drop of a space has begun
    /// meanwhile, there may still be something in its table, and that one sees to it.
    fn rest_tables(&mut self, spaces: &RangeInclusive<SpaceId>, since: Moment) {
        let idle = &mut self.idle;
        self.lookup.for_each_of(spaces, |lookup| {
            let (space, ctx) = lookup.whose;
            // The others have another size, and are needed again.
            let own = !is_of_many(space);
            if own && lookup.unused_since == Some(since) && lookup.idle.is_none() {
                lookup.idle = Some(since);
                idle[level(ctx)].insert((since, space, ctx));
            }
        });
    }

    /// The bytes of a space's table.
    fn len_of(&self, space: SpaceId) -> u32 {
        self.table_len[usize::from(is_of_many(space))]
    }

    /// Someone uses a table, if there is one.
    fn use_table(&mut self, number: u32, whose: Whose) -> Option<&mut Lookup> {
        let lookup = self.lookup.get(number, whose)?;
        lookup.unused_since = None;
        if let Some(since) = lookup.idle.take() {
            let (space, ctx) = whose;
            self.idle[level(ctx)].remove(&(since, space, ctx));
        }
        Some(lookup)
    }

    /// Takes the table that has been idle for longest out of use, if no vCPU has it.
    fn take_idle(&mut self, level: usize, moments: &Moments) -> Option<Lookup> {
        let &(since, space, ctx) = self.idle[level].first()?;
        if !moments.passed(since) {
            return None;
        }
        self.idle[level].pop_first();
        self.lookup.remove((space, ctx))
    }

    /// Takes a part of each level's lookup tables out of use: first those of spaces that were dropped, then
    /// those asked for longest ago.
    fn take_oldest_tables(&mut self) -> Vec<Retired> {
        let mut taken = Vec::new();
        for level in 0..self.tables.len() {
            let its = self.lookup.iter();
            let mut by_age: Vec<_> = its
                .filter(|lookup| self::level(lookup.whose.1) == level)
                .map(|lookup| (lookup.idle.is_none(), lookup.asked, lookup.whose))
                .collect();
            by_age.sort_unstable();
            by_age.truncate(by_age.len().div_ceil(ROOM as usize));
            for (_, _, (space, ctx)) in by_age {
                if let Some(Lookup { at, idle, .. }) = self.lookup.remove((space, ctx)) {
                    if let Some(since) = idle {
                        self.idle[level].remove(&(since, space, ctx));
                    }
                    let len = self.len_of(space);
                    taken.push(Retired::Table { level, at, len });
                }
            }
        }
        taken
    }

    /// The bytes that everything kept about units takes from the allocator.
    fn noted(&self) -> usize {
        let records = self.slots.bytes() + self.exits.bytes() + self.placed.bytes();
        self.notes + self.retired.bytes() + records
    }

    /// Those of them that come free once every vCPU has been quiet.
    fn waiting(&self) -> usize {
        self.unfreed_notes + self.retired.bytes()
    }

    /// How many bytes there may be, of notes or of a level's code.
    fn most(&self, what: Why, level: usize) -> usize {
        match what {
            Why::Code => self.code[level].area.len() as usize,
            _ => self.most_notes,
        }
    }

    /// The bytes of notes, or of a level's code, that no drop has let go of.
    fn stays(&self, what: Why, level: usize) -> usize {
        match what {
            Why::Code => self.code[level].taken() as usize - self.unfreed[level] as usize,
            _ => self.noted() - self.waiting(),
        }
    }

    /// How many bytes of notes are made free at once.
    fn much(&self) -> usize {
        (self.most_notes / ROOM as usize).max(1)
    }

    fn most_remembered(&self) -> usize {
        /// Of one digest or list, and its key.
        const EACH: usize = 128;
        REMEMBERED.min(self.most_notes / 16 / EACH)
    }

    /// The page to make room first, of these levels: the one that has been asleep for longest, or if none is,
    /// awake.
    fn oldest(&self, levels: core::ops::Range<usize>) -> Option<Key> {
        let [awake, asleep] = &self.by_age;
        [asleep, awake].into_iter().find_map(|by_age| {
            let firsts = by_age[levels.clone()]
                .iter()
                .filter_map(BTreeMap::first_key_value);
            firsts.min_by_key(|&(age, _)| age).map(|(_, key)| *key)
        })
    }

    /// Keeps the digest of a page whose units are about to go, though its words stay.
    fn remember(&mut self, key: &Key) {
        if let Some(digest) = self.pages.get(key).and_then(|page| page.digest) {
            if self.made_room.len() >= self.most_remembered() {
                self.made_room.clear();
            }
            self.made_room.insert(*key, digest);
        }
    }

    /// Whether anything is made from a frame.
    fn has_page(&self, frame: u64) -> bool {
        let page = self.pages.range(first_of(frame)..).next();
        page.is_some_and(|(key, _)| key.frame == frame)
    }

    /// Forgets the digests that the frames' pages left behind: a few for each, one for each place it is
    /// mapped at. And which of its words met tags, if no unit is there whose words will be compared.
    fn forget(&mut self, frames: &RangeInclusive<u64>) {
        let first = first_of(*frames.start());
        while let Some((&key, _)) = self.made_room.range(first..).next()
            && key.frame <= *frames.end()
        {
            self.made_room.remove(&key);
        }
        let met: Vec<u64> = self.tagged.range(frames.clone()).map(|(&f, _)| f).collect();
        for frame in met {
            if !self.has_page(frame) {
                self.tagged.remove(&frame);
            }
        }
    }

    /// Where the code is for who comes from elsewhere: that itself, or the gate in front of a region's, which the first to
    /// come has made. `None`: there is no room.
    fn way_to(&mut self, key: &Key, to: Found) -> Option<u64> {
        if !key.is_gated() {
            return Some(to.host);
        }
        let word = (to.pc.wrapping_sub(key.va_page) / 4) as u32;
        let starts = &mut self.pages.get_mut(key)?.starts;
        let first = starts.partition_point(|start| start.word < word);
        let start = starts[first..]
            .iter_mut()
            .find(|start| start.slot == to.unit.slot)
            .filter(|start| start.word == word)?;
        let level = level(key.ctx);
        let Pool { area, extents } = &mut self.code[level];
        if let Some(gate) = start.gate() {
            return Some(area.run(gate));
        }
        let gates = self.gates?;
        let last = &mut self.slots[start.slot].gates;
        let (before, n) = match *last {
            NONE => (NONE, Block::GATES),
            block => Block::read(area, block),
        };
        let (block, before, n) = if n == Block::GATES {
            let block = extents.take(Block::LEN)?;
            self.placed.lend(level, block, start.slot);
            (block, *last, 0)
        } else {
            (*last, before, n)
        };
        let at = Block::gate(block, n);
        let flag = gates.flags + u32::from(SpaceId::part(key.va_page));
        let code = gate_to(area.run(at), to.host, flag, to.pc, gates.walk);
        // Nothing leads there yet.
        area.copy(at, &code);
        area.store(block, Block::head(before, n + 1));
        *last = block;
        start.host = at | Start::GATE;
        Some(area.run(at))
    }

    /// The blocks of a unit's gates.
    fn blocks(&self, level: usize, slot: u32) -> impl Iterator<Item = u32> {
        let area = &self.code[level].area;
        let some = |block: u32| (block != NONE).then_some(block);
        let last = some(self.slots[slot].gates);
        core::iter::successors(last, move |&block| some(Block::read(area, block).0))
    }

    fn enter(&mut self, table: Table, to: Found) -> bool {
        let Some(key) = self.live(to.unit).map(|unit| unit.key) else {
            return false;
        };
        let whose = (table.space, table.ctx);
        let level = level(table.ctx);
        let is_own = key.space == table.space;
        if key.ctx != table.ctx
            || !table.space.leads_to(key.space)
            || is_of_many(table.space) && !is_own
        {
            return false;
        }
        // One that went is another's by now, or its space has got another.
        let Some(lookup) = self.lookup.get(table.number, whose) else {
            return false;
        };
        let (at, area) = (lookup.at, &mut self.tables[level].area);
        if area.run(at) != table.at {
            return false;
        }
        self.placed.know(&key, to);
        lookup.shared |= !is_own;
        let Some(host) = self.way_to(&key, to) else {
            return false;
        };
        let area = &mut self.tables[level].area;
        let entry = Entry { pc: to.pc, host };
        area.store_entry(at + entry_offset(to.pc, table.mask), entry);
        self.use_table(table.number, whose);
        true
    }

    /// Enters a unit in those of a vCPU's tables that may have it. False if none does.
    fn enter_both(&mut self, [first, second]: [Table; 2], to: Found) -> bool {
        let entered = self.enter(first, to);
        second.at != first.at && self.enter(second, to) || entered
    }

    fn enter_shared(&mut self, own: Table, shared: Table, pc: u64) -> bool {
        let level = level(own.ctx);
        let tables = [own, shared].map(|table| {
            let lookup = self.lookup.get(table.number, (table.space, table.ctx))?;
            let is_there = self.tables[level].area.run(lookup.at) == table.at;
            is_there.then_some(lookup.at + entry_offset(pc, table.mask))
        });
        let ([Some(to), Some(from)], true) = (
            tables,
            own.ctx == shared.ctx && own.space.leads_to(shared.space),
        ) else {
            return false;
        };
        let area = &mut self.tables[level].area;
        // What is dropped is taken out of the first after this as well, under the same lock.
        let entry = area.entry(from);
        if entry.pc != pc {
            return false;
        }
        area.store_entry(to, entry);
        let whose = (own.space, own.ctx);
        if let Some(lookup) = self.lookup.get(own.number, whose) {
            lookup.shared = true;
        }
        self.use_table(own.number, whose);
        true
    }

    /// Makes the units of a key, or one of them, impossible to reach: the links to them, then their
    /// table entries, then themselves. Their memory stays as it is. Returns the slot of the first, or
    /// [`NONE`], and how many there are.
    fn cut(&mut self, key: &Key, only: Option<u32>) -> (u32, usize) {
        let level = level(key.ctx);
        let Some(page) = self.pages.get_mut(key) else {
            return (NONE, 0);
        };
        let cut: Vec<Start> = match only {
            None => core::mem::take(&mut page.starts),
            Some(slot) => page
                .starts
                .extract_if(.., |start| start.slot == slot)
                .collect(),
        };
        if page.starts.is_empty() {
            self.by_age[usize::from(page.asleep)][level].remove(&page.age);
            self.notes -= PAGE_NOTES;
            self.pages.remove(key);
            self.places.unlist(key);
            if self.changed.contains_key(&key.frame) && !self.has_page(key.frame) {
                self.changed.remove(&key.frame);
            }
        }
        let slots = slots_of(&cut);
        let mut first = NONE;
        for &slot in slots.iter().rev() {
            self.cut_links(slot, None);
            let unit = &mut self.slots[slot];
            assert!(unit.live, "a unit was dropped twice");
            unit.live = false;
            unit.next = core::mem::replace(&mut first, slot);
            let (len, notes, mut own) = (unit.len, unit.notes, unit.exits);
            let gates = self.blocks(level, slot).count() as u32 * Block::LEN;
            self.unfreed[level] += len.next_multiple_of(GRAIN) + gates;
            self.unfreed_notes += notes as usize;
            while own != NONE {
                self.unlink(own);
                own = self.exits[own].next;
            }
        }
        self.clear_entries(key, &cut);
        (first, slots.len())
    }

    /// Makes the units of a page impossible to reach, but for whoever finds them again by a walk. False,
    /// and nothing changes, if that can't be.
    fn sleep(&mut self, key: &Key) -> bool {
        let Some(page) = self.pages.get_mut(key) else {
            return false;
        };
        let starts = core::mem::take(&mut page.starts);
        let slots = slots_of(&starts);
        let can = slots
            .iter()
            .all(|&slot| self.placed.generation(slot) != u32::MAX);
        if can {
            // First, as whoever finds a unit takes the generation it has as long as it is there.
            self.clear_entries(key, &starts);
            for slot in slots {
                self.cut_links(slot, Some(key));
                // What was found by an older walk is not to be linked or entered any more.
                self.placed.renew(slot);
            }
        }
        let Some(page) = self.pages.get_mut(key) else {
            return false;
        };
        (page.starts, page.asleep) = (starts, can);
        if can {
            let [awake, asleep] = &mut self.by_age;
            let from = core::mem::replace(&mut page.age, self.ages);
            awake[level(key.ctx)].remove(&from);
            asleep[level(key.ctx)].insert(self.ages, *key);
            self.ages += 1;
            self.places.unlist(key);
        }
        can
    }

    /// Has the exits that are linked to a unit ask again, but for those of the page `but`.
    fn cut_links(&mut self, slot: u32, but: Option<&Key>) {
        let mut linked = self.slots[slot].linked_here;
        while linked != NONE {
            let record = &self.exits[linked];
            let next = record.after;
            let (at, stub) = (record.displacement, record.stub);
            let from = self.placed.exit(linked).map(|(_, from, _)| from.key);
            if let Some(from) = from
                && Some(&from) != but
            {
                self.unlink(linked);
                // Both are in one area, less than 2 GiB long.
                let distance = stub.wrapping_sub(at + 4);
                self.code[level(from.ctx)].area.store(at, distance);
            }
            linked = next;
        }
    }

    /// Takes a page's units out of what vCPUs know, and out of the lookup tables: of its own space's, and if others
    /// lead there, of those that vCPUs use. The rest are cleared when a vCPU comes to them.
    fn clear_entries(&mut self, key: &Key, starts: &[Start]) {
        let level = level(key.ctx);
        for start in starts {
            let host = self.host_of(level, start);
            self.placed.forget(key, key.pc(start.word), host);
        }
        let is_shared = is_of_many(key.space);
        // No table has a region's unit but by its gate.
        let ways = starts
            .iter()
            .filter(|start| !key.is_gated() || start.gate().is_some());
        let host = |start: &Start| start.host & !Start::GATE;
        let others = self.lookup.used(level).filter(|lookup| {
            let (space, ctx) = lookup.whose;
            is_shared && ctx == key.ctx && space != key.space && space.leads_to(key.space)
        });
        let own = self.lookup.of((key.space, key.ctx));
        for lookup in own.into_iter().chain(others) {
            let mask = u64::from(self.len_of(lookup.whose.0) - size_of::<Entry>() as u32);
            let area = &mut self.tables[level].area;
            for start in ways.clone() {
                let offset = entry_offset(key.pc(start.word), mask);
                let host = self.code[level].area.run(host(start));
                area.clear_entry(lookup.at + offset, host, Entry::empty(offset));
            }
        }
        if is_shared {
            for start in ways {
                let offset = entry_offset(key.pc(start.word), u64::MAX);
                self.lookup.gone[level].note((offset, host(start)));
            }
        }
    }

    /// When the last unit or table that `dropped` is for was cut, of those that still have their
    /// memory.
    fn last_retired(&self, dropped: &Dropped) -> Moment {
        let hit = |retired: &Retired| match retired {
            Retired::Units(key, _, for_all) => dropped.hits(key, *for_all),
            Retired::Table { .. } => false,
        };
        let last = self.retired.iter().rfind(|(_, retired)| hit(retired));
        last.map_or(Moment::PAST, |&(moment, _)| moment)
    }

    /// Frees what was dropped first. No vCPU can be in it.
    fn reclaim_first(&mut self) {
        let mut dropped = match self.retired.pop_front() {
            None => return,
            Some((_, Retired::Table { level, at, len })) => {
                return self.tables[level].extents.give(at, len);
            }
            Some((_, Retired::Units(_, first, _))) => first,
        };
        while dropped != NONE {
            let slot = dropped;
            let Slot {
                len,
                exits,
                notes,
                next,
                ..
            } = self.slots[slot];
            dropped = next;
            let Some(unit) = self.placed.take(slot) else {
                continue;
            };
            let level = level(unit.key.ctx);
            let gates: Vec<u32> = self.blocks(level, slot).collect();
            for block in gates {
                self.code[level].extents.give(block, Block::LEN);
                self.unfreed[level] -= Block::LEN;
            }
            self.code[level].extents.give(unit.at, len);
            self.unfreed[level] -= len.next_multiple_of(GRAIN);
            self.units -= 1;
            self.notes -= notes as usize;
            self.unfreed_notes -= notes as usize;
            let mut exit = exits;
            while exit != NONE {
                let next = core::mem::replace(&mut self.exits[exit].next, self.free_exits);
                self.free_exits = exit;
                exit = next;
            }
            // A generation that has gone round could name an old unit: leave the slot out.
            if self.placed.renew(slot) {
                self.slots[slot].next = core::mem::replace(&mut self.free_slots, slot);
            }
        }
    }
}

/// What placing a unit takes, as far as it is known before the lock is taken.
struct Ready<'a> {
    view: View<'a>,
    /// The bytes of its code with the stubs of its exits.
    len: u32,
    /// What is kept about it.
    notes: Box<[u8]>,
    /// The bytes of the allocations that stay.
    kept: usize,
}

impl Ready<'_> {
    /// `None` if it is too long.
    fn new(image: &Image) -> Option<Ready<'_>> {
        let view = image.view();
        let stubs = u32::try_from(view.exits().len()).ok()?;
        let code = u32::try_from(view.code.len()).ok()?;
        let notes: Box<[u8]> = view.notes.into();
        Some(Ready {
            len: code.checked_add(stubs.checked_mul(EXIT_STUB_LEN)?)?,
            // The block that a page's vector is in may be twice as large as what it needs.
            kept: UNIT_NOTES + block(&*notes) + 2 * view.entries().len() * size_of::<Start>(),
            view,
            notes,
        })
    }
}

/// The slots of the units that are entered there.
fn slots_of(starts: &[Start]) -> Vec<u32> {
    let mut slots: Vec<u32> = starts.iter().map(|start| start.slot).collect();
    slots.sort_unstable();
    slots.dedup();
    slots
}

/// The first key there can be of a frame.
fn first_of(frame: u64) -> Key {
    Key {
        frame,
        va_page: 0,
        ctx: Ctx(0),
        space: SpaceId(0),
    }
}

fn by_va(key: &Key) -> (u64, SpaceId, u64, Ctx) {
    (key.va_page, key.space, key.frame, key.ctx)
}

fn by_space(key: &Key) -> (SpaceId, u64, u64, Ctx) {
    (key.space, key.va_page, key.frame, key.ctx)
}

/// Where the entry of `pc` is in a table with `mask`, in bytes.
fn entry_offset(pc: u64, mask: u64) -> u32 {
    (pc << 2 & mask) as u32
}
