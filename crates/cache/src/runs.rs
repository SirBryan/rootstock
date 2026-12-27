//! Which vCPU may enter which page of code, for all pages that have been let in: those that are awake.
//!
//! **A run** is some of the pages that one last-level table leads to, for one context. Every page is of one run, which has
//! one [mark](crate::marks) for them all, so that a jump from one to another needs no gate. **A vCPU has the mark if, in the
//! space it is in, it has found every page of the run by walks of its own, since the last `TLBI` for each.**
//!
//! So a page that comes to a run takes the marks of the others, and a `TLBI` for one page those of all. A log says which
//! pages are to be looked at again. A vCPU without the mark reads what is new there, mostly one page, and has the mark
//! again. **How far it has read is a second mark**: it says that every page before that stands. A `TLBI` for a whole space
//! takes both, so the vCPU looks at every page.
//!
//! **What a vCPU has found is kept for each space it was in.** Only the marks of the space it is in now are where gates
//! read them, beside those of the kernel's code, which is the same in every space. [`Cache::go_to`] puts others there.
//!
//! **What a vCPU has found by global mappings it has found for all programs**, as its TLB would have it until a `TLBI`. macOS has
//! its libraries so. A run of such pages has one mark for a vCPU, in [`SpaceId::COMMON`], and a page that a walk finds for one
//! ASID alone is none of them.
//!
//! **Programs may have the same page beside others that differ.** Who asks for it finds that some of the run's pages
//! aren't theirs. These leave together, for a run of their own. So in the end a run is what always goes together.
//!
//! Everything here is under the cache's lock.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::ops::RangeInclusive;

use unit::{Ctx, SpaceId};

use crate::marks::{Marks, Numbers};
use crate::moments::{Dropped, Moments};
use crate::x86::displacement;
use crate::{Block, Cache, Inner, Key, Moment, NONE, PAGE, Page, Places, Retired, level, slots_of};

/// How many pages back a vCPU can read. One that is further behind looks at the whole run.
const LOG: usize = 32;

/// How many runs are looked at for one that a page can come to.
const LOOKED_AT: usize = 8;

/// The bits of an address that one table of the last level is for: 32 MiB, as it is with pages of 16 KiB.
const TABLE: u32 = 25;

/// The addresses of one last-level table, by their number.
const fn part(va: u64) -> u64 {
    va >> TABLE
}

/// How many entries [`Vcpu::forgotten`] has at most: it only tells apart why a vCPU asks.
const FORGOTTEN: usize = 1 << 14;

/// What a run can have pages of: a context, the addresses of one last-level table, and whether its marks are for every program.
type Whose = (Ctx, u64, bool);

/// What a vCPU has found in a space.
type Set = (usize, SpaceId);

/// Every run, by its number, which is that of its mark.
pub(crate) struct Runs {
    marks: Marks,
    numbers: Numbers,
    all: BTreeMap<u32, Run>,
    at: BTreeMap<Whose, Vec<u32>>,
    vcpus: Box<[Vcpu]>,
    /// How many pages were noted and runs made. No two entries of any log have the same place.
    noted: u64,
    /// How often a set got a mark, and how often a `TLBI` for a page took marks.
    pub(crate) marked: u64,
    pub(crate) unmarked: u64,
    /// As [`Tally::asks`](crate::Tally::asks).
    pub(crate) asks: [(u64, u64); 4],
    /// How often pages left a run for another.
    pub(crate) split: u64,
}

struct Run {
    whose: Whose,
    pages: BTreeSet<Key>,
    /// The pages to look at again, and whether a `TLBI` is why.
    log: VecDeque<(Key, bool)>,
    /// The place of the first that is still in the log. Of a new run it is behind every place before.
    first: u64,
    /// How far any set has read.
    read: u64,
    /// The sets that have the mark.
    held: BTreeSet<Set>,
    /// When a mark was last taken from a vCPU that was in the space: until all were quiet since then, one that has none may
    /// still be in the run.
    left: Moment,
}

