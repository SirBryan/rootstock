//! The code that programs share through tables of the low half.
//!
//! An ARM system can map pages of the low half for every ASID at once, and macOS does so with the libraries
//! of all its programs. But not every program has them, and some have others. A new one has none: macOS gives it
//! one table after the other, as it comes to them. And at a switch between two that differ, macOS drops these mappings
//! on the vCPU that switches, with a `TLBI` for all ASIDs, over a hundred times a second, while other vCPUs go on
//! with programs of either kind. If the code went with them, each switch would have it all linked again.
//!
//! So such pages belong to a region (`unit::SpaceId::region`), and each vCPU is in one or in none. A region
//! has, for each part of the low half ([`SpaceId::part`]), one table of the last level or none. Programs with the
//! same libraries have these tables in common, while those above are each program's own.
//!
//! What it is right by:
//! - A vCPU enters a region's code only where the flag of its part is set ([`Parts`]). It sets one itself, under the
//!   region's lock, if its own tables lead to the region's table there. It does that for all parts when it
//!   comes to a program, and for one when it finds a page there by a walk. Where a program has another table, or none,
//!   what it runs is its own, or faults.
//! - So each of those with the flag would find the same page as the one that has added it. If its entry becomes
//!   another, that is so for all of them. Each may go on with the old one until a `TLBI` for it, as an ARM CPU's TLB may have the
//!   entry as well. So does who comes before there is any, though its TLB may never have had it (docs/plan.md, section 6).
//! - After a `TLBI` for one vCPU, that looks at its tables again before it runs a program. The addresses are noted
//!   with the part. Whoever sets a flag next, that vCPU at the latest, looks at the entries there, and drops the code of
//!   those that are others now.
//! - Whoever does a `TLBI` for all vCPUs looks at once at the tables of each that has the flag of a part. If those of
//!   one no longer lead there, its flag goes, and the code stays for the others: macOS takes a program's tables
//!   apart when it ends, though no page of the libraries has changed. If one keeps its flag, the entries are looked at
//!   as above.
//! - If nobody has the flag, nobody says that the table is still in use, and another entry may be there any time from
//!   then on. So the addresses are noted here too.
//! - The `TLBI` is done when no vCPU runs code any more that the region has dropped, by then or before, or for which
//!   its flag has gone: each lets go of all code, its return stacks included.
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use core::cmp::Reverse;
use core::iter::repeat_with;
use core::ops::{Range, RangeInclusive};
use core::sync::atomic::{AtomicU64, Ordering::*};

use cache::Moment;
use mmu::{LastTable, Leaf, Regime, Tables, Walker};
use state::Parts;
use unit::SpaceId;

use crate::lock::{Held, Lock, step};

/// macOS 26 has the libraries' region and that of its drivers' programs.
pub(crate) const REGIONS: usize = 8;
/// Of so many programs a vCPU remembers the region.
pub(crate) const KNOWN: usize = 1024;
/// A program that has other tables than a region in so many parts, and none in common, is none of its kind. macOS
/// replaces up to three for many of its programs.
const FOREIGN: usize = 4;

pub(crate) struct Regions {
    regions: Box<[Region]>,
    /// Goes up with each coming to a region.
    time: AtomicU64,
}

struct Region {
    /// The time when a vCPU last came.
    used: AtomicU64,
    inner: Lock<Inner>,
}

struct Inner {
    /// Sorted by their addresses. No two have the same number.
    parts: Vec<Part>,
    members: Vec<Inside>,
    /// When code of the region was last dropped, or a flag taken from another vCPU. Who drops code at a look for
    /// itself does not wait for the others, and the next look finds nothing of it any more. But a `TLBI` for all is
    /// done when nobody runs it.
    last: Cell<Option<Moment>>,
}

struct Part {
    table: LastTable,
    /// The entries for pages with code, by their numbers, and what they say.
    pages: Vec<(u16, u64)>,
    /// The addresses of a `TLBI` since which nobody has looked at the entries.
    unchecked: Option<RangeInclusive<u64>>,
}

/// A vCPU in a region, as others see it.
struct Inside {
    cpu: usize,
    regime: Regime,
    flags: &'static Parts,
}

/// A vCPU, as it sees itself.
pub(crate) struct Member {
    cpu: usize,
    flags: &'static Parts,
    /// The number of the region it is in or was in last, or 0 for none.
    region: u8,
    /// The space it has a region for. `None`: it is in no region now.
    here: Option<SpaceId>,
    /// It has dropped mappings since, and has to look again where its tables lead.
    again: bool,
    /// Programs, and the region that each was in last. Any other would do as well.
    known: Vec<Option<(SpaceId, usize)>>,
}

impl Member {
    /// `flags` is the vCPU's own.
    pub(crate) fn new(cpu: usize, flags: &'static Parts) -> Member {
        Member {
            cpu,
            flags,
            region: 0,
            here: None,
            again: false,
            known: vec![None; KNOWN],
        }
    }

    pub(crate) const fn region(&self) -> u8 {
        self.region
    }

