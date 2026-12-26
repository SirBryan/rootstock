//! Translated code in memory (docs/interfaces.md, section 7): units are placed, found, linked to one
//! another and dropped, and their space is used again once no vCPU can be in it.
//!
//! How a vCPU uses it, in the order that keeps rules 3 to 6 of section 9:
//!
//! 1. [`Cache::now`], then walk the ARM page tables and copy the page, then [`Cache::find`]; if there
//!    is nothing, translate and [`Cache::place`]. If a drop overtook the copy, start again.
//! 2. [`Cache::enter`] or [`Cache::link`], so that translated code gets there by itself next time.
//! 3. When asked, leave translated code, empty the return stacks and call [`Cache::quiet`]. From
//!    then on it uses nothing it had from the cache before: no address, [`Found`], [`ExitId`] or
//!    [`Table`], so it asks for its table again.
//!    Before it runs translated code again, it runs a serializing instruction, as `iret` is.
//!
//! The locks inside are held with interrupts off in the monitor: its caller sees to that.
//! Hot paths are [`Cache::find`], [`Cache::link`] and [`Cache::enter`], which don't allocate but for
//! the list of links into a unit.
#![no_std]
extern crate alloc;

mod area;
mod extents;
mod lock;
#[cfg(test)]
mod model;
mod moments;
mod side;
pub mod store;
#[cfg(test)]
mod tests;
mod x86;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::ops::RangeInclusive;

use unit::{Ctx, EntryPoint, Malformed, RegisterMap, Row, SpaceId, Stub, Unit};

pub use area::{Area, Entry};
use extents::Extents;
use lock::Lock;
pub use moments::Moment;
use moments::{Dropped, Moments, Recent};
use side::Side;
use x86::{EXIT_STUB_LEN, displacement, relocate, write_exits};

/// The largest ARM page.
pub const PAGE: u64 = 16384;

/// What a unit was translated from: a frame, mapped at an address, in a context and a space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    /// The ARM physical address of the page.
    pub frame: u64,
    /// The address it is mapped at.
    pub va_page: u64,
    pub ctx: Ctx,
    /// [`SpaceId::GLOBAL`] for the kernel and Apple's shared region.
    pub space: SpaceId,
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
    /// Its code.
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
    /// The ARM instruction's address, and its word.
    pub pc: u64,
    pub instruction: u32,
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
}

/// Why a unit was not placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceError {
    /// The unit breaks its own rules, or uses words past the page's.
    Malformed(Malformed),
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
}

/// The memory for one exception level.
pub struct Level {
    pub code: Area,
    pub tables: Area,
}

/// Translated code, for every vCPU of a machine.
pub struct Cache {
    moments: Moments,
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
}

struct Inner {
    /// EL0's, EL1's.
    code: [Pool; 2],
    tables: [Pool; 2],
    /// Bytes of each lookup table: a power of two.
    table_len: u32,
    slots: Vec<Slot>,
    free_slots: Vec<u32>,
    exits: Vec<ExitRecord>,
    free_exits: Vec<u32>,
    by_key: BTreeMap<Key, Vec<u32>>,
    by_va: BTreeSet<(u64, SpaceId, u32)>,
    by_space: BTreeSet<(SpaceId, u32)>,
    /// First code address to slot, with the dropped units that still have their memory.
    by_host: [BTreeMap<u32, u32>; 2],
    lookup: BTreeMap<(SpaceId, Ctx), u32>,
    retired: VecDeque<(Moment, Retired)>,
    recent: Recent,
}

struct Slot {
    generation: u32,
    unit: Option<Placed>,
}

struct Placed {
    key: Key,
    /// It can still be found. A dropped unit stays until no vCPU can be in it.
    live: bool,
    at: u32,
    /// Its bytes, with the stubs of its exits.
    len: u32,
    /// The bytes of the unit's own code.
    code_len: u32,
    entries: Box<[EntryPoint]>,
    side: Side,
    maps: Box<[RegisterMap]>,
    used: Box<[core::ops::Range<u32>]>,
    /// The words of `used`, one range after the other.
    words: Box<[u32]>,
    exits: Box<[ExitId]>,
    /// The exits linked to this unit.
    linked_here: Vec<ExitId>,
}

/// Dropped, with memory that a vCPU may still be using.
enum Retired {
    Unit(u32),
    Table { level: usize, at: u32 },
}

