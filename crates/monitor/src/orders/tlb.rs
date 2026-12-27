//! What the TLBs of ARM CPUs may hold.
//!
//! A CPU may walk its tables at any time for any address, keep what it finds for as long as it likes, and keep the
//! entry that leads to a table apart from that table's own entries. So each CPU's TLB here holds all that it could: every
//! translation that its tables have had since they were last taken out. A `TLBI` takes out at its `DSB` what only
//! an older walk can have found, as a walk may be on its way while the `TLBI` is. And until its writer's next `DSB`, a
//! walk may miss what was written to a table, as may a fetch what was written to code.
//!
//! That is all a CPU is given: what another one's TLB has of its program, or of what is global, is not for it.
use std::collections::{BTreeMap, BTreeSet};
use std::vec::Vec;

/// The first tables here have as many entries, each for a table of the last level, which has as many for pages.
pub(crate) const PARTS: u64 = 2;
pub(crate) const PAGES: u64 = 4;
pub(crate) const PAGE: u64 = 1 << 14;
/// What a table of the last level is for.
pub(crate) const PART: u64 = 1 << 25;

/// The kernel's part of the high half, and the table for it, which is that of all programs.
pub(crate) const KERNEL: u64 = 0xffff_fff0_0000_0000;
pub(crate) const KERNEL_ROOT: u64 = 0x7200_0000;

const VALID: u64 = 3;
const BLOCK: u64 = 1;
const USED: u64 = 1 << 10;
const NOT_GLOBAL: u64 = 1 << 11;
/// The 128 entries around this one lead to memory in a row, so a TLB may have one entry for all.
const IN_A_ROW: u64 = 1 << 52;
/// What such entries are for together.
pub(crate) const ROW: u64 = 128 * PAGE;

/// An entry for a page that EL0 may read and run.
pub(crate) const fn page(frame: u64, global: bool) -> u64 {
    let of = if global { 0 } else { NOT_GLOBAL };
    frame | USED | of | 3 << 6 | VALID
}

/// The entry with its access flag clear, as a kernel has it to hear of the next access: that faults, and no TLB keeps it.
pub(crate) const fn unused(page: u64) -> u64 {
    page & !USED
}

/// An entry that leads to a table.
pub(crate) const fn table(at: u64) -> u64 {
    at | VALID
}

/// An entry of a first table that is for all its pages at once.
pub(crate) const fn block(frame: u64, global: bool) -> u64 {
    page(frame, global) & !VALID | BLOCK
}

/// The same for one of many pages in a row, the first of which is a multiple of [`ROW`] here and there.
pub(crate) const fn page_of_row(frame: u64, global: bool) -> u64 {
    page(frame, global) | IN_A_ROW
}

const fn leads_to(entry: u64) -> Option<u64> {
    if entry & VALID == VALID {
        Some(entry & 0xffff_ffff_c000)
    } else {
        None
    }
}

const fn is_block(entry: u64) -> bool {
    entry & VALID == BLOCK
}

/// A page or a block, as a TLB has it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Mapping {
    /// An ASID, or none if it is global.
    of: Option<u16>,
    at: u64,
    frame: u64,
    len: u64,
}

impl Mapping {
    /// What an entry says, for `len` bytes at `at` and this ASID.
    fn new(entry: u64, asid: u16, (at, len): (u64, u64)) -> Mapping {
        Mapping {
            of: (entry & NOT_GLOBAL != 0).then_some(asid),
            at,
            frame: entry & 0xffff_ffff_c000,
            len,
        }
    }

    /// The frame that a program with this ASID finds at an address of the page `at`.
    fn find(&self, asid: u16, at: u64) -> Option<u64> {
        let is_its = self.of.is_none_or(|of| of == asid) && at / self.len == self.at / self.len;
        is_its.then(|| self.frame + at % self.len)
    }
}

/// What a `TLBI` is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// So many pages from `va` on, for the last level alone: `TLBI RVALE1IS` and its kin.
    Pages {
        va: u64,
        count: u64,
        asid: Option<u16>,
    },
    /// The code in a frame: `IC IVAU`, and not a `TLBI`. EL1's goes by the page.
    Code(u64),
    /// The same, of EL0, which goes by the line.
    Line(u64),
}