struct Vcpu {
    /// The space whose marks are where gates read them, beside those that [are always](SpaceId::is_always).
    now: SpaceId,
    /// For each space the runs that the vCPU has looked at. What it has forgotten isn't there, so a `TLBI` for spaces that
    /// it has not been in since the last one costs nothing.
    sets: BTreeMap<SpaceId, BTreeMap<u32, Seen>>,
    forgotten: BTreeSet<(SpaceId, u32)>,
}

/// What a set has seen of a run.
#[derive(Clone, Copy)]
struct Seen {
    /// Up to which place of the log, while it has not the mark.
    to: u64,
    /// It is in [`Run::held`].
    has: bool,
}

impl Run {
    fn end(&self) -> u64 {
        self.first + self.log.len() as u64
    }
}

impl Runs {
    pub(crate) fn new(marks: Marks) -> Runs {
        let vcpu = |_| Vcpu {
            now: SpaceId::GLOBAL,
            sets: BTreeMap::new(),
            forgotten: BTreeSet::new(),
        };
        Runs {
            vcpus: (0..marks.cpus()).map(vcpu).collect(),
            marks,
            numbers: Numbers::new(),
            all: BTreeMap::new(),
            at: BTreeMap::new(),
            noted: 0,
            marked: 0,
            unmarked: 0,
            asks: [(0, 0); 4],
            split: 0,
        }
    }

    /// Whether there is a number for another run.
    pub(crate) fn has_left(&self) -> bool {
        self.numbers.left() > 0
    }

    pub(crate) fn give_back(&mut self, number: u32) {
        self.numbers.give(number);
    }

    /// Bytes from the allocator, about.
    pub(crate) fn bytes(&self) -> usize {
        const OF_RUN: usize = 1024;
        self.all.len() * OF_RUN
    }

    /// What a vCPU goes by for a context, and for runs that are common or not.
    fn set(&self, cpu: usize, ctx: Ctx, is_common: bool) -> Set {
        let space = if ctx.has(Ctx::EL1) {
            SpaceId::GLOBAL
        } else if is_common {
            SpaceId::COMMON
        } else {
            self.vcpus[cpu].now
        };
        (cpu, space)
    }

    fn is_common(&self, number: u32) -> bool {
        self.all.get(&number).is_some_and(|run| run.whose.2)
    }

    /// Whether gates read this set's marks.
    fn is_in_use(&self, (cpu, space): Set) -> bool {
        space.is_always() || self.vcpus[cpu].now == space
    }

    pub(crate) fn has(&self, cpu: usize, number: u32) -> bool {
        self.marks.has(cpu, number)
    }

    /// Another space's marks go to where gates read them. The vCPU is in no code of the one before, nor will it come back
    /// there but by a gate.
    fn go_to(&mut self, cpu: usize, space: SpaceId) {
        let before = core::mem::replace(&mut self.vcpus[cpu].now, space);
        if before == space {
            return;
        }
        for (space, is_there) in [(before, false), (space, true)] {
            if space.is_always() {
                continue;
            }
            let runs = self.vcpus[cpu].sets.get(&space).into_iter().flatten();
            for (&number, _) in runs.filter(|(_, seen)| seen.has) {
                if is_there {
                    self.marks.set(cpu, number);
                } else {
                    self.marks.take(cpu, number);
                }
            }
        }
    }

    /// Takes the mark of a run from those sets that `which` names. Whether a vCPU may be in the run by it now.
    fn take(&mut self, number: u32, which: impl Fn(Set) -> bool) -> bool {
        let Some(run) = self.all.get_mut(&number) else {
            return false;
        };
        let end = run.end();
        let mut any = false;
        run.held.retain(|&set| {
            let (cpu, space) = set;
            if !which(set) {
                return true;
            }
            run.read = end;
            let vcpu = &mut self.vcpus[cpu];
            let is_in_use = space.is_always() || vcpu.now == space;
            any |= is_in_use;
            if is_in_use {
                self.marks.take(cpu, number);
            }
            let seen = Seen {
                to: end,
                has: false,
            };
            vcpu.sets.entry(space).or_default().insert(number, seen);
            false
        });
        any
    }