struct ExitRecord {
    slot: u32,
    /// Offset of the displacement in the area.
    displacement: u32,
    /// Offset of the stub that asks for the link.
    stub: u32,
    /// The ARM address it goes to.
    pc: u64,
    /// The slot it is linked to.
    to: Option<u32>,
}

impl Placed {
    /// Whether `same` holds for every range of words.
    fn is_same(&self, same: &mut impl FnMut(&Key, u32, &[u32]) -> bool) -> bool {
        let mut words = &*self.words;
        self.used.iter().all(|range| {
            let (these, rest) = words.split_at(range.len());
            words = rest;
            same(&self.key, range.start, these)
        })
    }
}

/// How many units `drop_changed` compares at one taking of the lock.
const COMPARED_AT_ONCE: usize = 64;

fn level(ctx: Ctx) -> usize {
    usize::from(ctx.has(Ctx::EL1))
}

impl Cache {
    /// A cache for vCPUs 0 to `cpus` less one, each of them away, with lookup tables of
    /// `table_entries`, rounded up to a power of two.
    #[must_use]
    pub fn new(user: Level, kernel: Level, cpus: usize, table_entries: u32) -> Cache {
        let entries = table_entries.clamp(4, 1 << 24).next_power_of_two();
        Cache {
            moments: Moments::new(cpus),
            inner: Lock::new(Inner {
                code: [Pool::new(user.code), Pool::new(kernel.code)],
                tables: [Pool::new(user.tables), Pool::new(kernel.tables)],
                table_len: entries * size_of::<Entry>() as u32,
                slots: Vec::new(),
                free_slots: Vec::new(),
                exits: Vec::new(),
                free_exits: Vec::new(),
                by_key: BTreeMap::new(),
                by_va: BTreeSet::new(),
                by_space: BTreeSet::new(),
                by_host: [BTreeMap::new(), BTreeMap::new()],
                lookup: BTreeMap::new(),
                retired: VecDeque::new(),
                recent: Recent::new(),
            }),
        }
    }

    /// The moment to give [`Cache::place`]. Take it before the walk and the copy of the page.
    #[must_use]
    pub fn now(&self) -> Moment {
        self.moments.now()
    }

    /// The code of a page's word, counted from the page's first.
    #[must_use]
    pub fn find(&self, key: &Key, word: u32) -> Option<Found> {
        self.inner.lock().find(key, word)
    }

    /// Copies a unit into memory. `words` is the copy of the page it was made from, taken after
    /// `since`.
    pub fn place(
        &self,
        key: Key,
        since: Moment,
        words: &[u32],
        unit: &Unit,
        addresses: &dyn Addresses,
    ) -> Result<UnitId, PlaceError> {
        unit.check().map_err(PlaceError::Malformed)?;
        if unit
            .used
            .last()
            .is_some_and(|last| last.end as usize > words.len())
        {
            return Err(PlaceError::Malformed(Malformed::Used));
        }
        let mut inner = self.inner.lock();
        if inner.recent.overtook(&key, since, self.moments.now()) {
            return Err(PlaceError::Overtaken);
        }
        inner.reclaim(self.moments.oldest());
        inner.place(key, words, unit, addresses)
    }

    /// Where an exit goes. It answers for a dropped unit too, until the vCPU's next `quiet`.
    #[must_use]
    pub fn target(&self, exit: ExitId) -> Option<u64> {
        self.inner
            .lock()
            .exits
            .get(exit.0 as usize)
            .map(|exit| exit.pc)
    }

    /// Makes an exit jump straight to `to`. False, and nothing changes, if either unit is gone, `to`
    /// is not where the exit goes, or rule 4 forbids the link.
    pub fn link(&self, exit: ExitId, to: Found) -> bool {
        self.inner.lock().link(exit, to)
    }

    /// The lookup table for a space and a context, made when first asked for. `None` if there is no
    /// room: drop a space that is not in use.
    #[must_use]
    pub fn table(&self, space: SpaceId, ctx: Ctx) -> Option<Table> {
        let mut inner = self.inner.lock();
        inner.reclaim(self.moments.oldest());
        inner.table(space, ctx)
    }

    /// Writes `to` into a lookup table. False, and nothing changes, if the unit or the table is gone
    /// or the unit is of another space or context.
    pub fn enter(&self, table: Table, to: Found) -> bool {
        self.inner.lock().enter(table, to)
    }