    /// At a `TLBI` for this vCPU: the program's tables may be others now, as far as the vCPU goes.
    pub(crate) const fn look_again(&mut self) {
        self.again = true;
    }
}

/// The code of the regions, which the cache has.
pub(crate) trait Code {
    /// Drops a region's code at some addresses, and says when. The region has its [`SpaceId`]'s number.
    fn drop(&self, region: u8, va: RangeInclusive<u64>) -> Moment;
    /// A moment behind all that was written before: whoever has been quiet since then has seen it.
    fn moment(&self) -> Moment;
}

/// Drops code of one region, and notes the time.
fn dropping(
    last: &Cell<Option<Moment>>,
    region: u8,
    code: &impl Code,
) -> impl Fn(RangeInclusive<u64>) {
    move |va| last.set(last.get().max(Some(code.drop(region, va))))
}

const ALL: RangeInclusive<u64> = 0..=u64::MAX;

/// The number of a region in a [`SpaceId`], where 0 is none.
const fn number(region: usize) -> u8 {
    region as u8 + 1
}

impl Regions {
    /// So many of them, at most [`REGIONS`].
    pub(crate) fn new(count: usize) -> Regions {
        assert!((1..=REGIONS).contains(&count), "{count} regions");
        let region = || Region {
            used: AtomicU64::new(0),
            inner: Lock::new(Inner {
                parts: Vec::new(),
                members: Vec::new(),
                last: Cell::new(None),
            }),
        };
        Regions {
            regions: repeat_with(region).take(count).collect(),
            time: AtomicU64::new(1),
        }
    }

    /// The region that the member's vCPU is in.
    fn of(&self, member: &Member) -> Option<&Region> {
        member.here?;
        let region = usize::from(member.region).checked_sub(1)?;
        self.regions.get(region)
    }

    /// The vCPU is about to use other tables. Its flags mean nothing until it comes to a program.
    pub(crate) fn leave(&self, member: &mut Member) {
        if let Some(region) = self.of(member) {
            let mut inner = region.inner.lock();
            inner.members.retain(|inside| inside.cpu != member.cpu);
        }
        member.here = None;
    }

    /// At a `TLBI` for this vCPU alone, of these addresses for all ASIDs.
    pub(crate) fn dropped(&self, member: &mut Member, va: &RangeInclusive<u64>) {
        member.look_again();
        for region in &self.regions {
            let mut inner = region.inner.lock();
            let within = within(&inner.parts, va);
            for part in &mut inner.parts[within] {
                part.unlooked(va);
            }
        }
    }

    /// Before the vCPU runs code of a program: has it be in a region, with the flags that the program's tables give it.
    pub(crate) fn enter(
        &self,
        member: &mut Member,
        space: SpaceId,
        regime: &Regime,
        tables: &impl Tables,
        code: &impl Code,
    ) {
        if member.here == Some(space) && !member.again {
            return;
        }
        self.leave(member);
        member.again = false;
        let mut walker = Walker::new(tables, regime);
        let known = member.known[slot(space)].filter(|known| known.0 == space);
        let last = usize::from(member.region).saturating_sub(1);
        let first = known.map_or(last, |known| known.1);
        member.here = Some(space);
        let Some((region, mut inner)) = self.choose(first, &mut walker, code) else {
            member.region = 0;
            for flag in &member.flags.0 {
                step();
                flag.store(0, SeqCst);
            }
            return;
        };
        member.region = number(region);
        member.known[slot(space)] = Some((space, region));
        let time = self.time.fetch_add(1, SeqCst);
        step();
        self.regions[region].used.store(time, Relaxed);
        let Inner {
            parts,
            members,
            last,
        } = &mut *inner;
        let drop = dropping(last, member.region, code);
        let mut leads = [false; Parts::COUNT];
        for part in parts {
            if walker.last_table(part.table.va, true) == Some(part.table) {
                part.look_again(tables, &drop);
                leads[usize::from(SpaceId::part(part.table.va))] = true;
            }
        }
        for (flag, leads) in member.flags.0.iter().zip(leads) {
            step();
            flag.store(leads.into(), SeqCst);
        }
        members.push(Inside {
            cpu: member.cpu,
            regime: *regime,
            flags: member.flags,
        });
    }

    /// The region for a program with the walker's tables: `first`, unless it has too many others there.
    fn choose(
        &self,
        first: usize,
        walker: &mut Walker<'_, impl Tables>,
        code: &impl Code,
    ) -> Option<(usize, Held<'_, Inner>)> {
        // How many tables a region has in common with the program, and in how many parts each has another. Any region
        // would do: this is about how much code is there for it.
        let mut standing = |region: usize| {
            let inner = self.regions[region].inner.lock();
            let (mut same, mut others) = (0_usize, 0);
            for part in &inner.parts {
                match walker.last_table(part.table.va, true) {
                    Some(table) if table == part.table => same += 1,
                    Some(_) => others += 1,
                    None => {}
                }
            }
            (same, others)
        };
        let of_its_kind = |(same, others)| same >= others || same == 0 && others < FOREIGN;
        if of_its_kind(standing(first)) {
            return Some((first, self.regions[first].inner.lock()));
        }
        let best = (0..self.regions.len())
            .map(|region| (region, standing(region)))
            .filter(|&(_, (same, others))| same > others)
            .max_by_key(|&(region, (same, _))| (same, Reverse(region)));
        if let Some((region, _)) = best {
            return Some((region, self.regions[region].inner.lock()));
        }
        self.renew(code)
    }