    /// Everybody without the mark is to look at a page.
    fn note(&mut self, number: u32, key: &Key, is_tlbi: bool) {
        let Some(run) = self.all.get_mut(&number) else {
            return;
        };
        // A page that nobody has looked at since it was noted is noted, and the log is short.
        let mut unread = run
            .log
            .range((run.read.max(run.first) - run.first) as usize..);
        if unread.any(|&(other, by_tlbi)| other == *key && by_tlbi >= is_tlbi) {
            return;
        }
        if run.log.len() == LOG {
            run.log.pop_front();
            run.first += 1;
        }
        run.log.push_back((*key, is_tlbi));
        self.noted += 1;
    }

    /// A run of these pages, if there is a number for one.
    fn make(&mut self, whose: Whose) -> Option<u32> {
        let number = self.numbers.take()?;
        self.noted += 1;
        let run = Run {
            whose,
            pages: BTreeSet::new(),
            log: VecDeque::new(),
            first: self.noted,
            read: self.noted,
            held: BTreeSet::new(),
            left: Moment::PAST,
        };
        self.all.insert(number, run);
        self.at.entry(whose).or_default().push(number);
        Some(number)
    }

    /// A page that is awake is gone, or asleep. True if the run is gone as well: its number is to be
    /// [given back](Runs::give_back) once all were quiet.
    #[must_use]
    pub(crate) fn part(&mut self, number: u32, key: &Key) -> bool {
        let Some(run) = self.all.get_mut(&number) else {
            return false;
        };
        run.pages.remove(key);
        if !run.pages.is_empty() {
            return false;
        }
        let whose = run.whose;
        self.take(number, |_| true);
        self.all.remove(&number);
        if let Some(numbers) = self.at.get_mut(&whose) {
            numbers.retain(|&other| other != number);
            if numbers.is_empty() {
                self.at.remove(&whose);
            }
        }
        true
    }

    /// Whether no vCPU has the mark, nor is there still.
    pub(crate) fn is_unused(&self, number: u32, moments: &Moments) -> bool {
        let run = self.all.get(&number);
        run.is_some_and(|run| run.held.is_empty() && moments.passed(run.left))
    }

    /// The pages that a set has to look at before it gets the mark, each once. And why, as in [`Runs::asks`].
    fn unread(&self, number: u32, (cpu, space): Set) -> (Vec<Key>, usize) {
        let Some(run) = self.all.get(&number) else {
            return (Vec::new(), 0);
        };
        let read = self.vcpus[cpu].sets.get(&space);
        let read = read.and_then(|numbers| numbers.get(&number));
        let Some(from) = read.and_then(|read| read.to.checked_sub(run.first)) else {
            return (
                run.pages.iter().copied().collect(),
                usize::from(self.vcpus[cpu].forgotten.contains(&(space, number))),
            );
        };
        let log = run.log.range(from as usize..);
        let why = if log.clone().any(|&(_, is_tlbi)| is_tlbi) {
            2
        } else {
            3
        };
        let pages = log.map(|(key, _)| *key);
        let mut pages: Vec<Key> = pages.filter(|key| run.pages.contains(key)).collect();
        pages.sort_unstable();
        pages.dedup();
        (pages, why)
    }

    /// A set has to look at so many pages.
    fn asked(&mut self, why: usize, pages: usize) {
        self.asks[why].0 += 1;
        self.asks[why].1 += pages as u64;
    }

    /// A set has looked at them, and they stand.
    fn mark(&mut self, number: u32, set: Set) {
        let is_in_use = self.is_in_use(set);
        let Some(run) = self.all.get_mut(&number) else {
            return;
        };
        let (cpu, space) = set;
        let seen = Seen {
            to: run.end(),
            has: true,
        };
        run.read = seen.to;
        let vcpu = &mut self.vcpus[cpu];
        vcpu.forgotten.remove(&(space, number));
        let sets = &mut vcpu.sets;
        let before = sets.entry(space).or_default().insert(number, seen);
        if before.is_some_and(|before| before.has) {
            return;
        }
        run.held.insert(set);
        if is_in_use {
            self.marks.set(cpu, number);
        }
        self.marked += 1;
    }