    /// The bytes of a frame changed (`ic ivau`): drops what was made from it.
    pub fn drop_frame(&self, frame: u64) -> Moment {
        let first = Key {
            frame,
            va_page: 0,
            ctx: Ctx(0),
            space: SpaceId(0),
        };
        let last = Key {
            frame,
            va_page: u64::MAX,
            ctx: Ctx(u32::MAX),
            space: SpaceId(u32::MAX),
        };
        let mut inner = self.inner.lock();
        let slots = inner
            .by_key
            .range(first..=last)
            .flat_map(|(_, slots)| slots)
            .copied()
            .collect();
        self.drop_units(&mut inner, slots, Dropped::Frame(frame))
    }

    /// Bytes changed, nobody says where (`ic iallu`): drops each unit for which `same` says that the
    /// words from the given one on no longer are the ones it was made from. Every page copied before
    /// this has to be copied again.
    pub fn drop_changed(&self, mut same: impl FnMut(&Key, u32, &[u32]) -> bool) -> Moment {
        // First, so that a unit placed from here on is made of a copy taken from here on.
        self.drop_units(&mut self.inner.lock(), Vec::new(), Dropped::Everything);
        let mut from = 0;
        loop {
            let mut inner = self.inner.lock();
            let to = inner.slots.len().min(from + COMPARED_AT_ONCE);
            let changed: Vec<u32> = (from..to)
                .filter(|&slot| {
                    let unit = inner.slots[slot].unit.as_ref();
                    unit.is_some_and(|unit| unit.live && !unit.is_same(&mut same))
                })
                .map(|slot| slot as u32)
                .collect();
            if !changed.is_empty() {
                self.drop_units(&mut inner, changed, Dropped::Nothing);
            }
            if to == inner.slots.len() {
                // Which of the units that others dropped meanwhile had changed, nobody knows.
                return inner.last_retired(&Dropped::Everything);
            }
            from = to;
        }
    }

    /// Addresses mean something else now (`tlbi`): drops what was reached by them, in `space` and
    /// the global one, or in every space if `None`.
    pub fn drop_mapping(&self, space: Option<SpaceId>, va: RangeInclusive<u64>) -> Moment {
        let mut inner = self.inner.lock();
        let first = va.start() & !(PAGE - 1);
        let dropped = Dropped::Mapping(space, va.clone());
        let slots = if first > *va.end() {
            Vec::new()
        } else {
            inner
                .by_va
                .range((first, SpaceId(0), 0)..=(*va.end(), SpaceId::GLOBAL, u32::MAX))
                .filter(|(_, its_space, _)| {
                    space.is_none_or(|space| *its_space == space || *its_space == SpaceId::GLOBAL)
                })
                .map(|&(_, _, slot)| slot)
                .collect()
        };
        self.drop_units(&mut inner, slots, dropped)
    }

    /// The end of a space: drops its own units and its lookup tables.
    pub fn drop_space(&self, space: SpaceId) -> Moment {
        let mut inner = self.inner.lock();
        let slots = inner
            .by_space
            .range((space, 0)..=(space, u32::MAX))
            .map(|&(_, s)| s)
            .collect();
        let tables: Vec<(Ctx, u32)> = inner
            .lookup
            .range((space, Ctx(0))..=(space, Ctx(u32::MAX)))
            .map(|(&(_, ctx), &at)| (ctx, at))
            .collect();
        for &(ctx, _) in &tables {
            inner.lookup.remove(&(space, ctx));
        }
        let mut moment = self.drop_units(&mut inner, slots, Dropped::Space(space));
        if !tables.is_empty() {
            moment = self.moments.now();
        }
        for (ctx, at) in tables {
            inner.retired.push_back((
                moment,
                Retired::Table {
                    level: level(ctx),
                    at,
                },
            ));
        }
        moment
    }