    /// An empty region, or else that without members that was not used for longest, which then is empty.
    fn renew(&self, code: &impl Code) -> Option<(usize, Held<'_, Inner>)> {
        let mut free: Option<(u64, usize, Held<'_, Inner>)> = None;
        for (n, region) in self.regions.iter().enumerate() {
            let inner = region.inner.lock();
            let used = if inner.parts.is_empty() {
                0
            } else {
                region.used.load(Relaxed)
            };
            if free.as_ref().is_none_or(|free| used < free.0) && inner.members.is_empty() {
                free = Some((used, n, inner));
            }
        }
        let (_, region, mut inner) = free?;
        dropping(&inner.last, number(region), code)(ALL);
        inner.parts.clear();
        Some((region, inner))
    }

    /// What `walk` finds at `va`, and whether that page is the region's. If not, it is the program's alone.
    pub(crate) fn find<E>(
        &self,
        member: &Member,
        va: u64,
        tables: &impl Tables,
        walk: impl FnOnce() -> Result<(Leaf, Option<(LastTable, u64)>), E>,
        code: &impl Code,
    ) -> Result<(Leaf, bool), E> {
        let Some(region) = self.of(member) else {
            return walk().map(|(leaf, _)| (leaf, false));
        };
        let mut inner = region.inner.lock();
        // Under the lock, so that a vCPU that looks at the entries after its `TLBI` either finds this one, or this walk
        // is later than the `TLBI`.
        let (leaf, place) = walk()?;
        let Inner { parts, last, .. } = &mut *inner;
        let shared = leaf.allows.global
            && place.is_some_and(|(table, entry)| {
                let drop = dropping(last, member.region, code);
                let n = SpaceId::part(table.va);
                let Some(part) = part_with(parts, table) else {
                    return false;
                };
                // The flag of a part whose table was others is still there until a `TLBI`.
                let flag = &member.flags.0[usize::from(n)];
                step();
                if flag.load(SeqCst) == 0 {
                    part.look_again(tables, &drop);
                    step();
                    flag.store(1, SeqCst);
                }
                part.note(va, entry, &drop)
            });
        Ok((leaf, shared))
    }

    /// At a `TLBI` for all vCPUs that `member` does: takes back the flags of all whose tables no longer lead there, and
    /// drops the code whose entry is another now. With an ASID it is for the tables of that alone, and the entries of
    /// global pages stay. Returns when the last code of a region was dropped or flag taken, by whomever, for which the
    /// `TLBI` is to wait, and whether this vCPU itself has lost one: then its return stack for EL0 is of no use.
    pub(crate) fn look(
        &self,
        member: &Member,
        va: &RangeInclusive<u64>,
        asid: Option<u16>,
        tables: &impl Tables,
        code: &impl Code,
    ) -> (Option<Moment>, bool) {
        let (mut latest, mut own) = (None, false);
        for (n, region) in self.regions.iter().enumerate() {
            let mut inner = region.inner.lock();
            let Inner {
                parts,
                members,
                last,
            } = &mut *inner;
            let mut others = false;
            let within = within(parts, va);
            for part in &mut parts[within] {
                let mut is_used = false;
                for inside in &*members {
                    let flag = &inside.flags.0[usize::from(SpaceId::part(part.table.va))];
                    step();
                    if flag.load(SeqCst) == 0 {
                        continue;
                    }
                    let mut walker = Walker::new(tables, &inside.regime);
                    if walker.last_table(part.table.va, true) == Some(part.table) {
                        is_used = true;
                        continue;
                    }
                    step();
                    flag.store(0, SeqCst);
                    let itself = inside.cpu == member.cpu;
                    own |= itself;
                    others |= !itself;
                }
                if asid.is_some() {
                    continue;
                }
                if is_used {
                    part.compare(va, tables, dropping(last, number(n), code));
                } else {
                    part.unlooked(va);
                }
            }
            if others {
                last.set(last.get().max(Some(code.moment())));
            }
            latest = latest.max(last.get());
        }
        (latest, own)
    }
}

/// The place of a program among [`KNOWN`].
pub(crate) fn slot(space: SpaceId) -> usize {
    // The numbers of an ASID's spaces are above the bits for a region, and mostly 0.
    (usize::from(space.asid()) ^ ((space.0 >> 6) as usize * 41)) % KNOWN
}

/// The part with this table, which the region gets if it has none there. `None`: it has another, or the table is not for
/// one part.
fn part_with(parts: &mut Vec<Part>, table: LastTable) -> Option<&mut Part> {
    let at = match parts.binary_search_by_key(&table.va, |part| part.table.va) {
        Ok(at) => at,
        Err(at) => {
            let n = SpaceId::part(table.va);
            let is_part = table.end() - table.va == (1 << SpaceId::PART_BITS) - 1;
            if !is_part
                || parts.iter().any(|part| SpaceId::part(part.table.va) == n)
                || parts.try_reserve(1).is_err()
            {
                return None;
            }
            let part = Part {
                table,
                pages: Vec::new(),
                unchecked: None,
            };
            parts.insert(at, part);
            at
        }
    };
    Some(&mut parts[at]).filter(|part| part.table == table)
}

impl Part {
    /// Notes that a `TLBI` was for these addresses, and nobody has looked at the entries.
    fn unlooked(&mut self, va: &RangeInclusive<u64>) {
        let (start, end) = (self.table.va, self.table.end());
        let (start, end) = (start.max(*va.start()), end.min(*va.end()));
        let old = self.unchecked.take().unwrap_or(start..=end);
        self.unchecked = Some(start.min(*old.start())..=end.max(*old.end()));
    }