    /// These spaces have found nothing any more of what is at these addresses: that of one vCPU, or of all. Whether one may
    /// be in code by a mark that was taken, or by one that was taken before.
    fn forget(
        &mut self,
        cpu: Option<usize>,
        spaces: &RangeInclusive<SpaceId>,
        va: &RangeInclusive<u64>,
        left: impl Fn() -> Moment,
    ) -> Option<Moment> {
        let parts = part(*va.start())..=part(*va.end());
        let cpus = cpu.map_or(0..self.vcpus.len(), |cpu| cpu..cpu + 1);
        let (mut gone, mut any) = (Vec::new(), false);
        for cpu in cpus {
            let vcpu = &mut self.vcpus[cpu];
            if vcpu.forgotten.len() > FORGOTTEN {
                vcpu.forgotten.clear();
            }
            any |= spaces.contains(&vcpu.now) || spaces.end().is_always();
            for (&space, numbers) in vcpu.sets.range_mut(spaces.clone()) {
                let is_in_use = space.is_always() || vcpu.now == space;
                numbers.retain(|&number, seen| {
                    let Some(run) = self.all.get_mut(&number) else {
                        return false;
                    };
                    if !parts.contains(&run.whose.1) {
                        return true;
                    }
                    if seen.has {
                        run.held.remove(&(cpu, space));
                        if is_in_use {
                            self.marks.take(cpu, number);
                            gone.push(number);
                        }
                    }
                    vcpu.forgotten.insert((space, number));
                    false
                });
            }
            vcpu.sets.retain(|_, numbers| !numbers.is_empty());
        }
        if !any {
            return None;
        }
        // When all are written.
        let moment = left();
        for number in gone {
            if let Some(run) = self.all.get_mut(&number) {
                run.left = moment;
            }
        }
        Some(moment)
    }
}

impl Cache {
    /// vCPU `cpu` goes to a space, whose marks are those that it has found there. It is in no translated code. That of EL0 it
    /// enters only by addresses from now on, and has emptied its return stack.
    pub fn go_to(&self, cpu: usize, space: SpaceId) {
        if let Some(runs) = &mut self.inner.lock().runs {
            runs.go_to(cpu, space);
        }
    }

    /// Whether a vCPU may enter a page that it has found by a walk, from now on. A change of its frame's bytes since `since`
    /// means no. `look` says of some pages whether its tables lead to them now.
    pub(crate) fn let_in(
        &self,
        inner: &mut Inner,
        cpu: usize,
        key: &Key,
        since: Moment,
        look: &mut dyn FnMut(&mut [Asked]),
    ) -> bool {
        let Some(page) = inner.pages.get(key) else {
            return false;
        };
        let (asleep, number) = (page.asleep, page.number);
        if !asleep
            && inner
                .runs
                .as_ref()
                .is_none_or(|runs| number.is_some_and(|number| runs.has(cpu, number)))
        {
            return true;
        }
        if inner.changed.contains_key(&key.frame) || inner.recent.overtook(key, since) {
            return false;
        }
        let Some(runs) = &mut inner.runs else {
            inner.wake(key);
            return true;
        };
        // The walk that counts: a `TLBI` for it was before this, and then the walk sees what is there now, or takes the mark.
        let found = walked((&mut inner.pages, &mut inner.places), look, &[*key]);
        let Some(mapping) = found.first().and_then(|asked| asked.found) else {
            return false;
        };
        let is_global = mapping.global && !key.ctx.has(Ctx::EL1);
        let is_common = number.map_or(is_global, |number| runs.is_common(number));
        if is_common && !is_global {
            // It comes to another run, and stays there, whoever finds it, until it sleeps again.
            self.put_to_sleep(inner, *key);
            return self.let_in(inner, cpu, key, since, look);
        }
        let set = runs.set(cpu, key.ctx, is_common);
        let number = if let Some(number) = number {
            let (mut unread, why) = runs.unread(number, set);
            unread.retain(|other| other != key);
            runs.asked(why, unread.len() + 1);
            let wrong = astray(
                (&mut inner.pages, &mut inner.places),
                look,
                &unread,
                is_common,
            );
            if !wrong.is_empty() {
                self.split(inner, number, &wrong);
            }
            number
        } else {
            let Some(number) = inner.run_for(set, key, is_common, look) else {
                return false;
            };
            self.join(inner, number, set, key);
            number
        };
        if let Some(runs) = &mut inner.runs {
            runs.mark(number, set);
        }
        inner.is_used(key);
        true
    }

