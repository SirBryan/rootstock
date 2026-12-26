//! What the TLBs of ARM CPUs may hold.
//!
//! A CPU may walk its tables at any time for any address, keep what it finds for as long as it likes, and keep the
//! entry that leads to a table apart from that table's own entries. So each CPU's TLB here holds all that it could: every
//! translation that its tables have had since they were last taken out. A `TLBI` takes out at its `DSB` what only
//! an older walk can have found, as a walk may be on its way while the `TLBI` is. And until its writer's next `DSB`, a
//! walk may miss what was written to a table, as may a fetch what was written to code.
//!
//! In one thing more is allowed here than an ARM CPU does: what an entry said may still be found by a CPU that never
//! had it, until some CPU has done a `TLBI` for it. A kernel can't tell: before that `TLBI`, others may have the old one.
use std::collections::{BTreeMap, BTreeSet};
use std::vec::Vec;

/// The first tables here have as many entries, each for a table of the last level, which has as many for pages.
pub(crate) const PARTS: u64 = 2;
pub(crate) const PAGES: u64 = 4;
pub(crate) const PAGE: u64 = 1 << 14;
/// What a table of the last level is for.
pub(crate) const PART: u64 = 1 << 25;

const VALID: u64 = 3;
const NOT_GLOBAL: u64 = 1 << 11;

/// An entry for a page that EL0 may read and run.
pub(crate) const fn page(frame: u64, global: bool) -> u64 {
    let of = if global { 0 } else { NOT_GLOBAL };
    frame | 1 << 10 | of | 3 << 6 | VALID
}

/// An entry that leads to a table.
pub(crate) const fn table(at: u64) -> u64 {
    at | VALID
}

const fn leads_to(entry: u64) -> Option<u64> {
    if entry & VALID == VALID {
        Some(entry & 0xffff_ffff_c000)
    } else {
        None
    }
}

/// What a `TLBI` is for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Drop {
    All,
    Asid(u16),
    /// The page at `va`, for an ASID and what is global, or for all. If it is for the last level alone, the entry that leads to
    /// its table stays.
    Page {
        va: u64,
        asid: Option<u16>,
        last: bool,
    },
    /// The code in a frame: `IC IVAU`, and not a `TLBI`.
    Code(u64),
}

impl Drop {
    /// Whether it takes out the entry of this ASID that leads to a table for `part`.
    fn table(self, of: u16, part: u64) -> bool {
        match self {
            Drop::All => true,
            Drop::Code(_) => false,
            Drop::Asid(asid) => asid == of,
            Drop::Page { va, asid, last } => {
                !last && va / PART == part && asid.is_none_or(|asid| asid == of)
            }
        }
    }

    /// Whether it takes out the page at `at`, global if it is no ASID's.
    fn page(self, of: Option<u16>, at: u64) -> bool {
        match self {
            Drop::All => true,
            Drop::Code(_) => false,
            Drop::Asid(asid) => of == Some(asid),
            Drop::Page { va, asid, .. } => {
                va == at && (of.is_none() || asid.is_none() || asid == of)
            }
        }
    }
}

impl Drop {
    fn code(self, of: u64) -> bool {
        matches!(self, Drop::Code(frame) if frame == of)
    }
}

#[derive(Clone, Default)]
struct Tlb {
    /// (ASID, part, table).
    tables: BTreeSet<(u16, u64, u64)>,
    /// (ASID, or none if it is global, address, frame).
    pages: BTreeSet<(Option<u16>, u64, u64)>,
    /// What the instruction caches may hold: (frame, how often its code was written).
    codes: BTreeSet<(u64, u16)>,
}

impl Tlb {
    /// What is left of it once this is done, whatever was found before.
    fn without(&self, drop: Drop) -> Tlb {
        let tables = self.tables.iter().copied();
        let pages = self.pages.iter().copied();
        let codes = self.codes.iter().copied();
        Tlb {
            tables: tables
                .filter(|&(of, part, _)| !drop.table(of, part))
                .collect(),
            pages: pages.filter(|&(of, at, _)| !drop.page(of, at)).collect(),
            codes: codes.filter(|&(frame, _)| !drop.code(frame)).collect(),
        }
    }