    /// Looks at the entries that are noted.
    fn look_again(&mut self, tables: &impl Tables, drop: impl Fn(RangeInclusive<u64>)) {
        if let Some(va) = self.unchecked.take() {
            self.compare(&va, tables, drop);
        }
    }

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

    /// Notes a page with code, and what its entry said. Whether the page can be the region's.
    fn note(&mut self, va: u64, entry: u64, drop: impl Fn(RangeInclusive<u64>)) -> bool {
        let index = self.table.index(va);
        match self.pages.binary_search_by_key(&index, |page| page.0) {
            Ok(at) => {
                if self.pages[at].1 != entry {
                    drop(self.table.page(index));
                    self.pages[at].1 = entry;
                }
            }
            Err(at) => {
                if self.pages.try_reserve(1).is_err() {
                    return false;
                }
                self.pages.insert(at, (index, entry));
            }
        }
        true
    }

    /// Which of the pages are at these addresses.
    fn within(&self, va: &RangeInclusive<u64>) -> Range<usize> {
        let table = &self.table;
        if *va.start() <= table.va && table.end() <= *va.end() {
            return 0..self.pages.len();
        }
        if *va.end() < table.va || table.end() < *va.start() {
            return 0..0;
        }
        let first = table.index(table.va.max(*va.start()));
        let last = table.index(table.end().min(*va.end()));
        let from = self.pages.partition_point(|page| page.0 < first);
        let to = self.pages.partition_point(|page| page.0 <= last);
        from..to
    }
}

/// Which of the parts have some of these addresses.
fn within(parts: &[Part], va: &RangeInclusive<u64>) -> Range<usize> {
    let from = parts.partition_point(|part| part.table.end() < *va.start());
    let to = parts.partition_point(|part| part.table.va <= *va.end());
    from..to.max(from)
}

#[cfg(test)]
mod tests {
    use alloc::boxed::Box;
    use alloc::collections::{BTreeMap, BTreeSet};
    use core::cell::{Cell, RefCell};

    use mmu::Registers;

    use super::*;

    const PAGE: u64 = 1 << 14;
    /// What one table of the last level is for.
    const PART: u64 = 1 << 25;
    const GLOBAL: bool = true;
    const fn ones(count: u32) -> u64 {
        (1 << count) - 1
    }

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
        gone: Cell<usize>,
        made: Cell<usize>,
        now: Cell<u64>,
    }

    fn member(cpu: usize) -> Member {
        Member::new(cpu, Box::leak(Box::default()))
    }

    impl Code for Machine {
        fn drop(&self, region: u8, va: RangeInclusive<u64>) -> Moment {
            let mut code = self.code.borrow_mut();
            let before = code.len();
            code.retain(|&(its, at), _| {
                its != region || at + PAGE - 1 < *va.start() || at > *va.end()
            });
            if code.len() == before {
                // As the cache: the time of what it has dropped there now, or none.
                return Moment(0);
            }
            self.gone.set(self.gone.get() + before - code.len());
            self.moment()
        }

        fn moment(&self) -> Moment {
            self.now.set(self.now.get() + 1);
            Moment(self.now.get())
        }
    }

    impl Machine {
        fn new(vcpus: usize) -> Machine {
            Machine {
                regions: Regions::new(REGIONS),
                members: (0..vcpus).map(member).collect(),
                code: RefCell::default(),
                gone: Cell::new(0),
                made: Cell::new(0),
                now: Cell::new(0),
            }
        }

        fn with<R>(&mut self, vcpu: usize, f: impl FnOnce(&Machine, &mut Member) -> R) -> R {
            let mut its = core::mem::replace(&mut self.members[vcpu], member(99));
            let r = f(self, &mut its);
            self.members[vcpu] = its;
            r
        }

        fn enter(&mut self, vcpu: usize, memory: &Memory, program: &Program) {
            let (space, regime) = (program.space, &program.regime);
            self.with(vcpu, |all, member| {
                all.regions.enter(member, space, regime, memory, all);
            });
        }

