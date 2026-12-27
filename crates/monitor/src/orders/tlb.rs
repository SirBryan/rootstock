//! What the TLBs of ARM CPUs may hold.
//!
//! A CPU may walk its tables at any time for any address, keep what it finds for as long as it likes, and keep the
//! entry that leads to a table apart from that table's own entries. So each CPU's TLB here holds all that it could: every
//! translation that its tables have had since they were last taken out. A `TLBI` takes out at its `DSB` what only
//! an older walk can have found, as a walk may be on its way while the `TLBI` is. And until its writer's next `DSB`, a
//! walk may miss what was written to a table, as may a fetch what was written to code.
//!
//! In one thing more is allowed here than an ARM CPU does, as the code of a program is every vCPU's, with whatever vCPU's
//! TLB it was found. A CPU that comes to a program may be given what any CPU's TLB may still have of that program, or of
//! what is global in a table that the program has too, though it never had it itself. It is as if all had one TLB, which
//! ARM allows only where a kernel asks for it. But whichever CPU does a `TLBI`, and be it for that one alone, has it done
//! there: from then on a CPU that comes finds what the tables have now, also if others may go on with the old page.
//!
//! One gap is known in that last sentence, until each vCPU runs only what its own walk has found: what is global a CPU
//! keeps, once it was given it, until a `TLBI` for this CPU. Regions leave it to each vCPU to look at its own tables again.
//!
//! No kernel relies on the contrary, as far as we know: it would have changed an entry in use, done no `TLBI` for it that
//! is for all CPUs, and counted on a CPU that never had it.
use std::collections::{BTreeMap, BTreeSet};
use std::vec::Vec;

/// The first tables here have as many entries, each for a table of the last level, which has as many for pages.
pub(crate) const PARTS: u64 = 2;
pub(crate) const PAGES: u64 = 4;
pub(crate) const PAGE: u64 = 1 << 14;
/// What a table of the last level is for.
pub(crate) const PART: u64 = 1 << 25;

const VALID: u64 = 3;
const BLOCK: u64 = 1;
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

/// An entry of a first table that is for all its pages at once.
pub(crate) const fn block(frame: u64, global: bool) -> u64 {
    page(frame, global) & !VALID | BLOCK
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
    /// The table with the entry.
    table: u64,
}

impl Mapping {
    /// What an entry of `table` says, for `len` bytes at `at` and this ASID.
    fn new(table: u64, entry: u64, asid: u16, (at, len): (u64, u64)) -> Mapping {
        Mapping {
            of: (entry & NOT_GLOBAL != 0).then_some(asid),
            at,
            frame: entry & 0xffff_ffff_c000,
            len,
            table,
        }
    }

    /// Its entry in [`Tlb::tables`], for a program with this ASID.
    fn within(&self, asid: u16) -> (u16, u64, u64) {
        (asid, self.at / PART, self.table)
    }

