//! The code that programs share through tables of the low half.
//!
//! An ARM system can map pages of the low half for every ASID at once, and macOS does so with the libraries
//! of all its programs. But not every program has them, and some have others. So at a switch between two
//! that differ, macOS drops these mappings on the vCPU that switches, with a `TLBI` for all ASIDs, over a
//! hundred times a second, while other vCPUs go on with programs of either kind. If the code went with them,
//! each switch would have it all linked again.
//!
//! So such pages belong to a region (`unit::SpaceId::region`), and each vCPU is in one or in none. A region
//! is a set of tables of the last level: those its code was found through. Programs with the same libraries
//! have these tables in common, while those above are each program's own.
//!
//! What it is right by:
//! - A vCPU that runs programs' code in a region is a member of it, and then its own tables lead to each of
//!   the region's. It becomes one by looking at all of them. Whoever adds one, or a page of one, looks whether
//!   the tables of all other members lead there too. If not, the page is the program's alone. Both happen under
//!   the region's lock.
//! - So each member would find the same page as the one that has added it. If its entry becomes another, that
//!   is so for all members. Each may go on with the old one until it does a `TLBI`. Then, before it next runs a
//!   program, it looks at the tables, and at all entries that this was for, and the code of those that are others
//!   is dropped. A vCPU that is there with a program for the first time looks at all entries.
//! - Whoever does a `TLBI` for all vCPUs looks at once, for each member. If its own tables no longer lead to one
//!   of the region's, it is no member from then on, and nothing is dropped for that: macOS takes a program's
//!   tables apart when it ends, those of the libraries too, though no page of theirs has changed.
//!   If there is no member, nobody says that the tables are still in use, and another entry may be there any
//!   time from then on. So whoever comes first looks at all entries that the `TLBI` was for.
//! - The `TLBI` is done when no vCPU runs code any more that the region has dropped, by then or before.
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use core::ops::{Range, RangeInclusive};
use core::sync::atomic::{AtomicU64, Ordering::*};

use cache::Moment;
use mmu::{LastTable, Leaf, Regime, Tables, Walker};
use unit::SpaceId;

use crate::lock::{Held, Lock, step};

/// macOS 26 has the libraries' region and that of its drivers' programs. The others are for programs that
/// have no region yet, or have replaced a part.
const REGIONS: usize = 8;
/// Of so many programs a vCPU remembers which region has all they have.
const KNOWN: usize = 1024;
/// So many counts tell ASIDs apart. macOS has 256.
const ASIDS: usize = 256;

pub(crate) struct Regions {
    regions: [Region; REGIONS],
    /// Counts how often vCPUs have come to a region.
    time: AtomicU64,
    /// For ASIDs with these last bits, goes up when their tables may have become others.
    renewed: [AtomicU64; ASIDS],
}

struct Region {
    /// The time when a vCPU last came.
    used: AtomicU64,
    inner: Lock<Inner>,
}

struct Inner {
    /// Sorted by their addresses.
    parts: Vec<Part>,
    members: Vec<Inside>,
    /// The addresses that a `TLBI` for all vCPUs was for while there was no member.
    unchecked: Option<RangeInclusive<u64>>,
    /// When code of the region was last dropped. Who drops it at a look for itself does not wait for the others,
    /// and the next look finds nothing of it any more. But a `TLBI` for all is done when nobody runs it.
    last: Cell<Option<Moment>>,
}

struct Part {
    table: LastTable,
    /// The entries for pages with code, by their numbers, and what they say.
    pages: Vec<(u16, u64)>,
}

/// A member as others see it.
struct Inside {
    cpu: usize,
    regime: Regime,
}

/// A vCPU, as it sees itself.
pub(crate) struct Member {
    cpu: usize,
    /// The number of the region it is in or was in last, or 0 for none.
    region: u8,
    /// The space it has a region for. `None`: it is in no region now.
    here: Option<SpaceId>,
    /// For each region, the addresses it has done a `TLBI` for since it looked at the entries.
    unchecked: [Option<RangeInclusive<u64>>; REGIONS],
    known: Vec<Option<Known>>,
}

/// The vCPU was in a region with this program.
#[derive(Clone, Copy)]
struct Known {
    space: SpaceId,
    region: usize,
    renewed: u64,
}

impl Member {
    pub(crate) fn new(cpu: usize) -> Member {
        Member {
            cpu,
            region: 0,
            here: None,
            unchecked: [const { None }; REGIONS],
            known: vec![None; KNOWN],
        }
    }

    pub(crate) const fn region(&self) -> u8 {
        self.region
    }

    /// Whether it may run code of the region without a look at the tables first.
    pub(crate) const fn is_in(&self) -> bool {
        self.here.is_some()
    }

    /// This vCPU, and maybe no other, has dropped its mappings of these addresses, for all ASIDs.
    pub(crate) fn dropped(&mut self, va: &RangeInclusive<u64>) {
        for range in &mut self.unchecked {
            widen(range, va);
        }
    }
}