    /// A page wakes, in a run whose other pages the set has found. Nobody else has found this one.
    fn join(&self, inner: &mut Inner, number: u32, set: Set, key: &Key) {
        let level = level(key.ctx);
        let Some(page) = inner.pages.get(key) else {
            return;
        };
        let (slots, idle) = (slots_of(&page.starts), self.moments.passed(page.slept));
        inner.wake(key);
        let (Some(runs), Some(page)) = (&mut inner.runs, inner.pages.get_mut(key)) else {
            return;
        };
        page.number = Some(number);
        let any = runs.take(number, |other| other != set);
        runs.note(number, key, false);
        if let Some(run) = runs.all.get_mut(&number) {
            run.pages.insert(*key);
            if any || !self.moments.passed(run.left) {
                run.left = self.moments.next();
            }
            // Somebody may be in the run who has not found the page, or in the page since before it slept.
            page.came = run.left.max(page.slept);
            if !self.moments.passed(page.came) {
                inner.retired.push_back((page.came, Retired::Came(*key)));
            }
        }
        for slot in slots {
            inner.placed.renumber(slot, number);
            if idle {
                inner.free_gates(level, slot);
            }
        }
    }

    /// Some pages of a run leave it together, for one of their own: somebody has the others beside other pages. Whoever has
    /// the mark has found all, so it has both from now on, and nobody has to let go.
    fn split(&self, inner: &mut Inner, number: u32, pages: &[Key]) {
        let Some(runs) = &mut inner.runs else {
            return;
        };
        let its = runs.all.get(&number);
        let Some((whose, held, left)) = its.map(|run| (run.whose, run.held.clone(), run.left))
        else {
            return;
        };
        let Some(new) = runs.make(whose) else {
            // Then they are for whoever finds them anew.
            for &key in pages {
                self.put_to_sleep(inner, key);
            }
            return;
        };
        runs.split += 1;
        for &set in &held {
            runs.mark(new, set);
        }
        if let Some(run) = runs.all.get_mut(&new) {
            run.pages.extend(pages);
            run.left = left;
        }
        if let Some(run) = runs.all.get_mut(&number) {
            run.pages.retain(|key| !pages.contains(key));
        }
        for key in pages {
            inner.renumber(key, number, new);
        }
    }

    /// Addresses mean something else now (`tlbi`), for all vCPUs, in these spaces and for all that is global, or in every
    /// one: whoever wants to go to the code there has to find it by a walk again. Whatever leads there stays.
    pub fn unmark(
        &self,
        spaces: Option<&RangeInclusive<SpaceId>>,
        va: RangeInclusive<u64>,
    ) -> Moment {
        let mut inner = self.inner.lock();
        if inner.runs.is_none() {
            drop(inner);
            return self.drop_mapping(va);
        }
        let inner = &mut *inner;
        // Or this list grows: nothing else asks for it while code only comes.
        self.reclaim(inner);
        let mut last = inner.last_retired(&Dropped::Mapping(va.clone()));
        let Some(runs) = &mut inner.runs else {
            return last;
        };
        for key in inner.places.at(&va).chain(inner.places.within_wide(&va)) {
            let Some(page) = inner.pages.get(&key) else {
                continue;
            };
            let Some(number) = page.number else {
                continue;
            };
            let is_global = page.global;
            let any = runs.take(number, |(_, space)| {
                let is_named = spaces.is_none_or(|spaces| spaces.contains(&space));
                is_named || is_global || space.is_always()
            });
            runs.note(number, &key, true);
            runs.unmarked += u64::from(any);
            if let Some(run) = runs.all.get_mut(&number) {
                if any {
                    run.left = self.moments.next();
                }
                // Who lost it before may still be there, and has not been quiet since.
                last = last.max(run.left);
            }
        }
        last
    }