        fn has(&self, vcpu: usize, va: u64) -> bool {
            self.members[vcpu].flags.has(va)
        }

        /// Runs code at `va`, as translated code does it: that of the region if there is any and the flag is set. Gives
        /// its frame, and whether it is the region's.
        fn run(
            &mut self,
            vcpu: usize,
            memory: &Memory,
            program: &Program,
            va: u64,
        ) -> Option<(u64, bool)> {
            let there = (self.members[vcpu].region(), va);
            if self.has(vcpu, va)
                && let Some(&frame) = self.code.borrow().get(&there)
            {
                return Some((frame, true));
            }
            let walk = || Walker::new(memory, &program.regime).walk_in_last(va, true);
            let find = |all: &Machine, member: &mut Member| {
                all.regions.find(member, va, memory, walk, all).ok()
            };
            let (leaf, shared) = self.with(vcpu, find)?;
            if shared {
                let before = self.code.borrow_mut().insert(there, leaf.pa);
                let new = before != Some(leaf.pa);
                self.made.set(self.made.get() + usize::from(new));
            }
            Some((leaf.pa, shared))
        }

        /// A `TLBI` for all vCPUs, by this one. Whether it has lost a flag.
        fn look(
            &self,
            vcpu: usize,
            va: &RangeInclusive<u64>,
            memory: &Memory,
        ) -> (Option<Moment>, bool) {
            let member = &self.members[vcpu];
            self.regions.look(member, va, None, memory, self)
        }

        /// A `TLBI` for this vCPU alone.
        fn dropped(&mut self, vcpu: usize, va: &RangeInclusive<u64>) {
            self.regions.dropped(&mut self.members[vcpu], va);
        }

        /// As at a switch between programs with other regions.
        fn switch(&mut self, vcpu: usize, memory: &Memory, program: &Program) {
            self.regions.leave(&mut self.members[vcpu]);
            self.dropped(vcpu, &ALL);
            self.enter(vcpu, memory, program);
        }
    }

    #[test]
    fn programs_of_two_regions_in_turn_leave_each_others_code_alone() {
        let memory = Memory::default();
        let tables = |n: u64| -> Vec<u64> {
            let part = |at| memory.part(100, (n * 8 + at) << 30, GLOBAL);
            (0..FOREIGN as u64).map(part).collect()
        };
        let [first, second] = [1, 2].map(tables);
        let programs = [
            Program::new(&memory, 1, &first),
            Program::new(&memory, 2, &second),
            Program::new(&memory, 3, &first),
            Program::new(&memory, 4, &[]),
        ];
        let mut machine = Machine::new(1);
        for round in 0..1000 {
            for (n, program) in programs.iter().enumerate() {
                machine.switch(0, &memory, program);
                for part in 0..FOREIGN as u64 {
                    let frame = |of: u64| Some((((of * 8 + part) << 30) + 3 * PAGE, true));
                    let found = machine.run(0, &memory, program, part * PART + 3 * PAGE);
                    assert_eq!(found, [frame(1), frame(2), frame(1), None][n]);
                }
                let region = machine.members[0].region();
                if round > 0 && n < 3 {
                    assert_eq!(region, [1, 2, 1][n]);
                }
            }
        }
        assert_eq!((machine.made.get(), machine.gone.get()), (2 * FOREIGN, 0));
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
        assert_eq!(machine.gone.get(), 0, "no TLBI yet");
        machine.dropped(0, &(3 * PAGE + 4..=5 * PAGE));
        machine.enter(0, &memory, &program);
        assert_eq!(machine.gone.get(), 2, "those that the TLBI was for");
        let mut at = |n: u64| machine.run(1, &memory, &program, n * PAGE);
        assert_eq!([at(3), at(5)], [Some((5 << 30, true)), None]);
        // An ARM CPU's TLB may still have the old one, whichever program runs.
        let old = Some(((1 << 30) + 9 * PAGE, true));
        assert_eq!(at(9), old);
        let new = Program::new(&memory, 2, &[part]);
        let mut come = |told: bool| {
            if told {
                machine.dropped(0, &(9 * PAGE..=9 * PAGE));
            }
            machine.regions.leave(&mut machine.members[1]);
            machine.enter(1, &memory, &new);
            machine.run(1, &memory, &new, 9 * PAGE)
        };
        assert_eq!(come(false), old);
        // The TLB of one that comes after another's `TLBI` can't: a kernel may know that it ran nothing there before.
        assert_eq!(come(true), Some((6 << 30, true)));
    }