/// Has the range take in these addresses, too.
fn widen(range: &mut Option<RangeInclusive<u64>>, va: &RangeInclusive<u64>) {
    *range = Some(range.take().map_or_else(
        || va.clone(),
        |old| *old.start().min(va.start())..=*old.end().max(va.end()),
    ));
}

/// Drops a region's code at some addresses, and says when. The region has its [`SpaceId`]'s number.
pub(crate) trait Drops: Fn(u8, RangeInclusive<u64>) -> Moment {}
impl<F: Fn(u8, RangeInclusive<u64>) -> Moment> Drops for F {}

/// The same for one region, which notes the time.
fn noting(
    last: &Cell<Option<Moment>>,
    region: u8,
    drop: &impl Drops,
) -> impl Fn(RangeInclusive<u64>) {
    move |va| last.set(last.get().max(Some(drop(region, va))))
}

const ALL: RangeInclusive<u64> = 0..=u64::MAX;

/// The number of a region in a [`SpaceId`], where 0 is none.
const fn number(region: usize) -> u8 {
    region as u8 + 1
}

impl Regions {
    pub(crate) fn new() -> Regions {
        Regions {
            regions: [const {
                Region {
                    used: AtomicU64::new(0),
                    inner: Lock::new(Inner {
                        parts: Vec::new(),
                        members: Vec::new(),
                        unchecked: None,
                        last: Cell::new(None),
                    }),
                }
            }; REGIONS],
            time: AtomicU64::new(1),
            renewed: [const { AtomicU64::new(0) }; ASIDS],
        }
    }

    /// The region that the member's vCPU is in.
    fn of(&self, member: &Member) -> Option<&Region> {
        member.here?;
        let region = usize::from(member.region).checked_sub(1)?;
        self.regions.get(region)
    }

    /// The vCPU is about to use other tables.
    pub(crate) fn leave(&self, member: &mut Member) {
        if let Some(region) = self.of(member) {
            let mut inner = region.inner.lock();
            inner.members.retain(|inside| inside.cpu != member.cpu);
        }
        member.here = None;
    }