    /// Without marks nobody knows who has found what: the pages are for whoever finds them again.
    fn drop_mapping(&self, va: RangeInclusive<u64>) -> Moment {
        let at = (va.start() & !(PAGE - 1), *va.end());
        self.drop_pages(&Dropped::Mapping(va), |inner, after| {
            inner.places.next(at, after)
        })
    }

    /// These spaces mean something else now, or a part of them: for all vCPUs, or for one that has done a `TLBI` for itself
    /// alone, or gone to other tables. It finds each page of code there again by a walk before it enters it.
    pub fn forget(
        &self,
        cpu: Option<usize>,
        spaces: RangeInclusive<SpaceId>,
        va: RangeInclusive<u64>,
    ) -> Moment {
        let mut inner = self.inner.lock();
        if inner.runs.is_none() {
            drop(inner);
            return self.drop_mapping(va);
        }
        // Runs are looked at as a whole, which are as large as most of the larger mappings.
        let va = inner.places.widened(va);
        let runs = inner.runs.as_mut();
        let gone = runs.and_then(|runs| runs.forget(cpu, &spaces, &va, || self.moments.next()));
        gone.unwrap_or(Moment::PAST)
    }
}

/// A page of code, and by which mapping a vCPU's own tables lead there, if they do.
#[derive(Clone, Copy, Debug)]
pub struct Asked {
    pub key: Key,
    pub found: Option<Mapping>,
}

/// What a `TLBI` may name to have a page of code found again: any address of the mapping, and any ASID if it is global.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub global: bool,
    /// `1 << bits` bytes, at a multiple of that.
    pub bits: u32,
}

impl Mapping {
    /// A page of one ASID.
    pub const PAGE: Mapping = Mapping {
        global: false,
        bits: PAGE.ilog2(),
    };
}

/// Walks to some pages.
fn walked(
    (pages, places): (&mut BTreeMap<Key, Page>, &mut Places),
    look: &mut dyn FnMut(&mut [Asked]),
    keys: &[Key],
) -> Vec<Asked> {
    let asked = |&key| Asked { key, found: None };
    let mut asked: Vec<Asked> = keys.iter().map(asked).collect();
    if !asked.is_empty() {
        look(&mut asked);
    }
    for Asked { key, found } in &asked {
        // Before anybody gets a mark for it: a `TLBI` that names another address or another ASID may be for it too.
        if let (Some(mapping), Some(page)) = (found, pages.get_mut(key)) {
            places.found_by(key, page, *mapping);
        }
    }
    asked
}

/// Those of some pages that a vCPU's tables don't lead to, or not by global mappings if it is to be these.
fn astray(
    all: (&mut BTreeMap<Key, Page>, &mut Places),
    look: &mut dyn FnMut(&mut [Asked]),
    keys: &[Key],
    is_common: bool,
) -> Vec<Key> {
    let stands = |mapping: Mapping| mapping.global || !is_common;
    let asked = walked(all, look, keys).into_iter();
    let wrong = asked.filter(|asked| !asked.found.is_some_and(stands));
    wrong.map(|asked| asked.key).collect()
}