    /// Cuts the units off, and returns the moment every vCPU must be quiet after: this one, or, if
    /// there is no unit to cut, that of the last one cut earlier that `dropped` is for as well. It may
    /// have been cut to make room, with a vCPU still in it.
    fn drop_units(&self, inner: &mut Inner, slots: Vec<u32>, dropped: Dropped) -> Moment {
        for &slot in &slots {
            inner.cut(slot);
        }
        let moment = self.moments.next();
        if slots.is_empty() {
            inner.reclaim(self.moments.oldest());
            let earlier = inner.last_retired(&dropped);
            inner.recent.note(moment, dropped);
            return earlier;
        }
        inner.recent.note(moment, dropped);
        inner
            .retired
            .extend(slots.into_iter().map(|slot| (moment, Retired::Unit(slot))));
        moment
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

    /// Whether every vCPU has been quiet since `moment`: what a `dsb` waits for.
    #[must_use]
    pub fn passed(&self, moment: Moment) -> bool {
        self.moments.passed(moment)
    }

    /// The unit and the row that the host address `host` is in, if a unit's code is there. A dropped
    /// unit answers too, until its memory is used again.
    #[must_use]
    pub fn find_host(&self, host: u64) -> Option<(UnitId, Row)> {
        self.inner.lock().find_host(host)
    }

    /// [`Cache::find_host`], with all it takes to tell the ARM CPU's state there.
    #[must_use]
    pub fn origin(&self, host: u64) -> Option<Origin> {
        let inner = self.inner.lock();
        let (id, row) = inner.find_host(host)?;
        let unit = inner.placed(id)?;
        let mut words = &*unit.words;
        let mut instruction = None;
        for range in &unit.used {
            let (these, rest) = words.split_at(range.len());
            if range.contains(&row.word) {
                instruction = these.get((row.word - range.start) as usize).copied();
            }
            words = rest;
        }
        Some(Origin {
            unit: id,
            key: unit.key,
            row,
            start: inner.code[level(unit.key.ctx)].area.run(unit.at + row.host),
            map: row
                .map
                .index()
                .and_then(|index| unit.maps.get(index))
                .cloned(),
            pc: unit.key.va_page.wrapping_add(u64::from(row.word) * 4),
            instruction: instruction?,
        })
    }

    /// What a unit was made from.
    #[must_use]
    pub fn key(&self, id: UnitId) -> Option<Key> {
        self.inner.lock().placed(id).map(|unit| unit.key)
    }
}

impl Inner {
    fn placed(&self, id: UnitId) -> Option<&Placed> {
        let slot = self.slots.get(id.slot as usize)?;
        slot.unit
            .as_ref()
            .filter(|_| slot.generation == id.generation)
    }

    fn live(&self, id: UnitId) -> Option<&Placed> {
        self.placed(id).filter(|unit| unit.live)
    }

    /// The unit in a slot known to be taken.
    fn unit(&mut self, slot: u32) -> &mut Placed {
        match &mut self.slots[slot as usize].unit {
            Some(unit) => unit,
            None => unreachable!("a slot in use has no unit"),
        }
    }

    fn find(&self, key: &Key, word: u32) -> Option<Found> {
        self.by_key.get(key)?.iter().find_map(|&slot| {
            let generation = self.slots[slot as usize].generation;
            let unit = self.slots[slot as usize].unit.as_ref()?;
            let entry = unit
                .entries
                .binary_search_by_key(&word, |entry| entry.word)
                .ok()?;
            Some(Found {
                unit: UnitId { slot, generation },
                pc: key.va_page.wrapping_add(u64::from(word) * 4),
                host: self.code[level(key.ctx)]
                    .area
                    .run(unit.at + unit.entries[entry].host),
            })
        })
    }