    #[test]
    fn a_program_has_of_a_region_what_its_own_tables_lead_to() {
        let memory = Memory::default();
        let [both, one, own] = [1, 2, 3].map(|n| memory.part(10, n << 30, n < 3));
        let programs = [
            Program::new(&memory, 1, &[both, one]),
            Program::new(&memory, 2, &[]),
            Program::new(&memory, 3, &[own, one]),
        ];
        let mut machine = Machine::new(3);
        let run = |machine: &mut Machine, vcpu| {
            [0, PART].map(|va| machine.run(vcpu, &memory, &programs[vcpu], va))
        };
        for (vcpu, program) in programs.iter().enumerate() {
            machine.enter(vcpu, &memory, program);
        }
        let shared = [1, 2].map(|n| Some((n << 30, true)));
        assert_eq!(run(&mut machine, 0), shared);
        assert_eq!(
            run(&mut machine, 1),
            [None, None],
            "a new program has no tables"
        );
        assert_eq!(run(&mut machine, 2), [Some((3 << 30, false)), shared[1]]);
        assert_eq!(machine.made.get(), 2);
        // It gets one after the other, without a word of its kernel.
        for (n, part) in [both, one].into_iter().enumerate() {
            programs[1].set(&memory, n as u64, part);
            assert_eq!(run(&mut machine, 1)[..=n], shared[..=n]);
        }
        assert_eq!((machine.made.get(), machine.gone.get()), (2, 0));
        assert!(machine.members.iter().all(|member| member.region() == 1));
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
        assert_eq!(machine.gone.get(), 0);
        for n in [3, 4, 5] {
            memory.map(part, n, 5 << 30, GLOBAL);
        }
        let va = 4 * PAGE..=5 * PAGE;
        machine.look(0, &va, &memory);
        assert_eq!(machine.gone.get(), 2);
        let mut at = |n: u64| machine.run(1, &memory, &programs[1], n * PAGE);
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
        assert_eq!((machine.gone.get(), machine.made.get()), (1, 2));
    }