impl Drop {
    /// Whether it takes out the entry of this ASID that leads to a table for `part`.
    fn table(self, of: u16, part: u64) -> bool {
        match self {
            Drop::All => true,
            Drop::Code(_) | Drop::Line(_) | Drop::Pages { .. } => false,
            Drop::Asid(asid) => asid == of,
            Drop::Page { va, asid, last } => {
                !last && va / PART == part && asid.is_none_or(|asid| asid == of)
            }
        }
    }

    /// Whether it takes out this page or, by any address of it, this block.
    fn mapping(self, Mapping { of, at, len, .. }: &Mapping) -> bool {
        match self {
            Drop::All => true,
            Drop::Code(_) | Drop::Line(_) => false,
            Drop::Asid(asid) => *of == Some(asid),
            Drop::Page { va, asid, .. } => {
                va / len == at / len && (of.is_none() || asid.is_none() || asid == *of)
            }
            Drop::Pages { va, count, asid } => {
                let first = at / len * len;
                let is_there = va < first + len && first < va + count * PAGE;
                is_there && (of.is_none() || asid.is_none() || asid == *of)
            }
        }
    }
}

impl Drop {
    fn code(self, of: u64) -> bool {
        matches!(self, Drop::Code(frame) | Drop::Line(frame) if frame == of)
    }
}

#[derive(Clone, Default)]
struct Tlb {
    /// (ASID, part, table).
    tables: BTreeSet<(u16, u64, u64)>,
    pages: BTreeSet<Mapping>,
    /// What the instruction caches may hold: (frame, how often its code was written).
    codes: BTreeSet<(u64, u16)>,
}

impl Tlb {
    /// What is left of it once this is done, whatever was found before.
    fn without(&self, drop: Drop) -> Tlb {
        let tables = self.tables.iter().copied();
        let pages = self.pages.iter().filter(|page| !drop.mapping(page));
        let codes = self.codes.iter().copied();
        Tlb {
            tables: tables
                .filter(|&(of, part, _)| !drop.table(of, part))
                .collect(),
            pages: pages.copied().collect(),
            codes: codes.filter(|&(frame, _)| !drop.code(frame)).collect(),
        }
    }

    fn keep_what_is_in(&mut self, other: &Tlb) {
        self.tables.retain(|entry| other.tables.contains(entry));
        self.pages.retain(|entry| other.pages.contains(entry));
        self.codes.retain(|entry| other.codes.contains(entry));
    }

    /// All walks that a CPU with these tables could do now.
    fn walk(&mut self, words: &Words, (asid, root): Program) {
        let low = (0..PARTS).map(|part| (part, root + part * 8));
        let high = (0..PARTS).map(|part| (KERNEL / PART + part, KERNEL_ROOT + part * 8));
        for (part, first) in low.chain(high) {
            for entry in words.all(first) {
                let table = leads_to(entry).map(|table| (asid, part, table));
                self.tables.extend(table);
                if is_block(entry) && entry & USED != 0 {
                    let block = Mapping::new(entry, asid, (part * PART, PART));
                    self.pages.insert(block);
                }
            }
        }
        let own = self.tables.range((asid, 0, 0)..=(asid, u64::MAX, u64::MAX));
        for &(_, part, table) in own {
            for n in 0..PAGES {
                let at = part * PART + n * PAGE;
                let entries = words.all(table + n * 8);
                let is_page = |entry: &u64| leads_to(*entry).is_some() && entry & USED != 0;
                let pages = entries.filter(is_page);
                self.pages.extend(pages.map(|entry| {
                    if entry & IN_A_ROW == 0 {
                        return Mapping::new(entry, asid, (at, PAGE));
                    }
                    let mut row = Mapping::new(entry, asid, (at / ROW * ROW, ROW));
                    row.frame = row.frame / ROW * ROW;
                    row
                }));
            }
        }
    }
}

/// An ASID and the first table of the low half.
pub(crate) type Program = (u16, u64);

/// No program, but the MMU off: every address is that of its frame.
pub(crate) const OFF: Program = (0, 0x900_0000);

struct Pending {
    by: usize,
    /// What each CPU's TLB may hold once this is done, if it is for that one.
    then: Vec<Option<Tlb>>,
}

/// The tables in memory.
struct Words {
    now: BTreeMap<u64, u64>,
    /// What an entry said before a CPU wrote it, until that one's `DSB`: (CPU, where, what).
    before: Vec<(usize, u64, u64)>,
}