    fn place(
        &mut self,
        key: Key,
        words: &[u32],
        unit: &Unit,
        addresses: &dyn Addresses,
    ) -> Result<UnitId, PlaceError> {
        let code_len = unit.code.len() as u32;
        let stubs = u32::try_from(unit.exits.len())
            .ok()
            .and_then(|n| n.checked_mul(EXIT_STUB_LEN));
        let len = stubs
            .and_then(|stubs| code_len.checked_add(stubs))
            .ok_or(PlaceError::Full)?;

        let pool = &mut self.code[level(key.ctx)];
        let at = pool.extents.take(len).ok_or(PlaceError::Full)?;
        let base = pool.area.run(at);
        let Some(mut code) = relocate(unit, &key, base, addresses) else {
            pool.extents.give(at, len);
            return Err(PlaceError::OutOfReach);
        };
        let Some(link) = addresses.stub(Stub::Link, key.ctx).filter(|&link| {
            // Every displacement in the unit lies between these two.
            displacement(base, link).is_some()
                && displacement(base + u64::from(len) - 4, link).is_some()
        }) else {
            pool.extents.give(at, len);
            return Err(PlaceError::OutOfReach);
        };

        let slot = self.free_slots.pop().unwrap_or_else(|| {
            self.slots.push(Slot {
                generation: 0,
                unit: None,
            });
            self.slots.len() as u32 - 1
        });
        let exits: Box<[ExitId]> = (0..)
            .zip(&unit.exits)
            .map(|(index, exit)| {
                let stub = code_len + index * EXIT_STUB_LEN;
                self.add_exit(ExitRecord {
                    slot,
                    displacement: at + exit.host + 1,
                    stub: at + stub,
                    pc: key.va_page.wrapping_add_signed(exit.target),
                    to: None,
                })
            })
            .collect();
        write_exits(&mut code, unit, &exits, base, link);

        let pool = &mut self.code[level(key.ctx)];
        pool.area.copy(at, &code);
        let used_words = unit
            .used
            .iter()
            .flat_map(|r| &words[r.start as usize..r.end as usize]);
        self.slots[slot as usize].unit = Some(Placed {
            key,
            live: true,
            at,
            len,
            code_len,
            entries: unit.entries.as_slice().into(),
            side: Side::new(&unit.side),
            maps: unit.maps.as_slice().into(),
            words: used_words.copied().collect(),
            used: unit.used.as_slice().into(),
            exits,
            linked_here: Vec::new(),
        });
        self.by_key.entry(key).or_default().push(slot);
        self.by_va.insert((key.va_page, key.space, slot));
        self.by_space.insert((key.space, slot));
        self.by_host[level(key.ctx)].insert(at, slot);
        Ok(UnitId {
            slot,
            generation: self.slots[slot as usize].generation,
        })
    }

    fn add_exit(&mut self, exit: ExitRecord) -> ExitId {
        if let Some(id) = self.free_exits.pop() {
            self.exits[id as usize] = exit;
            return ExitId(id);
        }
        self.exits.push(exit);
        ExitId(self.exits.len() as u32 - 1)
    }

    fn link(&mut self, exit: ExitId, to: Found) -> bool {
        let Some(record) = self.exits.get(exit.0 as usize) else {
            return false;
        };
        let Some(from) = self.slots[record.slot as usize].unit.as_ref() else {
            return false;
        };
        let Some(target) = self.live(to.unit) else {
            return false;
        };
        let reachable = target.key.space == from.key.space || target.key.space == SpaceId::GLOBAL;
        // One context is one level, so both are in one area.
        if !from.live || record.pc != to.pc || from.key.ctx != target.key.ctx || !reachable {
            return false;
        }
        let area = &self.code[level(from.key.ctx)].area;
        let Some(distance) = displacement(area.run(record.displacement), to.host) else {
            return false;
        };
        let (level, at) = (level(from.key.ctx), record.displacement);
        self.unlink(exit);
        self.exits[exit.0 as usize].to = Some(to.unit.slot);
        self.unit(to.unit.slot).linked_here.push(exit);
        self.code[level].area.store(at, distance);
        true
    }

    /// Forgets where an exit is linked to. The jump itself stays.
    fn unlink(&mut self, exit: ExitId) {
        if let Some(to) = self.exits[exit.0 as usize].to.take() {
            self.unit(to).linked_here.retain(|&other| other != exit);
        }
    }

    fn table(&mut self, space: SpaceId, ctx: Ctx) -> Option<Table> {
        let len = self.table_len;
        let pool = &mut self.tables[level(ctx)];
        let at = match self.lookup.get(&(space, ctx)) {
            Some(&at) => at,
            None => {
                let at = pool.extents.take(len)?;
                for entry in (at..at + len).step_by(size_of::<Entry>()) {
                    pool.area.store_entry(entry, Entry::EMPTY);
                }
                self.lookup.insert((space, ctx), at);
                at
            }
        };
        let mask = u64::from(len - size_of::<Entry>() as u32);
        Some(Table {
            at: pool.area.run(at),
            mask,
            space,
            ctx,
        })
    }

    fn enter(&mut self, table: Table, to: Found) -> bool {
        let Some(key) = self.live(to.unit).map(|unit| unit.key) else {
            return false;
        };
        let reachable = key.space == table.space || key.space == SpaceId::GLOBAL;
        let Some(&at) = self.lookup.get(&(table.space, table.ctx)) else {
            return false;
        };
        let area = &mut self.tables[level(table.ctx)].area;
        if key.ctx != table.ctx || !reachable || area.run(at) != table.at {
            return false;
        }
        area.store_entry(
            at + entry_offset(to.pc, table.mask),
            Entry {
                pc: to.pc,
                host: to.host,
            },
        );
        true
    }