impl Inner {
    /// The run that a page comes to: one that the set has the mark of, or whose every page is its own as well, or a new one.
    /// `None`: there is no number.
    fn run_for(
        &mut self,
        set: Set,
        key: &Key,
        is_common: bool,
        look: &mut dyn FnMut(&mut [Asked]),
    ) -> Option<u32> {
        let runs = self.runs.as_mut()?;
        let whose = (key.ctx, part(key.va_page), is_common);
        let numbers = runs.at.get(&whose).cloned().unwrap_or_default();
        let found = runs.vcpus[set.0].sets.get(&set.1);
        let has =
            |number: &&u32| found.is_some_and(|runs| runs.get(number).is_some_and(|run| run.has));
        if let Some(&number) = numbers.iter().find(has) {
            return Some(number);
        }
        for &number in numbers.iter().rev().take(LOOKED_AT) {
            let (unread, why) = runs.unread(number, set);
            // One will do to say no.
            let (first, others) = unread.split_at(unread.len().min(1));
            let mut stands = |keys: &[Key]| {
                runs.asks[why].1 += keys.len() as u64;
                let all = (&mut self.pages, &mut self.places);
                astray(all, look, keys, is_common).is_empty()
            };
            if stands(first) && stands(others) {
                runs.asks[why].0 += 1;
                return Some(number);
            }
        }
        runs.asks[0].0 += 1;
        runs.make(whose)
    }

    /// A page of a run, `from`, is another's now, `to`. Links between the two runs ask, and so does all that leads there from
    /// elsewhere.
    fn renumber(&mut self, key: &Key, from: u32, to: u32) {
        let level = level(key.ctx);
        let Some(page) = self.pages.get_mut(key) else {
            return;
        };
        page.number = Some(to);
        let starts = page.starts.clone();
        // While it is known where the gates are.
        self.clear_entries(key, &starts);
        for &slot in &slots_of(&starts) {
            // Whoever finds it by an old entry has either mark, or none.
            self.placed.renumber(slot, to);
            self.cut_across(level, slot, from);
        }
        if let Some(page) = self.pages.get_mut(key) {
            for start in &mut page.starts {
                *start = start.without_gate(&self.code[level].area);
            }
        }
    }

    /// Cuts the links of a unit whose run is another now: all that go to a gate of it, and those that go straight between it
    /// and its old run, `from`.
    fn cut_across(&mut self, level: usize, slot: u32, from: u32) {
        let its = self.placed.of(slot);
        let (key, number) = (its.key, its.run());
        let mut cut = Vec::new();
        let mut linked = self.slots[slot].linked_here;
        while linked != NONE {
            if let Some((_, other, pc)) = self.placed.exit(linked) {
                let is_straight = self.is_straight(level, linked, slot, pc);
                let stays = other.key == key || is_straight && other.run() == number;
                if !stays {
                    cut.push(linked);
                }
            }
            linked = self.exits[linked].after;
        }
        let mut own = self.slots[slot].exits;
        while own != NONE {
            let to = self.exits[own].to;
            if to != NONE && self.placed.of(to).run() == Some(from) {
                cut.push(own);
            }
            own = self.exits[own].next;
        }
        for exit in cut {
            self.ask_again(level, exit);
        }
    }

    /// Whether an exit goes to the code of a unit at `pc`, and not to its gate.
    fn is_straight(&self, level: usize, exit: u32, slot: u32, pc: u64) -> bool {
        let at = self.exits[exit].displacement;
        let area = &self.code[level].area;
        let start = self.start_of(slot, pc);
        let to = start.and_then(|start| displacement(area.run(at), self.host_of(level, start)));
        to == Some(area.load(at))
    }

    /// Cuts one link.
    pub(crate) fn ask_again(&mut self, level: usize, exit: u32) {
        let record = &self.exits[exit];
        let (at, stub) = (record.displacement, record.stub);
        self.unlink(exit);
        // Both are in one area, less than 2 GiB long.
        self.code[level].area.store(at, stub.wrapping_sub(at + 4));
    }

    /// Gives back a unit's gates, that nobody can be at.
    pub(crate) fn free_gates(&mut self, level: usize, slot: u32) {
        let blocks: Vec<u32> = self.blocks(level, slot).collect();
        self.slots[slot].gates = NONE;
        for block in blocks {
            self.code[level].extents.give(block, Block::LEN);
        }
    }
}