    /// The frame that a program with this ASID finds at an address of the page `at`.
    fn find(&self, asid: u16, at: u64) -> Option<u64> {
        let is_its = self.of.is_none_or(|of| of == asid) && at / self.len == self.at / self.len;
        is_its.then(|| self.frame + at % self.len)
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

    /// Whether it takes out this page or, by any address of it, this block.
    fn mapping(self, Mapping { of, at, len, .. }: &Mapping) -> bool {
        match self {
            Drop::All => true,
            Drop::Code(_) => false,
            Drop::Asid(asid) => *of == Some(asid),
            Drop::Page { va, asid, .. } => {
                va / len == at / len && (of.is_none() || asid.is_none() || asid == *of)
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
    pages: BTreeSet<Mapping>,
    /// Global pages of tables that its programs have, which others' TLBs had when it could have asked for them.
    given: BTreeSet<Mapping>,
    /// What the instruction caches may hold: (frame, how often its code was written).
    codes: BTreeSet<(u64, u16)>,
}

impl Tlb {
    /// What is left of it once this is done, whatever was found before.
    fn without(&self, drop: Drop) -> Tlb {
        let tables = self.tables.iter().copied();
        let left = |pages: &BTreeSet<Mapping>| {
            let left = pages.iter().filter(|page| !drop.mapping(page));
            left.copied().collect()
        };
        let codes = self.codes.iter().copied();
        Tlb {
            tables: tables
                .filter(|&(of, part, _)| !drop.table(of, part))
                .collect(),
            pages: left(&self.pages),
            given: left(&self.given),
            codes: codes.filter(|&(frame, _)| !drop.code(frame)).collect(),
        }
    }

    fn keep_what_is_in(&mut self, other: &Tlb) {
        self.tables.retain(|entry| other.tables.contains(entry));
        self.pages.retain(|entry| other.pages.contains(entry));
        self.given.retain(|entry| other.given.contains(entry));
        self.codes.retain(|entry| other.codes.contains(entry));
    }

    /// All walks that a CPU with these tables could do now.
    fn walk(&mut self, words: &Words, (asid, root): Program) {
        for part in 0..PARTS {
            for entry in words.all(root + part * 8) {
                let table = leads_to(entry).map(|table| (asid, part, table));
                self.tables.extend(table);
                if is_block(entry) {
                    let block = Mapping::new(root, entry, asid, (part * PART, PART));
                    self.pages.insert(block);
                }
            }
        }
        let own = self.tables.range((asid, 0, 0)..=(asid, u64::MAX, u64::MAX));
        for &(_, part, table) in own {
            for n in 0..PAGES {
                let at = part * PART + n * PAGE;
                let entries = words.all(table + n * 8);
                let pages = entries.filter(|&entry| leads_to(entry).is_some());
                self.pages
                    .extend(pages.map(|entry| Mapping::new(table, entry, asid, (at, PAGE))));
            }
        }
    }
}

/// An ASID and the first table of the low half.
pub(crate) type Program = (u16, u64);

/// Whose TLB it is: a CPU's, or what all CPUs' have of a program, which every `TLBI` is for.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Whose {
    Cpu(usize),
    All(Program),
}

type Tlbs = BTreeMap<Whose, Tlb>;

struct Pending {
    by: usize,
    /// What those TLBs that it is for may hold once this is done.
    then: Tlbs,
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
    tlbs: Tlbs,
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
            tlbs: (0..now.len())
                .map(|cpu| (Whose::Cpu(cpu), Tlb::default()))
                .collect(),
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
        for tlb in self.all() {
            tlb.codes.insert((frame, now));
        }
        self.codes.insert(frame, now + 1);
        for tlb in self.all() {
            tlb.codes.insert((frame, now + 1));
        }
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Tlb> {
        let pending = self.pending.iter_mut().map(|pending| &mut pending.then);
        let each = core::iter::once(&mut self.tlbs).chain(pending);
        each.flat_map(BTreeMap::values_mut)
    }

    pub(crate) fn program(&mut self, cpu: usize, program: Program) {
        self.now[cpu] = program;
        self.walk();
    }

    /// Everything that any CPU could find now.
    fn walk(&mut self) {
        let pending = self.pending.iter_mut().map(|pending| &mut pending.then);
        for tlbs in core::iter::once(&mut self.tlbs).chain(pending) {
            for (cpu, &now) in self.now.iter().enumerate() {
                if let Some(own) = tlbs.get_mut(&Whose::Cpu(cpu)) {
                    own.walk(&self.words, now);
                }
                let all = tlbs.entry(Whose::All(now)).or_default();
                all.walk(&self.words, now);
            }
            let all = tlbs
                .iter()
                .filter(|(whose, _)| matches!(whose, Whose::All(_)));
            let global = all.flat_map(|(_, tlb)| tlb.pages.iter().filter(|page| page.of.is_none()));
            let global: Vec<Mapping> = global.copied().collect();
            for (cpu, &(asid, _)) in self.now.iter().enumerate() {
                if let Some(own) = tlbs.get_mut(&Whose::Cpu(cpu)) {
                    let has = |page: &Mapping| own.tables.contains(&page.within(asid));
                    own.given.extend(global.iter().filter(|page| has(page)));
                }
            }
        }
    }

    /// A `TLBI`, for `all` CPUs or this one.
    pub(crate) fn tlbi(&mut self, by: usize, drop: Drop, all: bool) {
        let is_for = |whose| match whose {
            Whose::Cpu(cpu) => all || cpu == by,
            Whose::All(_) => true,
        };
        let these = self.tlbs.iter().filter(|(whose, _)| is_for(**whose));
        let then = these.map(|(&whose, tlb)| (whose, tlb.without(drop)));
        let then = then.collect();
        self.pending.push(Pending { by, then });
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
        self.words.before.retain(|old| old.0 != by);
        self.codes_before.retain(|old| old.0 != by);
        for done in self
            .pending
            .extract_if(.., |pending| pending.by == by)
            .collect::<Vec<_>>()
        {
            for (whose, then) in &done.then {
                let pending = self.pending.iter_mut().map(|pending| &mut pending.then);
                for tlbs in core::iter::once(&mut self.tlbs).chain(pending) {
                    if let Some(tlb) = tlbs.get_mut(whose) {
                        tlb.keep_what_is_in(then);
                    }
                }
            }
        }
    }

    /// Whether this CPU could run what `frame` holds, or held when it was `code`, at an address of the page `at`.
    pub(crate) fn may_run(&self, cpu: usize, at: u64, (frame, code): (u64, u16)) -> bool {
        // Of a frame that was never written nothing is noted.
        let is_code =
            self.code(frame) == code || self.tlbs[&Whose::Cpu(cpu)].codes.contains(&(frame, code));
        is_code && self.frames(cpu, at).contains(&frame)
    }

    /// The frames that this CPU's own TLB could have at an address of the page `at`, each with what its code may be: how
    /// often it was written.
    pub(crate) fn finds(&self, cpu: usize, at: u64) -> Vec<(u64, u16)> {
        let (asid, own) = (self.now[cpu].0, &self.tlbs[&Whose::Cpu(cpu)]);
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
        let own = &self.tlbs[&Whose::Cpu(cpu)];
        let all = &self.tlbs[&Whose::All(now)];
        let has = |page: &&Mapping| all.tables.contains(&page.within(now.0));
        let given = own.given.iter().filter(has);
        let found = own.pages.iter().chain(&all.pages).chain(given);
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

    /// Two pages behind an entry that goes with a `TLBI` for the first. Who comes gets the second until somebody has done a
    /// `TLBI` for it, but nothing that the table says later, and nothing that nobody had.
    #[test]
    fn who_comes_is_given_what_others_may_have_until_anybodys_tlbi_for_it() {
        const OTHER: Program = (2, ROOT + PAGE);
        let at = |va, last| Drop::Page {
            va,
            asid: None,
            last,
        };
        let cpus = |here| {
            let words = [
                (ROOT, table(TABLE)),
                (TABLE, page(OLD, false)),
                (TABLE + 8, page(OLD + PAGE, false)),
            ];
            let mut cpus = Cpus::new(words.into(), &[(1, ROOT), OTHER, OTHER]);
            cpus.write(1, ROOT, 0);
            cpus.done(1);
            cpus.tlbi(1, at(0, false), !here);
            cpus.done(1);
            cpus.write(1, TABLE + 8, page(NEW, false));
            cpus.done(1);
            cpus.program(1, (1, ROOT));
            cpus
        };
        for here in [false, true] {
            assert_eq!(cpus(here).frames(1, 0), []);
            assert_eq!(cpus(here).frames(1, PAGE), [OLD + PAGE]);
            for drop in [Drop::All, Drop::Asid(1), at(PAGE, true)] {
                for by in 0..3 {
                    let mut cpus = cpus(here);
                    cpus.tlbi(by, drop, false);
                    cpus.done(by);
                    assert_eq!(cpus.frames(1, PAGE), [], "{drop:?} by {by}");
                    assert_eq!(cpus.may_run(0, PAGE, (OLD + PAGE, 0)), by != 0);
                }
            }
            let mut cpus = cpus(here);
            cpus.tlbi(1, at(0, true), true);
            cpus.done(1);
            assert_eq!(cpus.frames(1, PAGE), [OLD + PAGE], "for another page");
        }
        let words = [(ROOT, table(TABLE)), (TABLE, page(OLD, false))];
        let mut cpus = Cpus::new(words.into(), &[OTHER, OTHER]);
        cpus.write(0, ROOT, 0);
        cpus.done(0);
        cpus.program(1, (1, ROOT));
        assert_eq!(cpus.frames(1, 0), [], "nobody had it");
    }

    #[test]
    fn who_comes_is_given_what_is_global_if_its_program_has_the_table() {
        let words = [
            (ROOT, table(TABLE)),
            (TABLE, page(OLD, true)),
            (ROOT + PAGE, table(TABLE)),
            (ROOT + 2 * PAGE, table(TABLE + PAGE)),
            (TABLE + PAGE, page(NEW, true)),
        ];
        let others = (9, ROOT + 9 * PAGE);
        let mut cpus = Cpus::new(words.into(), &[(1, ROOT), others, others]);
        cpus.write(0, TABLE, page(OLD + PAGE, true));
        cpus.done(0);
        cpus.program(1, (2, ROOT + PAGE));
        cpus.program(2, (3, ROOT + 2 * PAGE));
        assert_eq!(cpus.frames(1, 0), [OLD, OLD + PAGE]);
        assert_eq!(cpus.frames(2, 0), [NEW]);
        let (va, asid, last) = (0, Some(7), true);
        cpus.tlbi(2, Drop::Page { va, asid, last }, false);
        cpus.done(2);
        assert_eq!(cpus.frames(0, 0), [OLD, OLD + PAGE]);
        assert_eq!(cpus.frames(1, 0), [OLD, OLD + PAGE], "given before");
        cpus.program(2, (2, ROOT + PAGE));
        assert_eq!(cpus.frames(2, 0), [OLD + PAGE, NEW], "it came later");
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