    fn keep_what_is_in(&mut self, other: &Tlb) {
        self.tables.retain(|entry| other.tables.contains(entry));
        self.pages.retain(|entry| other.pages.contains(entry));
        self.codes.retain(|entry| other.codes.contains(entry));
    }

    /// All walks that a CPU with these tables could do now.
    fn walk(&mut self, words: &Words, (asid, root): Program, gone: &[u64]) {
        for part in 0..PARTS {
            let tables = words.all(root + part * 8, gone).filter_map(leads_to);
            self.tables.extend(tables.map(|table| (asid, part, table)));
        }
        let own = self.tables.range((asid, 0, 0)..=(asid, u64::MAX, u64::MAX));
        for &(_, part, table) in own {
            for n in 0..PAGES {
                for entry in words.all(table + n * 8, gone) {
                    let of = (entry & NOT_GLOBAL != 0).then_some(asid);
                    let at = part * PART + n * PAGE;
                    let frame = leads_to(entry).map(|frame| (of, at, frame));
                    self.pages.extend(frame);
                }
            }
        }
    }
}

/// An ASID and the first table of the low half.
pub(crate) type Program = (u16, u64);

struct Pending {
    by: usize,
    /// For each CPU that it is for, what its TLB may hold once this is done.
    then: Vec<Option<Tlb>>,
    /// The numbers of what it takes from [`Words::before`].
    gone: Vec<u64>,
}

/// What an entry said before it was written.
struct Before {
    /// Which of all such it is.
    number: u64,
    at: u64,
    entry: u64,
    /// The CPU that wrote it and has done no `DSB` since.
    by: Option<usize>,
    /// In a program's first table: which entry it is.
    part: Option<u64>,
    /// For which ASIDs, and through which entry of the first table, a CPU could find it when it was written, if nobody
    /// has done a `TLBI` for it since.
    asids: BTreeSet<(u16, u64)>,
}

impl Before {
    /// Whether a `TLBI` is for it, at all addresses where it could be found.
    fn is_for(&self, drop: Drop) -> bool {
        if let Some(part) = self.part {
            return self.asids.iter().all(|&(asid, _)| drop.table(asid, part));
        }
        let is_global = self.entry & NOT_GLOBAL == 0;
        let only = |asid| self.asids.iter().all(|&(its, _)| its == asid);
        let is_there = |va| self.asids.iter().all(|&(_, part)| part == va / PART);
        match drop {
            Drop::All => true,
            Drop::Asid(asid) => !is_global && only(asid),
            Drop::Page { va, asid, .. } => {
                va / PAGE % PAGES == self.at / 8 % PAGES
                    && is_there(va)
                    && asid.is_none_or(|asid| is_global || only(asid))
            }
            Drop::Code(_) => false,
        }
    }
}

/// The tables in memory.
struct Words {
    now: BTreeMap<u64, u64>,
    before: Vec<Before>,
    /// So many entries were written.
    written: u64,
}

impl Words {
    /// What a walk may read there, but for these of what was there before.
    fn all(&self, at: u64, gone: &[u64]) -> impl Iterator<Item = u64> {
        let before = self.before.iter();
        let before = before.filter(move |old| old.at == at && !gone.contains(&old.number));
        let now = self.now.get(&at).copied();
        now.into_iter().chain(before.map(|old| old.entry))
    }
}

/// The CPUs, and what is in memory.
pub(crate) struct Cpus {
    words: Words,
    /// For each frame whose code was written, how often.
    codes: BTreeMap<u64, u16>,
    /// What was there before a CPU wrote to it, until that one's `DSB`: (CPU, frame, how often it was written).
    codes_before: Vec<(usize, u64, u16)>,
    now: Vec<Program>,
    /// All that ever were.
    programs: BTreeSet<Program>,
    tlbs: Vec<Tlb>,
    pending: Vec<Pending>,
}

impl Cpus {
    pub(crate) fn new(words: BTreeMap<u64, u64>, now: &[Program]) -> Cpus {
        let mut cpus = Cpus {
            words: Words {
                now: words,
                before: Vec::new(),
                written: 0,
            },
            codes: BTreeMap::new(),
            codes_before: Vec::new(),
            now: now.to_vec(),
            programs: now.iter().copied().collect(),
            tlbs: vec![Tlb::default(); now.len()],
            pending: Vec::new(),
        };
        cpus.walk();
        cpus
    }