    #[test]
    fn a_program_with_another_table_goes_its_own_way_there() {
        let memory = Memory::default();
        let [old, new] = [1, 2].map(|n| memory.part(10, n << 30, GLOBAL));
        let own = memory.part(10, 3 << 30, !GLOBAL);
        let programs = [1, 2].map(|asid| Program::new(&memory, asid, &[old]));
        let mut machine = Machine::new(2);
        for vcpu in [0, 1] {
            machine.enter(vcpu, &memory, &programs[vcpu]);
            machine.run(vcpu, &memory, &programs[vcpu], 0);
        }
        for (part, frame) in [(own, 3 << 30), (new, 2 << 30)] {
            programs[0].set(&memory, 0, part);
            machine.dropped(0, &(0..=PART - 1));
            machine.enter(0, &memory, &programs[0]);
            let found = machine.run(0, &memory, &programs[0], 0);
            assert_eq!(found, Some((frame, false)));
            let found = machine.run(1, &memory, &programs[1], 0);
            assert_eq!(found, Some((1 << 30, true)));
        }
        // A `TLBI` for all: then nobody has the old one.
        programs[1].set(&memory, 0, new);
        assert!(!machine.look(0, &(0..=0), &memory).1);
        assert_eq!(
            machine.run(1, &memory, &programs[1], 0),
            Some((2 << 30, false))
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
        assert_eq!(machine.look(0, &ALL, &memory), (None, false));
        for n in [3, 5] {
            memory.map(part, n, 5 << 30, GLOBAL);
        }
        // The other one may be at work in the old code of this page when the first has it dropped.
        machine.dropped(0, &(3 * PAGE..=3 * PAGE));
        machine.enter(0, &memory, &program);
        assert_eq!(machine.gone.get(), 1);
        assert_eq!(
            machine.look(0, &(3 * PAGE..=3 * PAGE), &memory),
            (Some(Moment(1)), false)
        );
        // The last of several has none to drop: its units had to make room.
        machine
            .code
            .borrow_mut()
            .remove(&(machine.members[0].region(), 9 * PAGE));
        memory.unmap(part, 9);
        assert_eq!(machine.look(1, &ALL, &memory), (Some(Moment(2)), false));
        assert_eq!(machine.gone.get(), 2);
    }

    #[test]
    fn a_program_that_ends_leaves_the_code_to_the_others() {
        let memory = Memory::default();
        let [part, other] = [1, 2].map(|n| memory.part(10, n << 30, GLOBAL));
        let programs = [1, 2, 3].map(|asid| Program::new(&memory, asid, &[part, other]));
        let mut machine = Machine::new(3);
        let run = |machine: &mut Machine, vcpu, program: &Program| {
            [0, PART].map(|va| machine.run(vcpu, &memory, program, va))
        };
        let found = [1, 2].map(|n| Some((n << 30, true)));
        // With another program there, and as the only one.
        for others in [true, false] {
            if others {
                machine.enter(2, &memory, &programs[1]);
            } else {
                machine.regions.leave(&mut machine.members[2]);
            }
            // Two of its threads.
            for vcpu in [0, 1] {
                machine.switch(vcpu, &memory, &programs[0]);
                assert_eq!(run(&mut machine, vcpu, &programs[0]), found);
            }
            let before = machine.now.get();
            programs[0].set(&memory, 0, 0);
            let (moment, own) = machine.look(0, &(0..=PART - 1), &memory);
            assert!(
                own && moment > Some(Moment(before)),
                "the other is to let go"
            );
            for vcpu in [0, 1] {
                assert_eq!([0, PART].map(|va| machine.has(vcpu, va)), [false, true]);
                assert_eq!(run(&mut machine, vcpu, &programs[0]), [None, found[1]]);
            }
            let moment = machine.look(1, &(0..=PART - 1), &memory).0;
            assert_eq!(
                moment,
                Some(Moment(machine.now.get())),
                "nothing new to wait for"
            );
            machine.switch(0, &memory, &programs[2]);
            assert_eq!(run(&mut machine, 0, &programs[2]), found);
            programs[0].set(&memory, 0, part);
        }
        assert_eq!((machine.gone.get(), machine.made.get()), (0, 2));
    }

    #[test]
    fn a_tlbi_by_asid_takes_flags_and_no_pages() {
        let memory = Memory::default();
        let part = memory.part(10, 1 << 30, GLOBAL);
        let programs = [1, 2].map(|asid| Program::new(&memory, asid, &[part]));
        let mut machine = Machine::new(2);
        for vcpu in [0, 1] {
            machine.enter(vcpu, &memory, &programs[vcpu]);
            machine.run(vcpu, &memory, &programs[vcpu], 0);
        }
        memory.map(part, 0, 5 << 30, GLOBAL);
        programs[0].set(&memory, 0, 0);
        let look = |machine: &Machine| {
            let member = &machine.members[1];
            machine
                .regions
                .look(member, &ALL, Some(1), &memory, machine)
        };
        assert!(!look(&machine).1);
        assert_eq!([0, 1].map(|vcpu| machine.has(vcpu, 0)), [false, true]);
        assert_eq!(machine.gone.get(), 0);
        // For itself alone.
        programs[1].set(&memory, 0, 0);
        machine.members[1].look_again();
        machine.enter(1, &memory, &programs[1]);
        assert_eq!(machine.run(1, &memory, &programs[1], 0), None);
        assert_eq!(machine.gone.get(), 0);
    }

    #[test]
    fn when_all_regions_are_taken_the_one_left_for_longest_is_emptied() {
        let memory = Memory::default();
        let program = |asid: u16| {
            let part = |at| memory.part(1, (u64::from(asid) * 8 + at) << 30, GLOBAL);
            let parts: Vec<_> = (0..FOREIGN as u64).map(part).collect();
            Program::new(&memory, asid, &parts)
        };
        let programs: Vec<_> = (0..=REGIONS as u16).map(program).collect();
        // One stays in the first, so that the second is the oldest.
        let mut machine = Machine::new(REGIONS + 1);
        let run = |machine: &mut Machine, vcpu, n: usize| {
            machine.switch(vcpu, &memory, &programs[n]);
            for part in 0..FOREIGN as u64 {
                let found = machine.run(vcpu, &memory, &programs[n], part * PART);
                let (frame, shared) = found.unwrap();
                assert_eq!(frame, (n as u64 * 8 + part) << 30);
                if !shared {
                    return None;
                }
            }
            Some(machine.members[vcpu].region())
        };
        assert_eq!(run(&mut machine, 0, 0), Some(1));
        for n in 1..REGIONS {
            assert_eq!(run(&mut machine, 1, n), Some(number(n)));
        }
        assert_eq!(run(&mut machine, 1, REGIONS), Some(2));
        assert_eq!(machine.gone.get(), FOREIGN);
        assert_eq!(run(&mut machine, 0, 0), Some(1), "still there");
        for (vcpu, n) in (1..).zip((0..=REGIONS).filter(|&n| n != 1)) {
            assert!(run(&mut machine, vcpu, n).is_some());
        }
        // There is a vCPU in each: the program is alone with its code.
        assert_eq!(run(&mut machine, 0, 1), None);
        assert_eq!(run(&mut machine, 0, 1), None);
        assert_eq!(run(&mut machine, 1, 0), Some(1));
    }

    /// What an ARM CPU may still use, for each of a few pages.
    #[derive(Clone, Default)]
    struct Tlb {
        /// Frames, whichever program had them there: all pages are global, or as good as that.
        frames: BTreeMap<u64, BTreeSet<Option<u64>>>,
        /// Tables of the last level, by the program and the part.
        tables: BTreeSet<(usize, u64, u64)>,
    }

    /// Kernels that change tables and entries at will, and tell the vCPUs or not. No vCPU runs what its TLB can't have
    /// any more.
    #[test]
    fn no_vcpu_runs_what_no_walk_since_its_last_tlbi_has_found() {
        const PARTS: u64 = 3;
        const PAGES: u64 = 2;
        const VCPUS: usize = 3;
        /// What the entry of a page may have said, for whoever walks there: all that it did since the last `TLBI` of
        /// any vCPU for that page.
        type Said = BTreeMap<(u64, u64), BTreeSet<Option<u64>>>;
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as usize % n
        };
        let pages = || (0..PARTS).flat_map(|part| (0..PAGES).map(move |page| (part, page)));
        for _ in 0..200 {
            let memory = Memory::default();
            let tables: Vec<Vec<u64>> = (0..PARTS)
                .map(|_| {
                    (0..3)
                        .map(|n| memory.part(PAGES, (1 + n) << 30, n != 2))
                        .collect()
                })
                .collect();
            let programs: Vec<_> = (1..=4)
                .map(|asid| Program::new(&memory, asid, &[]))
                .collect();
            let entry = |program: usize, part: u64| {
                let entry = memory.read(programs[program].root + part * 8);
                entry.unwrap() & !3
            };
            let frame = |table: u64, page: u64| {
                let entry = memory.read(table + page * 8).unwrap();
                (entry & 1 != 0).then_some(entry & (ones(47) & !(PAGE - 1)))
            };
            let mut machine = Machine::new(VCPUS);
            let mut now = [0; VCPUS];
            let mut tlbs = vec![Tlb::default(); VCPUS];
            let mut said = Said::new();
            for vcpu in 0..VCPUS {
                machine.switch(vcpu, &memory, &programs[0]);
            }
            for _ in 0..600 {
                for (part, page) in pages() {
                    for &table in &tables[part as usize] {
                        let now = frame(table, page);
                        said.entry((table, page)).or_default().insert(now);
                    }
                }
                for (vcpu, tlb) in tlbs.iter_mut().enumerate() {
                    let program = now[vcpu];
                    for part in 0..PARTS {
                        tlb.tables.insert((program, part, entry(program, part)));
                    }
                    for (part, page) in pages() {
                        let frames = tlb.frames.entry(part * PART + page * PAGE).or_default();
                        for &(of, its, table) in &tlb.tables {
                            if (of, its) == (program, part) {
                                if table == 0 {
                                    frames.insert(None);
                                } else {
                                    frames.extend(&said[&(table, page)]);
                                }
                            }
                        }
                    }
                }
                let vcpu = below(VCPUS);
                let (part, page) = (below(PARTS as usize) as u64, below(PAGES as usize) as u64);
                let range = match below(3) {
                    0 => 0..=PARTS * PART - 1,
                    1 => part * PART..=(part + 1) * PART - 1,
                    _ => part * PART + page * PAGE..=part * PART + (page + 1) * PAGE - 1,
                };
                // The vCPUs that a `TLBI` is for, and the program if it is by ASID.
                let mut told = None;
                match below(12) {
                    0 => {
                        now[vcpu] = below(programs.len());
                        let program = &programs[now[vcpu]];
                        machine.regions.leave(&mut machine.members[vcpu]);
                        machine.enter(vcpu, &memory, program);
                    }
                    1 | 2 => {
                        let table = [0, tables[part as usize][below(3)]][below(2)];
                        programs[below(programs.len())].set(&memory, part, table);
                    }
                    3 => {
                        let table = tables[part as usize][below(3)];
                        let to = (1 + below(7) as u64) << 30;
                        memory.map(table, page, to, table != tables[part as usize][2]);
                    }
                    4 => told = Some((0..VCPUS, None)),
                    5 => told = Some((vcpu..vcpu + 1, None)),
                    6 => told = Some((0..VCPUS, Some(below(programs.len())))),
                    7 => told = Some((vcpu..vcpu + 1, Some(now[vcpu]))),
                    _ => {
                        let at = part * PART + page * PAGE;
                        machine.enter(vcpu, &memory, &programs[now[vcpu]]);
                        let ran = machine.run(vcpu, &memory, &programs[now[vcpu]], at);
                        let ran = ran.map(|(frame, _)| frame);
                        let may = &tlbs[vcpu].frames[&at];
                        assert!(may.contains(&ran), "{ran:x?} at {at:x}, not of {may:x?}");
                    }
                }
                if let Some((vcpus, program)) = told {
                    let asid = program.map(|program| program as u16 + 1);
                    if vcpus.len() == VCPUS {
                        let va = if asid.is_some() { &ALL } else { &range };
                        let member = &machine.members[vcpu];
                        machine.regions.look(member, va, asid, &memory, &machine);
                    } else if asid.is_some() {
                        machine.members[vcpu].look_again();
                    } else {
                        machine.dropped(vcpu, &range);
                    }
                    if program.is_none() {
                        for (part, page) in pages() {
                            if range.contains(&(part * PART + page * PAGE)) {
                                said.retain(|&(table, its), _| {
                                    its != page || !tables[part as usize].contains(&table)
                                });
                            }
                        }
                    }
                    for tlb in &mut tlbs[vcpus] {
                        if let Some(program) = program {
                            tlb.tables.retain(|&(of, ..)| of != program);
                            continue;
                        }
                        let ends = |part: u64| (part * PART, (part + 1) * PART - 1);
                        tlb.tables.retain(|&(_, part, _)| {
                            ends(part).1 < *range.start() || *range.end() < ends(part).0
                        });
                        tlb.frames.retain(|at, _| !range.contains(at));
                    }
                }
            }
        }
    }
}