impl Words {
    /// What a walk may read there.
    fn all(&self, at: u64) -> impl Iterator<Item = u64> {
        let before = self.before.iter().filter(move |old| old.1 == at);
        let now = self.now.get(&at).copied();
        now.into_iter().chain(before.map(|old| old.2))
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
    /// Each CPU's.
    tlbs: Vec<Tlb>,
    pending: Vec<Pending>,
}

impl Cpus {
    pub(crate) fn new(words: BTreeMap<u64, u64>, now: &[Program]) -> Cpus {
        let mut cpus = Cpus {
            words: Words {
                now: words,
                before: Vec::new(),
            },
            codes: BTreeMap::new(),
            codes_before: Vec::new(),
            now: now.to_vec(),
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
        self.words.before.push((by, at, before));
        self.walk();
    }

    pub(crate) fn code(&self, frame: u64) -> u16 {
        self.codes.get(&frame).copied().unwrap_or(0)
    }

    pub(crate) fn write_code(&mut self, by: usize, frame: u64) {
        let now = self.code(frame);
        self.codes_before.push((by, frame, now));
        // What the caches may have had until now, they may still have.
        for (_, tlb) in self.all() {
            tlb.codes.insert((frame, now));
        }
        self.codes.insert(frame, now + 1);
        for (_, tlb) in self.all() {
            tlb.codes.insert((frame, now + 1));
        }
    }

    /// Each CPU's TLB, and what is left of it after each `TLBI` that is not done: the CPU, and those.
    fn all(&mut self) -> impl Iterator<Item = (usize, &mut Tlb)> {
        let pending = self.pending.iter_mut();
        let then = pending.flat_map(|pending| pending.then.iter_mut().enumerate());
        let then = then.filter_map(|(cpu, tlb)| Some((cpu, tlb.as_mut()?)));
        self.tlbs.iter_mut().enumerate().chain(then)
    }

    pub(crate) fn program(&mut self, cpu: usize, program: Program) {
        self.now[cpu] = program;
        self.walk();
    }

    /// Everything that any CPU could find now.
    fn walk(&mut self) {
        let pending = self.pending.iter_mut();
        let then = pending.flat_map(|pending| pending.then.iter_mut().enumerate());
        let then = then.filter_map(|(cpu, tlb)| Some((cpu, tlb.as_mut()?)));
        for (cpu, tlb) in self.tlbs.iter_mut().enumerate().chain(then) {
            tlb.walk(&self.words, self.now[cpu]);
        }
    }

    /// A `TLBI`, for `all` CPUs or this one.
    pub(crate) fn tlbi(&mut self, by: usize, drop: Drop, all: bool) {
        let each = self.tlbs.iter().enumerate();
        let then = each.map(|(cpu, tlb)| (all || cpu == by).then(|| tlb.without(drop)));
        let then = then.collect();
        self.pending.push(Pending { by, then });
        if let Drop::Code(frame) | Drop::Line(frame) = drop {
            let before = self.codes_before.iter().filter(|old| old.1 == frame);
            let mut may: Vec<_> = before.map(|old| (frame, old.2)).collect();
            may.push((frame, self.code(frame)));
            for (_, tlb) in self.all() {
                tlb.codes.extend(&may);
            }
        }
        self.walk();
    }

    /// A `DSB`: what this CPU wrote is there for all, and its `TLBI`s are done.
    pub(crate) fn done(&mut self, by: usize) {
        self.words.before.retain(|old| old.0 != by);
        self.codes_before.retain(|old| old.0 != by);
        for done in self
            .pending
            .extract_if(.., |pending| pending.by == by)
            .collect::<Vec<_>>()
        {
            for (cpu, tlb) in self.all() {
                if let Some(then) = &done.then[cpu] {
                    tlb.keep_what_is_in(then);
                }
            }
        }
    }

    /// Whether this CPU could run what `frame` holds, or held when it was `code`, at an address of the page `at`.
    pub(crate) fn may_run(&self, cpu: usize, at: u64, (frame, code): (u64, u16)) -> bool {
        // Of a frame that was never written nothing is noted.
        let is_code = self.code(frame) == code || self.tlbs[cpu].codes.contains(&(frame, code));
        is_code && self.frames(cpu, at).contains(&frame)
    }

    /// The frames that this CPU's own TLB could have at an address of the page `at`, each with what its code may be: how
    /// often it was written.
    pub(crate) fn finds(&self, cpu: usize, at: u64) -> Vec<(u64, u16)> {
        let (asid, own) = (self.now[cpu].0, &self.tlbs[cpu]);
        let frames = own.pages.iter().filter_map(|page| page.find(asid, at));
        let codes = |frame| {
            let old = own.codes.range((frame, 0)..=(frame, u16::MAX)).copied();
            old.chain([(frame, self.code(frame))])
        };
        frames.flat_map(codes).collect()
    }

    /// The frames that it could.
    pub(crate) fn frames(&self, cpu: usize, at: u64) -> Vec<u64> {
        let now = self.now[cpu];
        if now == OFF {
            return vec![at];
        }
        let found = self.tlbs[cpu].pages.iter();
        let frames: BTreeSet<_> = found.filter_map(|page| page.find(now.0, at)).collect();
        frames.into_iter().collect()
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
    fn a_page_goes_with_its_access_flag_once_a_tlbi_is_done() {
        let mut cpus = cpus(false);
        cpus.write(0, TABLE, unused(page(OLD, false)));
        cpus.done(0);
        assert_eq!(cpus.frames(1, 0), [OLD]);
        cpus.tlbi(0, Drop::All, true);
        cpus.done(0);
        assert_eq!(cpus.frames(1, 0), []);
        cpus.write(0, TABLE, page(OLD, false));
        assert_eq!(cpus.frames(1, 0), [OLD], "without a TLBI");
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
    fn who_comes_to_a_program_has_nothing_of_what_others_found() {
        let words = [(ROOT, table(TABLE)), (TABLE, page(OLD, true))];
        let mut cpus = Cpus::new(words.into(), &[(1, ROOT), (2, ROOT + PAGE)]);
        cpus.write(0, TABLE, page(NEW, true));
        cpus.done(0);
        cpus.program(1, (1, ROOT));
        assert_eq!(cpus.frames(0, 0), [OLD, NEW]);
        assert_eq!(cpus.frames(1, 0), [NEW]);
    }

    #[test]
    fn a_block_goes_with_a_tlbi_for_any_of_its_pages() {
        let words = [(ROOT, block(OLD, false)), (TABLE, page(NEW, false))];
        let mut cpus = Cpus::new(words.into(), &[(1, ROOT), (1, ROOT)]);
        assert_eq!(cpus.frames(0, PAGE), [OLD + PAGE]);
        cpus.write(0, ROOT, table(TABLE));
        cpus.done(0);
        let drop = |va| Drop::Page {
            va,
            asid: Some(1),
            last: true,
        };
        cpus.tlbi(0, drop(PART), true);
        cpus.done(0);
        assert_eq!(cpus.frames(1, 0), [OLD, NEW]);
        cpus.tlbi(0, drop(2 * PAGE), true);
        cpus.done(0);
        assert_eq!(cpus.frames(1, 0), [NEW]);
        assert_eq!(cpus.frames(1, PAGE), []);
    }

    #[test]
    fn pages_in_a_row_go_with_a_tlbi_for_any_of_them() {
        let entries = (0..PAGES).map(|n| (TABLE + n * 8, page_of_row(OLD + n * PAGE, false)));
        let words = entries.chain([(ROOT, table(TABLE))]).collect();
        let mut cpus = Cpus::new(words, &[(1, ROOT), (1, ROOT)]);
        assert_eq!(cpus.frames(1, PAGE), [OLD + PAGE]);
        cpus.write(0, ROOT, 0);
        cpus.done(0);
        for (va, left) in [(ROW, 1), (3 * PAGE, 0)] {
            let drop = Drop::Page {
                va,
                asid: Some(1),
                last: false,
            };
            cpus.tlbi(0, drop, true);
            cpus.done(0);
            assert_eq!(cpus.frames(1, PAGE).len(), left, "{va:#x}");
        }
    }

    #[test]
    fn a_tlbi_for_some_pages_is_for_those_alone() {
        let entries = (0..PAGES).map(|n| (TABLE + n * 8, page(OLD + n * PAGE, false)));
        let words = entries.chain([(ROOT, table(TABLE))]).collect();
        let mut cpus = Cpus::new(words, &[(1, ROOT), (1, ROOT)]);
        for n in 0..PAGES {
            cpus.write(0, TABLE + n * 8, 0);
        }
        cpus.done(0);
        let (va, count) = (PAGE, 2);
        cpus.tlbi(
            0,
            Drop::Pages {
                va,
                count,
                asid: Some(1),
            },
            true,
        );
        cpus.done(0);
        let left = [0, 1, 2, 3].map(|n| cpus.frames(1, n * PAGE).len());
        assert_eq!(left, [1, 0, 0, 1]);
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