    pub(crate) fn read(&self, at: u64) -> u64 {
        self.words.now.get(&at).copied().unwrap_or(0)
    }

    pub(crate) fn write(&mut self, by: usize, at: u64, entry: u64) {
        let before = self.words.now.insert(at, entry).unwrap_or(0);
        self.words.written += 1;
        let table = at & !(PAGE - 1);
        let its = self.programs.iter().filter(|program| program.1 == table);
        let its: BTreeSet<u16> = its.map(|program| program.0).collect();
        let part = (!its.is_empty()).then_some(at / 8 % PAGES);
        let found = self.tlbs.iter().flat_map(|tlb| &tlb.tables);
        let found = found.filter(|&&(asid, of, to)| match part {
            Some(part) => its.contains(&asid) && of == part && leads_to(before) == Some(to),
            None => to == table,
        });
        let asids = found.map(|&(asid, of, _)| (asid, of)).collect();
        self.words.before.push(Before {
            number: self.words.written,
            at,
            entry: before,
            by: Some(by),
            part,
            asids,
        });
        self.walk();
    }

    pub(crate) fn code(&self, frame: u64) -> u16 {
        self.codes.get(&frame).copied().unwrap_or(0)
    }

    pub(crate) fn write_code(&mut self, by: usize, frame: u64) {
        let now = self.code(frame);
        self.codes_before.push((by, frame, now));
        // What the caches may have had until now, they may still have.
        for tlb in self.all() {
            tlb.codes.insert((frame, now));
        }
        self.codes.insert(frame, now + 1);
        for tlb in self.all() {
            tlb.codes.insert((frame, now + 1));
        }
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Tlb> {
        let pending = self
            .pending
            .iter_mut()
            .flat_map(|pending| pending.then.iter_mut().flatten());
        self.tlbs.iter_mut().chain(pending)
    }

    pub(crate) fn program(&mut self, cpu: usize, program: Program) {
        self.now[cpu] = program;
        self.programs.insert(program);
        self.walk();
    }

    /// Everything that any CPU could find now.
    fn walk(&mut self) {
        for (cpu, &now) in self.now.iter().enumerate() {
            self.tlbs[cpu].walk(&self.words, now, &[]);
            for pending in &mut self.pending {
                if let Some(then) = &mut pending.then[cpu] {
                    then.walk(&self.words, now, &pending.gone);
                }
            }
        }
    }

    /// A `TLBI`, for `all` CPUs or this one.
    pub(crate) fn tlbi(&mut self, by: usize, drop: Drop, all: bool) {
        let tlbs = self.tlbs.iter().enumerate();
        let then = tlbs
            .map(|(cpu, tlb)| (all || cpu == by).then(|| tlb.without(drop)))
            .collect();
        let gone = self.words.before.iter();
        let gone = gone.filter(|old| old.by.is_none() && old.is_for(drop));
        let gone = gone.map(|old| old.number).collect();
        self.pending.push(Pending { by, then, gone });
        if let Drop::Code(frame) = drop {
            let before = self.codes_before.iter().filter(|old| old.1 == frame);
            let mut may: Vec<_> = before.map(|old| (frame, old.2)).collect();
            may.push((frame, self.code(frame)));
            for tlb in self.all() {
                tlb.codes.extend(&may);
            }
        }
        self.walk();
    }

    /// A `DSB`: what this CPU wrote is there for all, and its `TLBI`s are done.
    pub(crate) fn done(&mut self, by: usize) {
        for old in &mut self.words.before {
            old.by = old.by.filter(|&writer| writer != by);
        }
        self.codes_before.retain(|old| old.0 != by);
        for done in self
            .pending
            .extract_if(.., |pending| pending.by == by)
            .collect::<Vec<_>>()
        {
            for old in &mut self.words.before {
                if done.gone.contains(&old.number) {
                    old.asids.clear();
                }
            }
            for (cpu, then) in done.then.iter().enumerate() {
                let Some(then) = then else { continue };
                self.tlbs[cpu].keep_what_is_in(then);
                for pending in &mut self.pending {
                    if let Some(other) = &mut pending.then[cpu] {
                        other.keep_what_is_in(then);
                    }
                }
            }
        }
        let words = &mut self.words;
        words
            .before
            .retain(|old| old.by.is_some() || !old.asids.is_empty());
    }

    /// Whether this CPU could run what `frame` holds, or held when it was `code`, at an address of the page `at`.
    pub(crate) fn may_run(&self, cpu: usize, at: u64, (frame, code): (u64, u16)) -> bool {
        let (tlb, of) = (&self.tlbs[cpu], [None, Some(self.now[cpu].0)]);
        // Of a frame that was never written nothing is noted.
        let is_code = self.code(frame) == code || tlb.codes.contains(&(frame, code));
        is_code && of.iter().any(|&of| tlb.pages.contains(&(of, at, frame)))
    }

    /// The frames that it could.
    pub(crate) fn frames(&self, cpu: usize, at: u64) -> Vec<u64> {
        let asid = self.now[cpu].0;
        let pages = self.tlbs[cpu].pages.iter();
        let these = pages.filter(|&&(of, va, _)| va == at && of.is_none_or(|of| of == asid));
        these.map(|&(_, _, frame)| frame).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: u64 = 0x10_0000;
    const TABLE: u64 = 0x20_0000;
    const OLD: u64 = 0x100_0000;
    const NEW: u64 = 0x200_0000;

    fn cpus(global: bool) -> Cpus {
        let words = [(ROOT, table(TABLE)), (TABLE, page(OLD, global))];
        Cpus::new(words.into(), &[(1, ROOT), (1, ROOT)])
    }

    #[test]
    fn an_old_page_goes_at_the_dsb_on_the_cpus_that_the_tlbi_is_for() {
        for all in [false, true] {
            let mut cpus = cpus(false);
            cpus.write(0, TABLE, page(NEW, false));
            cpus.done(0);
            assert_eq!(cpus.frames(1, 0), [OLD, NEW]);
            cpus.tlbi(0, Drop::Asid(1), all);
            assert_eq!(cpus.frames(0, 0), [OLD, NEW]);
            cpus.done(1);
            assert_eq!(cpus.frames(0, 0), [OLD, NEW], "another one's DSB");
            cpus.done(0);
            assert_eq!(cpus.frames(0, 0), [NEW]);
            assert_eq!(cpus.may_run(1, 0, (OLD, 0)), !all);
        }
    }

    #[test]
    fn what_is_global_is_no_asids_and_outlives_a_switch() {
        let mut cpus = cpus(true);
        cpus.program(0, (2, ROOT + 8));
        assert_eq!(cpus.frames(0, 0), [OLD]);
        cpus.tlbi(0, Drop::Asid(1), true);
        cpus.done(0);
        assert_eq!(cpus.frames(0, 0), [OLD]);
        let va = 0;
        cpus.tlbi(
            0,
            Drop::Page {
                va,
                asid: Some(7),
                last: true,
            },
            true,
        );
        cpus.done(0);
        assert_eq!(cpus.frames(0, 0), []);
        assert_eq!(cpus.frames(1, 0), [OLD], "its tables still have it");
    }

    #[test]
    fn a_table_is_used_until_its_own_entry_goes() {
        let mut cpus = cpus(true);
        cpus.write(0, ROOT, 0);
        cpus.done(0);
        let drop = |last| Drop::Page {
            va: 0,
            asid: None,
            last,
        };
        cpus.tlbi(0, drop(true), true);
        cpus.done(0);
        cpus.write(0, TABLE, page(NEW, true));
        cpus.done(0);
        assert!(cpus.may_run(0, 0, (NEW, 0)), "through the old table");
        cpus.tlbi(0, drop(false), true);
        cpus.done(0);
        cpus.write(0, TABLE, page(OLD, true));
        cpus.done(0);
        assert_eq!(cpus.frames(0, 0), []);
    }

    #[test]
    fn old_code_goes_at_the_dsb_after_ic() {
        let mut cpus = cpus(true);
        for (code, both) in [(1, true), (2, false)] {
            cpus.write_code(0, OLD);
            cpus.done(0);
            assert!(
                [code - 1, code]
                    .iter()
                    .all(|&code| cpus.may_run(1, 0, (OLD, code)))
            );
            cpus.tlbi(0, Drop::Code(OLD), true);
            cpus.done(usize::from(both));
            assert_eq!(cpus.may_run(1, 0, (OLD, code - 1)), both);
        }
    }
}