    /// Makes a unit impossible to reach: the links to it, then its table entries, then itself. Its
    /// memory stays as it is.
    fn cut(&mut self, slot: u32) {
        let unit = self.unit(slot);
        assert!(unit.live, "a unit was dropped twice");
        unit.live = false;
        let (key, at) = (unit.key, unit.at);
        let entries = core::mem::take(&mut unit.entries);
        let linked = core::mem::take(&mut unit.linked_here);
        let exits = unit.exits.clone();

        let level = level(key.ctx);
        let area = &mut self.code[level].area;
        for exit in linked {
            let record = &mut self.exits[exit.0 as usize];
            record.to = None;
            // Both are in one area, less than 2 GiB long.
            let distance = record.stub.wrapping_sub(record.displacement + 4);
            area.store(record.displacement, distance);
        }
        for &exit in &exits {
            self.unlink(exit);
        }

        let mask = u64::from(self.table_len - size_of::<Entry>() as u32);
        for (&(space, ctx), &table) in &self.lookup {
            if ctx != key.ctx || (space != key.space && key.space != SpaceId::GLOBAL) {
                continue;
            }
            let area = &mut self.tables[level].area;
            for entry in &entries {
                let pc = key.va_page.wrapping_add(u64::from(entry.word) * 4);
                let host = self.code[level].area.run(at + entry.host);
                area.clear_entry(table + entry_offset(pc, mask), Entry { pc, host });
            }
        }

        if let Some(slots) = self.by_key.get_mut(&key) {
            slots.retain(|&other| other != slot);
            if slots.is_empty() {
                self.by_key.remove(&key);
            }
        }
        self.by_va.remove(&(key.va_page, key.space, slot));
        self.by_space.remove(&(key.space, slot));
    }

    /// When the last unit that `dropped` is for was cut, of those that still have their memory.
    fn last_retired(&self, dropped: &Dropped) -> Moment {
        let hit = |retired: &Retired| match *retired {
            Retired::Table { .. } => false,
            Retired::Unit(slot) => {
                let unit = self.slots[slot as usize].unit.as_ref();
                unit.is_some_and(|unit| dropped.hits(&unit.key))
            }
        };
        let last = self.retired.iter().rfind(|(_, retired)| hit(retired));
        last.map_or(Moment::PAST, |&(moment, _)| moment)
    }

    /// Frees what was dropped at `seen` or before.
    fn reclaim(&mut self, seen: Moment) {
        while let Some((_, retired)) = self.retired.pop_front_if(|(moment, _)| *moment <= seen) {
            match retired {
                Retired::Table { level, at } => self.tables[level].extents.give(at, self.table_len),
                Retired::Unit(slot) => {
                    let Some(unit) = self.slots[slot as usize].unit.take() else {
                        continue;
                    };
                    let level = level(unit.key.ctx);
                    self.code[level].extents.give(unit.at, unit.len);
                    self.by_host[level].remove(&unit.at);
                    self.free_exits.extend(unit.exits.iter().map(|exit| exit.0));
                    // A generation that has gone round could name an old unit: leave the slot out.
                    if let Some(next) = self.slots[slot as usize].generation.checked_add(1) {
                        self.slots[slot as usize].generation = next;
                        self.free_slots.push(slot);
                    }
                }
            }
        }
    }

    fn find_host(&self, host: u64) -> Option<(UnitId, Row)> {
        self.code
            .iter()
            .zip(&self.by_host)
            .find_map(|(pool, by_host)| {
                let offset = pool.area.offset(host)?;
                let (&at, &slot) = by_host.range(..=offset).next_back()?;
                let unit = self.slots[slot as usize].unit.as_ref()?;
                let inside = offset - at;
                let row = unit
                    .side
                    .locate(inside)
                    .filter(|_| inside < unit.code_len)?;
                Some((
                    UnitId {
                        slot,
                        generation: self.slots[slot as usize].generation,
                    },
                    row,
                ))
            })
    }
}

/// Where the entry of `pc` is in a table with `mask`, in bytes.
fn entry_offset(pc: u64, mask: u64) -> u32 {
    (pc << 2 & mask) as u32
}