    /// Before the vCPU runs code of a program: has it be in the region with the tables that this one has.
    pub(crate) fn enter(
        &self,
        member: &mut Member,
        space: SpaceId,
        regime: &Regime,
        tables: &impl Tables,
        drop: &impl Drops,
    ) {
        let last = usize::from(member.region).saturating_sub(1);
        if member.here == Some(space) && member.unchecked[last].is_none() {
            return;
        }
        self.leave(member);
        let mut walker = Walker::new(tables, regime);
        let known = member.known[slot(space)].filter(|known| known.space == space);
        // The one that has the most tables, and none that the program has not. A program starts with a few, and
        // while it is in a region that has only those, or in an empty one, it may get the rest. Two locks at once
        // are taken in the order of the numbers.
        let mut found: Option<(usize, Held<'_, Inner>)> = None;
        for (n, region) in self.regions.iter().enumerate() {
            let inner = region.inner.lock();
            let worth = |n, inner: &Inner| {
                let is_known = known.is_some_and(|known| known.region == n);
                (inner.parts.len(), is_known)
            };
            let mut parts = inner.parts.iter();
            if found
                .as_ref()
                .is_none_or(|(best, its)| worth(n, &inner) > worth(*best, its))
                && parts.all(|part| walker.last_table(part.table.va, true) == Some(part.table))
            {
                found = Some((n, inner));
            }
        }
        let Some((region, mut inner)) = found.or_else(|| self.renew(drop)) else {
            member.region = 0;
            member.here = Some(space);
            // Without a region there is nothing to look at, but in the next one there is.
            member.unchecked = [const { Some(ALL) }; REGIONS];
            member.unchecked[0] = None;
            return;
        };
        step();
        let renewed = self.renewed[usize::from(space.asid()) % ASIDS].load(Acquire);
        let is_known =
            known.is_some_and(|known| (known.region, known.renewed) == (region, renewed));
        let mut unchecked = member.unchecked[region].take();
        if let Some(va) = inner.unchecked.take() {
            widen(&mut unchecked, &va);
        }
        if let Some(va) = if is_known { unchecked } else { Some(ALL) } {
            let within = within(&inner.parts, &va);
            let Inner { parts, last, .. } = &mut *inner;
            let drop = noting(last, number(region), drop);
            for part in &mut parts[within] {
                part.compare(&va, tables, &drop);
            }
        }
        let now = &self.regions[region];
        now.used.store(self.time.fetch_add(1, Relaxed), Relaxed);
        inner.members.push(Inside {
            cpu: member.cpu,
            regime: *regime,
        });
        member.region = number(region);
        member.here = Some(space);
        member.known[slot(space)] = Some(Known {
            space,
            region,
            renewed,
        });
    }

    /// Empties the region without members that was not used for longest.
    fn renew(&self, drop: &impl Drops) -> Option<(usize, Held<'_, Inner>)> {
        let mut free: Option<(u64, usize, Held<'_, Inner>)> = None;
        for (n, region) in self.regions.iter().enumerate() {
            let used = region.used.load(Relaxed);
            if free.as_ref().is_none_or(|free| used < free.0) {
                let inner = region.inner.lock();
                if inner.members.is_empty() {
                    free = Some((used, n, inner));
                }
            }
        }
        let (_, region, mut inner) = free?;
        noting(&inner.last, number(region), drop)(ALL);
        // The programs that vCPUs remember to be of it are to look at all entries there again.
        self.renewed(None);
        inner.parts.clear();
        inner.unchecked = None;
        Some((region, inner))
    }

    /// What `walk` finds at `va`, and whether that page is the region's. If not, it is the program's alone.
    pub(crate) fn find<E>(
        &self,
        member: &Member,
        va: u64,
        tables: &impl Tables,
        walk: impl FnOnce() -> Result<(Leaf, Option<(LastTable, u64)>), E>,
        drop: &impl Drops,
    ) -> Result<(Leaf, bool), E> {
        let Some(region) = self.of(member) else {
            return walk().map(|(leaf, _)| (leaf, false));
        };
        let mut inner = region.inner.lock();
        // Under the lock, so that a member that looks at the entries after its `TLBI` either finds this one, or
        // this walk is later than the `TLBI`.
        let (leaf, place) = walk()?;
        let shared = leaf.allows.global
            && place.is_some_and(|place| inner.add(member, tables, va, place, drop));
        Ok((leaf, shared))
    }

    /// At a `TLBI` for all vCPUs, whatever the ASIDs, that `member` does: drops the code at these addresses that
    /// some other member would not find any more. If it is this one alone, it is in no region from here on, as
    /// when a kernel takes the tables of a program apart that ends: then the others keep the code.
    /// Returns when the last code of a region was dropped, by whomever. The `TLBI` is to wait until nobody runs that.
    pub(crate) fn look(
        &self,
        member: &mut Member,
        va: &RangeInclusive<u64>,
        tables: &impl Tables,
        drop: &impl Drops,
    ) -> Option<Moment> {
        let mut latest = None;
        let own = member.here.map(|_| member.region);
        for (n, region) in self.regions.iter().enumerate() {
            let mut inner = region.inner.lock();
            let Inner {
                parts,
                members,
                unchecked,
                last,
            } = &mut *inner;
            let drop = noting(last, number(n), drop);
            let within = within(parts, va);
            let leads = |inside: &Inside, part: &Part| {
                let mut walker = Walker::new(tables, &inside.regime);
                walker.last_table(part.table.va, true) == Some(part.table)
            };
            if own == Some(number(n))
                && let Some(at) = members.iter().position(|inside| inside.cpu == member.cpu)
                && !parts[within.clone()]
                    .iter()
                    .all(|part| leads(&members[at], part))
            {
                members.swap_remove(at);
                member.here = None;
            }
            if members.is_empty() {
                // Only where it has any: most are for addresses that are a program's own.
                if let ([first, ..], [.., end]) = (&parts[within.clone()], &parts[within]) {
                    let start = first.table.va.max(*va.start());
                    widen(unchecked, &(start..=end.table.end().min(*va.end())));
                }
                latest = latest.max(last.get());
                continue;
            }
            for part in &mut parts[within.clone()] {
                if members.iter().all(|inside| leads(inside, part)) {
                    part.compare(va, tables, &drop);
                    continue;
                }
                let these = part.within(va);
                for (index, _) in part.pages.drain(these) {
                    drop(part.table.page(index));
                }
            }
            for _ in parts.extract_if(within, |part| part.pages.is_empty()) {}
            latest = latest.max(last.get());
        }
        latest
    }

    /// At a `TLBI` for an ASID, or for all: their tables may be other programs' from here on.
    pub(crate) fn renewed(&self, asid: Option<u16>) {
        let these = match asid {
            Some(asid) => {
                let n = usize::from(asid) % ASIDS;
                &self.renewed[n..=n]
            }
            None => &self.renewed,
        };
        for renewed in these {
            step();
            renewed.fetch_add(1, Release);
        }
    }
}

fn slot(space: SpaceId) -> usize {
    // The numbers of an ASID's spaces are above the bits for a region, and mostly 0.
    (usize::from(space.asid()) ^ ((space.0 >> 6) as usize * 41)) % KNOWN
}

impl Part {
    /// Drops the pages at these addresses whose entries are others now.
    fn compare(
        &mut self,
        va: &RangeInclusive<u64>,
        tables: &impl Tables,
        drop: impl Fn(RangeInclusive<u64>),
    ) {
        let (within, table) = (self.within(va), self.table);
        for _ in self.pages.extract_if(within, |&mut (index, entry)| {
            let other = table.entry(tables, index) != Some(entry);
            if other {
                drop(table.page(index));
            }
            other
        }) {}
    }

    /// Which of the pages are at these addresses.
    fn within(&self, va: &RangeInclusive<u64>) -> Range<usize> {
        let table = &self.table;
        if *va.start() <= table.va && table.end() <= *va.end() {
            return 0..self.pages.len();
        }
        let first = table.index(table.va.max(*va.start()).min(table.end()));
        let last = table.index(table.end().min(*va.end()).max(table.va));
        let from = self.pages.partition_point(|page| page.0 < first);
        let to = self.pages.partition_point(|page| page.0 <= last);
        from..to.max(from)
    }
}

/// Which of the parts have some of these addresses.
fn within(parts: &[Part], va: &RangeInclusive<u64>) -> Range<usize> {
    let from = parts.partition_point(|part| part.table.end() < *va.start());
    let to = parts.partition_point(|part| part.table.va <= *va.end());
    from..to.max(from)
}

impl Inner {
    /// Whether the page can be the region's, which it is from here on.
    fn add(
        &mut self,
        member: &Member,
        tables: &impl Tables,
        va: u64,
        (table, entry): (LastTable, u64),
        drop: &impl Drops,
    ) -> bool {
        let index = table.index(va);
        let at = self
            .parts
            .binary_search_by_key(&table.va, |part| part.table.va);
        if at.is_ok_and(|at| self.parts[at].table != table) {
            return false;
        }
        let noted = |at: usize| {
            let pages = &self.parts[at].pages;
            pages.binary_search_by_key(&index, |page| page.0).is_ok()
        };
        let mut others = self
            .members
            .iter()
            .filter(|inside| inside.cpu != member.cpu);
        if !at.is_ok_and(noted)
            && !others.all(|inside| {
                Walker::new(tables, &inside.regime).last_table(table.va, true) == Some(table)
            })
        {
            return false;
        }
        let at = match at {
            Ok(at) => at,
            Err(at) => {
                if self.parts.try_reserve(1).is_err() {
                    return false;
                }
                let pages = Vec::new();
                self.parts.insert(at, Part { table, pages });
                at
            }
        };
        let pages = &mut self.parts[at].pages;
        match pages.binary_search_by_key(&index, |page| page.0) {
            Ok(at) => {
                if pages[at].1 != entry {
                    noting(&self.last, member.region, drop)(table.page(index));
                    pages[at].1 = entry;
                }
            }
            Err(at) => {
                if pages.try_reserve(1).is_err() {
                    return false;
                }
                pages.insert(at, (index, entry));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use alloc::boxed::Box;
    use alloc::collections::BTreeMap;
    use core::cell::{Cell, RefCell};

    use mmu::Registers;

    use super::*;

    const PAGE: u64 = 1 << 14;
    /// What one table of the last level is for.
    const PART: u64 = 1 << 25;
    const GLOBAL: bool = true;

    /// Memory with page tables of 16 KiB in it.
    #[derive(Default)]
    struct Memory {
        words: RefCell<BTreeMap<u64, u64>>,
        used: Cell<u64>,
    }

    impl Tables for Memory {
        fn read(&self, at: u64) -> Option<u64> {
            Some(self.words.borrow().get(&at).copied().unwrap_or(0))
        }
    }

    impl Memory {
        fn table(&self) -> u64 {
            self.used.set(self.used.get() + PAGE);
            self.used.get()
        }

        /// A table of the last level with this many pages, from this frame on.
        fn part(&self, count: u64, frame: u64, global: bool) -> u64 {
            let table = self.table();
            for n in 0..count {
                self.map(table, n, frame + n * PAGE, global);
            }
            table
        }

        fn map(&self, table: u64, n: u64, frame: u64, global: bool) {
            // Valid, for EL0 to read and run, used.
            let entry = frame | 1 << 10 | u64::from(!global) << 11 | 3 << 6 | 3;
            self.words.borrow_mut().insert(table + n * 8, entry);
        }

        fn unmap(&self, table: u64, n: u64) {
            self.words.borrow_mut().remove(&(table + n * 8));
        }
    }

    struct Program {
        space: SpaceId,
        regime: Regime,
        /// The first table: with 36 bits of address, that of level 2.
        root: u64,
    }

    impl Program {
        fn new(memory: &Memory, asid: u16, parts: &[u64]) -> Program {
            let root = memory.table();
            let regime = Regime::new(&Registers {
                sctlr: 1,
                tcr: 28 | 2 << 14 | 28 << 16 | 1 << 30 | 1 << 23 | 5 << 32,
                ttbr0: root,
                ttbr1: 0,
                mair: 0xff,
                pa_bits: 48,
            });
            let program = Program {
                space: SpaceId::own(asid, 0),
                regime: regime.unwrap(),
                root,
            };
            for (n, &part) in (0..).zip(parts) {
                program.set(memory, n, part);
            }
            program
        }

        fn set(&self, memory: &Memory, n: u64, part: u64) {
            let mut words = memory.words.borrow_mut();
            words.insert(self.root + n * 8, part | if part == 0 { 0 } else { 3 });
        }
    }

    /// vCPUs, and the regions' code: where each piece is, and the frame it was made from.
    struct Machine {
        regions: Regions,
        members: Vec<Member>,
        code: RefCell<BTreeMap<(u8, u64), u64>>,
        dropped: Cell<usize>,
        made: Cell<usize>,
    }

    impl Machine {
        fn new(vcpus: usize) -> Machine {
            Machine {
                regions: Regions::new(),
                members: (0..vcpus).map(Member::new).collect(),
                code: RefCell::default(),
                dropped: Cell::new(0),
                made: Cell::new(0),
            }
        }

        fn drops(&self) -> Box<dyn Fn(u8, RangeInclusive<u64>) -> Moment + '_> {
            Box::new(|region, va| {
                let mut code = self.code.borrow_mut();
                let before = code.len();
                code.retain(|&(its, at), _| {
                    its != region || at + PAGE - 1 < *va.start() || at > *va.end()
                });
                let dropped = before - code.len();
                self.dropped.set(self.dropped.get() + dropped);
                // As the cache: the time of what it has dropped there now, or none.
                Moment(self.dropped.get() as u64 * u64::from(dropped != 0))
            })
        }

        fn enter(&mut self, vcpu: usize, memory: &Memory, program: &Program) {
            let mut member = core::mem::replace(&mut self.members[vcpu], Member::new(99));
            let regime = &program.regime;
            self.regions
                .enter(&mut member, program.space, regime, memory, &self.drops());
            self.members[vcpu] = member;
        }

        /// Runs code at `va`, as translated code does it: that of the region if there is any. Gives its frame, and
        /// whether it is the region's.
        fn run(
            &self,
            vcpu: usize,
            memory: &Memory,
            program: &Program,
            va: u64,
        ) -> Option<(u64, bool)> {
            let member = &self.members[vcpu];
            if let Some(&frame) = self.code.borrow().get(&(member.region(), va)) {
                return Some((frame, true));
            }
            let walk = || Walker::new(memory, &program.regime).walk_in_last(va, true);
            let found = self
                .regions
                .find(member, va, memory, walk, &self.drops())
                .ok();
            let (leaf, shared) = found?;
            if shared {
                self.made.set(self.made.get() + 1);
                self.code
                    .borrow_mut()
                    .insert((member.region(), va), leaf.pa);
            }
            Some((leaf.pa, shared))
        }

        /// A `TLBI` for all vCPUs, by this one.
        fn look(
            &mut self,
            vcpu: usize,
            va: &RangeInclusive<u64>,
            memory: &Memory,
        ) -> Option<Moment> {
            let mut member = core::mem::replace(&mut self.members[vcpu], Member::new(99));
            let last = self.regions.look(&mut member, va, memory, &self.drops());
            self.members[vcpu] = member;
            last
        }

        /// As at a switch between programs with other regions.
        fn switch(&mut self, vcpu: usize, memory: &Memory, program: &Program) {
            self.regions.leave(&mut self.members[vcpu]);
            self.members[vcpu].dropped(&ALL);
            self.enter(vcpu, memory, program);
        }
    }

    #[test]
    fn programs_of_two_regions_in_turn_leave_each_others_code_alone() {
        let memory = Memory::default();
        let [first, second, other] = [1, 2, 3].map(|n| memory.part(100, n << 30, GLOBAL));
        let programs = [
            Program::new(&memory, 1, &[first, second]),
            Program::new(&memory, 2, &[other]),
            Program::new(&memory, 3, &[first, second]),
            Program::new(&memory, 4, &[]),
        ];
        let mut machine = Machine::new(1);
        let mut region = Vec::new();
        for round in 0..1000 {
            for (n, program) in programs.iter().enumerate() {
                machine.switch(0, &memory, program);
                let at = |va: u64| machine.run(0, &memory, program, va);
                let shared = |frame: u64| Some((frame, true));
                match n {
                    0 | 2 => {
                        assert_eq!(at(3 * PAGE), shared((1 << 30) + 3 * PAGE));
                        assert_eq!(at(PART + 3 * PAGE), shared((2 << 30) + 3 * PAGE));
                    }
                    1 => {
                        assert_eq!(at(3 * PAGE), shared((3 << 30) + 3 * PAGE));
                        assert_eq!(at(PART + 3 * PAGE), None, "it has nothing there");
                    }
                    _ => assert_eq!(at(3 * PAGE), None),
                }
                let member = &machine.members[0];
                if round == 0 {
                    region.push(member.region());
                } else {
                    assert_eq!(member.region(), region[n]);
                }
            }
        }
        assert_eq!(region[0], region[2]);
        assert_eq!((machine.made.get(), machine.dropped.get()), (3, 0));
    }

    #[test]
    fn a_vcpu_finds_the_page_that_has_changed_after_its_tlbi() {
        let memory = Memory::default();
        let part = memory.part(100, 1 << 30, GLOBAL);
        let program = Program::new(&memory, 1, &[part]);
        let mut machine = Machine::new(2);
        for vcpu in [0, 1] {
            machine.enter(vcpu, &memory, &program);
            for n in 0..100 {
                machine.run(vcpu, &memory, &program, n * PAGE);
            }
        }
        assert_eq!(machine.made.get(), 100, "the second finds the first one's");
        memory.map(part, 3, 5 << 30, GLOBAL);
        memory.unmap(part, 5);
        memory.map(part, 9, 6 << 30, GLOBAL);
        machine.enter(0, &memory, &program);
        assert_eq!(machine.dropped.get(), 0, "no TLBI yet");
        machine.members[0].dropped(&(3 * PAGE + 4..=5 * PAGE));
        machine.enter(0, &memory, &program);
        assert_eq!(machine.dropped.get(), 2, "those that the TLBI was for");
        let at = |n: u64| machine.run(1, &memory, &program, n * PAGE);
        assert_eq!([at(3), at(5)], [Some((5 << 30, true)), None]);
        // This one is still allowed the old one, but not who comes with other tables.
        assert_eq!(at(9), Some(((1 << 30) + 9 * PAGE, true)));
        let new = Program::new(&memory, 2, &[part]);
        machine.regions.leave(&mut machine.members[1]);
        machine.enter(1, &memory, &new);
        assert_eq!(
            machine.run(1, &memory, &new, 9 * PAGE),
            Some((6 << 30, true))
        );
        // Nor is another program with the space of one that has gone.
        for (renewed, frame) in [(false, 6 << 30), (true, 7 << 30)] {
            memory.map(part, 9, 7 << 30, GLOBAL);
            if renewed {
                machine.regions.renewed(Some(2));
            }
            machine.regions.leave(&mut machine.members[1]);
            machine.enter(1, &memory, &new);
            let found = machine.run(1, &memory, &new, 9 * PAGE);
            assert_eq!(found, Some((frame, true)));
        }
    }

    #[test]
    fn a_table_is_a_regions_only_if_all_members_have_it() {
        let memory = Memory::default();
        let [both, one] = [1, 2].map(|n| memory.part(10, n << 30, GLOBAL));
        let programs = [
            Program::new(&memory, 1, &[both, one]),
            Program::new(&memory, 2, &[both]),
        ];
        let mut machine = Machine::new(2);
        for (vcpu, program) in programs.iter().enumerate() {
            machine.enter(vcpu, &memory, program);
            assert_eq!(
                machine.run(vcpu, &memory, program, 0),
                Some((1 << 30, true))
            );
        }
        assert_eq!(machine.members[0].region(), machine.members[1].region());
        let run = |machine: &Machine, vcpu| machine.run(vcpu, &memory, &programs[vcpu], PART);
        assert_eq!(run(&machine, 0), Some((2 << 30, false)));
        assert_eq!(run(&machine, 1), None);
        // It is while the other is elsewhere, which then does not come back.
        machine.regions.leave(&mut machine.members[1]);
        assert_eq!(run(&machine, 0), Some((2 << 30, true)));
        machine.enter(1, &memory, &programs[1]);
        assert_ne!(machine.members[0].region(), machine.members[1].region());
        assert_eq!(run(&machine, 1), None);
        // Now it has got the table.
        programs[1].set(&memory, 1, one);
        assert_eq!(run(&machine, 1), Some((2 << 30, true)));
    }

    #[test]
    fn a_tlbi_for_all_vcpus_drops_what_has_changed_alone() {
        let memory = Memory::default();
        let part = memory.part(100, 1 << 30, GLOBAL);
        let programs = [1, 2].map(|asid| Program::new(&memory, asid, &[part]));
        let mut machine = Machine::new(2);
        for vcpu in [0, 1] {
            machine.enter(vcpu, &memory, &programs[vcpu]);
            for n in 0..100 {
                machine.run(vcpu, &memory, &programs[vcpu], n * PAGE);
            }
        }
        machine.look(0, &ALL, &memory);
        assert_eq!(machine.dropped.get(), 0);
        for n in [3, 4, 5] {
            memory.map(part, n, 5 << 30, GLOBAL);
        }
        let va = 4 * PAGE..=5 * PAGE;
        machine.look(0, &va, &memory);
        assert_eq!(machine.dropped.get(), 2);
        let at = |n: u64| machine.run(1, &memory, &programs[1], n * PAGE);
        assert_eq!(at(5), Some((5 << 30, true)));
        assert_eq!(at(3), Some(((1 << 30) + 3 * PAGE, true)));
    }

    #[test]
    fn a_table_that_was_another_one_while_nobody_was_there_is_looked_at_again() {
        let memory = Memory::default();
        let table = memory.part(10, 1 << 30, GLOBAL);
        let programs = [1, 2].map(|asid| Program::new(&memory, asid, &[table]));
        let mut machine = Machine::new(2);
        for vcpu in [0, 1] {
            machine.enter(vcpu, &memory, &programs[vcpu]);
            machine.run(vcpu, &memory, &programs[vcpu], 0);
        }
        // Nobody uses the table any more, and all are told. Its entries are the old ones up to then, and only
        // now the memory is used for others.
        for vcpu in [0, 1] {
            machine.regions.leave(&mut machine.members[vcpu]);
            programs[vcpu].set(&memory, 0, 0);
        }
        machine.look(0, &(0..=PART - 1), &memory);
        memory.map(table, 0, 2 << 30, GLOBAL);
        for vcpu in [0, 1] {
            programs[vcpu].set(&memory, 0, table);
            machine.enter(vcpu, &memory, &programs[vcpu]);
            assert_eq!(
                machine.run(vcpu, &memory, &programs[vcpu], 0),
                Some((2 << 30, true))
            );
        }
        assert_eq!((machine.dropped.get(), machine.made.get()), (1, 2));
    }

    #[test]
    fn a_table_that_a_program_has_no_more_puts_it_out_of_the_region() {
        let memory = Memory::default();
        let [old, new] = [1, 2].map(|n| memory.part(10, n << 30, GLOBAL));
        let own = memory.part(10, 3 << 30, !GLOBAL);
        let programs = [1, 2].map(|asid| Program::new(&memory, asid, &[old]));
        let mut machine = Machine::new(2);
        for vcpu in [0, 1] {
            machine.enter(vcpu, &memory, &programs[vcpu]);
            machine.run(vcpu, &memory, &programs[vcpu], 0);
        }
        for (part, found) in [(own, (3 << 30, false)), (new, (2 << 30, true))] {
            programs[0].set(&memory, 0, part);
            machine.members[0].dropped(&(0..=PART - 1));
            machine.enter(0, &memory, &programs[0]);
            assert_eq!(machine.run(0, &memory, &programs[0], 0), Some(found));
            assert_eq!(
                machine.run(1, &memory, &programs[1], 0),
                Some((1 << 30, true))
            );
        }
        // A `TLBI` for all: then nobody has the old one.
        programs[1].set(&memory, 0, new);
        machine.look(0, &(0..=0), &memory);
        assert_eq!(
            machine.run(1, &memory, &programs[1], 0),
            Some((2 << 30, true))
        );
    }

    #[test]
    fn a_tlbi_for_all_waits_for_all_code_that_went_before_it() {
        let memory = Memory::default();
        let part = memory.part(10, 1 << 30, GLOBAL);
        let program = Program::new(&memory, 1, &[part]);
        let mut machine = Machine::new(2);
        for vcpu in [0, 1] {
            machine.enter(vcpu, &memory, &program);
        }
        for n in 0..10 {
            machine.run(0, &memory, &program, n * PAGE);
        }
        assert_eq!(machine.look(0, &ALL, &memory), None);
        for n in [3, 5] {
            memory.map(part, n, 5 << 30, GLOBAL);
        }
        // The other one may be at work in the old code of this page when the first has it dropped.
        machine.members[0].dropped(&(3 * PAGE..=3 * PAGE));
        machine.enter(0, &memory, &program);
        assert_eq!(machine.dropped.get(), 1);
        assert_eq!(
            machine.look(0, &(3 * PAGE..=3 * PAGE), &memory),
            Some(Moment(1))
        );
        // The last of several has none to drop: its units had to make room.
        machine
            .code
            .borrow_mut()
            .remove(&(machine.members[0].region(), 9 * PAGE));
        memory.unmap(part, 9);
        assert_eq!(machine.look(1, &ALL, &memory), Some(Moment(2)));
        assert_eq!(machine.dropped.get(), 2);
    }

    #[test]
    fn a_program_that_ends_leaves_the_code_to_the_others() {
        let memory = Memory::default();
        let [part, other] = [1, 2].map(|n| memory.part(10, n << 30, GLOBAL));
        let programs = [1, 2, 3].map(|asid| Program::new(&memory, asid, &[part, other]));
        let mut machine = Machine::new(2);
        let run = |machine: &Machine, vcpu, program: &Program| {
            [0, PART].map(|va| machine.run(vcpu, &memory, program, va))
        };
        let found = [1, 2].map(|n| Some((n << 30, true)));
        // Beside another vCPU in the region, and as the last one there.
        for others in [true, false] {
            if others {
                machine.enter(1, &memory, &programs[1]);
            } else {
                machine.regions.leave(&mut machine.members[1]);
            }
            machine.enter(0, &memory, &programs[0]);
            assert_eq!(run(&machine, 0, &programs[0]), found);
            programs[0].set(&memory, 0, 0);
            machine.look(0, &(0..=PART - 1), &memory);
            assert!(!machine.members[0].is_in());
            // It may come back all the same, and has nothing there.
            machine.enter(0, &memory, &programs[0]);
            assert_eq!(run(&machine, 0, &programs[0])[0], None);
            machine.switch(0, &memory, &programs[2]);
            assert_eq!(run(&machine, 0, &programs[2]), found);
            programs[0].set(&memory, 0, part);
        }
        // Twice in the region, and once where the first was without its other table.
        assert_eq!((machine.dropped.get(), machine.made.get()), (0, 3));
    }

    #[test]
    fn a_program_comes_to_the_region_that_has_most_of_its_tables() {
        let memory = Memory::default();
        let [part, other] = [1, 2].map(|n| memory.part(10, n << 30, GLOBAL));
        let early = Program::new(&memory, 1, &[0, other]);
        let whole = Program::new(&memory, 2, &[part, other]);
        let mut machine = Machine::new(1);
        let run = |machine: &Machine, program: &Program| {
            [0, PART].map(|va| machine.run(0, &memory, program, va))
        };
        let found = [1, 2].map(|n| Some((n << 30, true)));
        machine.switch(0, &memory, &whole);
        assert_eq!(run(&machine, &whole), found);
        let first = machine.members[0].region();
        machine.switch(0, &memory, &early);
        assert_eq!(run(&machine, &early), [None, found[1]]);
        assert_ne!(machine.members[0].region(), first);
        // It gets the rest of its tables, and is no longer to go back where it was.
        early.set(&memory, 0, part);
        for program in [&whole, &early, &whole] {
            machine.switch(0, &memory, program);
            assert_eq!(run(&machine, program), found);
            assert_eq!(machine.members[0].region(), first);
        }
        assert_eq!((machine.dropped.get(), machine.made.get()), (0, 3));
    }

    #[test]
    fn a_page_is_a_regions_only_if_all_members_have_its_table() {
        let memory = Memory::default();
        let [old, new] = [1, 2].map(|n| memory.part(10, n << 30, GLOBAL));
        let programs = [1, 2].map(|asid| Program::new(&memory, asid, &[old]));
        let mut machine = Machine::new(2);
        for vcpu in [0, 1] {
            machine.enter(vcpu, &memory, &programs[vcpu]);
            machine.run(vcpu, &memory, &programs[vcpu], 0);
            machine.run(vcpu, &memory, &programs[vcpu], PAGE);
        }
        // The second program's kernel tells everybody of one address only, and the page beside it stays noted.
        programs[1].set(&memory, 0, new);
        machine.look(0, &(0..=0), &memory);
        assert_eq!(machine.dropped.get(), 1);
        assert_eq!(
            machine.run(0, &memory, &programs[0], 0),
            Some((1 << 30, false))
        );
        assert_eq!(
            machine.run(1, &memory, &programs[1], 0),
            Some((2 << 30, false))
        );
        machine.switch(1, &memory, &programs[1]);
        assert_eq!(
            machine.run(1, &memory, &programs[1], 0),
            Some((2 << 30, true))
        );
        assert_eq!(
            machine.run(0, &memory, &programs[0], 0),
            Some((1 << 30, true))
        );
    }

    #[test]
    fn when_all_regions_are_taken_the_one_left_for_longest_is_emptied() {
        let memory = Memory::default();
        let programs: Vec<_> = (1..=REGIONS as u16 + 1)
            .map(|asid| {
                Program::new(
                    &memory,
                    asid,
                    &[memory.part(1, u64::from(asid) << 30, GLOBAL)],
                )
            })
            .collect();
        // One stays in the first, so that the second is the oldest.
        let mut machine = Machine::new(REGIONS + 1);
        let run = |machine: &mut Machine, vcpu, n: usize| {
            machine.switch(vcpu, &memory, &programs[n]);
            let found = machine.run(vcpu, &memory, &programs[n], 0);
            let (frame, shared) = found.unwrap();
            assert_eq!(frame, (n as u64 + 1) << 30);
            shared.then_some(machine.members[vcpu].region())
        };
        assert_eq!(run(&mut machine, 0, 0), Some(1));
        for n in 1..REGIONS {
            assert_eq!(run(&mut machine, 1, n), Some(number(n)));
        }
        assert_eq!(run(&mut machine, 1, REGIONS), Some(2));
        assert_eq!(machine.dropped.get(), 1);
        assert_eq!(run(&mut machine, 0, 0), Some(1), "still there");
        for (vcpu, n) in (1..).zip((0..=REGIONS).filter(|&n| n != 1)) {
            assert!(run(&mut machine, vcpu, n).is_some());
        }
        // There is a vCPU in each: the program is alone with its code.
        assert_eq!(run(&mut machine, 0, 1), None);
        assert_eq!(run(&mut machine, 0, 1), None);
        assert_eq!(run(&mut machine, 1, 0), Some(1));
    }
}
