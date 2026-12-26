//! Programs on four vCPUs whose tables have parts in common, as macOS shares the libraries of its programs.
//!
//! A region is a set of last-level tables whose pages are global. A program has a root, a page and an ASID of
//! its own, and the tables of one region: the entries of its level 2 say the same as the region's, but only
//! once it has met a fault there. A vCPU that goes to a program of another region first forgets, by itself,
//! what it knows of the last one's; within a region it forgets nothing. Meanwhile tables come and go.
//!
//! Each program's code runs through its own page and through every table of its region, and back: it gives
//! numbers that say which pages it came by, and as many that it read there. They are to be the ones that the
//! tables held, unless these were changed between the start and the end.
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

use crate::cpu::{DONE, SVC, enter, user};
use crate::mmu::{
    Granule, MEMORY, NOT_GLOBAL, READ_ONLY, TABLE, Tables, USER, VALID, climb, fresh, reach,
    use_low,
};
use crate::programs::{EFFORT, each_took, now};
use crate::psci::cpu_off;

const CPUS: usize = bare::RACERS;
/// How often each vCPU goes to a program in each part.
const VISITS: u64 = 200;
/// How many programs and regions there are, in most parts and in the one with many.
const FEW: (usize, usize) = (6, 3);
const MANY: (usize, usize) = (12, 10);
/// The tables of a region; this region has only the first.
const PARTS: usize = 3;
const SMALL: usize = 2;
/// The numbers that a table's pages can give.
const NUMBERS: usize = 8;
const POOL: usize = 96;

const PAGE: u64 = 1 << 14;
/// What a table of the last level is for.
const PART: u64 = 1 << 25;
/// The program's own page, and one part further on its region.
const LOW: u64 = 0x10_0000_0000;
/// Where in a page the code is, and the number to read.
const CODE: u64 = 0x1040;
const DATA: u64 = 0x2000;

const RET: u32 = 0xd65f_03c0;
const SVC_DONE: u32 = 0xd401_ffe1;
fn mov(to: usize, n: usize) -> u32 {
    0x5280_0000 | (n as u32) << 5 | to as u32
}
fn branch(link: bool, bytes: u64) -> u32 {
    (if link { 0x9400_0000 } else { 0x1400_0000 }) | (bytes / 4) as u32
}
/// `adr x7` by so many bytes, which are a multiple of 4.
fn adr(bytes: u64) -> u32 {
    0x1000_0007 | ((bytes / 4) as u32) << 5
}
/// `ldr w, [x7]`.
fn load(to: usize) -> u32 {
    0xb940_00e0 | to as u32
}

pub(super) struct Lock<T>(AtomicBool, UnsafeCell<T>);
// SAFETY: one vCPU at a time gets to what is in it.
unsafe impl<T> Sync for Lock<T> {}
impl<T> Lock<T> {
    pub(super) const fn new(of: T) -> Lock<T> {
        Lock(AtomicBool::new(false), UnsafeCell::new(of))
    }
    pub(super) fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        while self.0.swap(true, SeqCst) {
            spin_loop();
        }
        // SAFETY: nobody else is here until the store below.
        let r = f(unsafe { &mut *self.1.get() });
        self.0.store(false, SeqCst);
        r
    }
}

/// A table of the last level.
#[derive(Clone, Copy)]
struct Part {
    /// 0: there is none.
    table: u64,
    /// Of the page with code, and of the one with data.
    numbers: [usize; 2],
    /// Goes up with every change of the two.
    changes: u64,
    /// The pages in it are not global, as a program has a table of its own in place of this one.
    apart: bool,
}
const NO_PART: Part = Part {
    table: 0,
    numbers: [0; 2],
    changes: 0,
    apart: false,
};

#[derive(Clone, Copy)]
struct Program {
    root: u64,
    /// The addresses of its entries of level 2.
    entries: [u64; PARTS],
    region: usize,
    /// Its own tables, which come before the region's.
    own: [Part; PARTS],
    /// How many vCPUs are in it.
    users: u32,
}

struct System {
    regions: [[Part; PARTS]; MANY.1],
    programs: [Program; MANY.0],
    /// How many of them there are now.
    count: (usize, usize),
    /// The pages with code and data, by the part and the number.
    pages: [[u64; NUMBERS]; PARTS],
    /// Free pages for tables, and how many.
    pool: [u64; POOL],
    free: usize,
    /// Whether the page that became free last is taken first, or the one that did so first.
    last: bool,
}

static SYSTEM: Lock<System> = Lock::new(System {
    regions: [[NO_PART; PARTS]; MANY.1],
    programs: [Program {
        root: 0,
        entries: [0; PARTS],
        region: 0,
        own: [NO_PART; PARTS],
        users: 0,
    }; MANY.0],
    count: FEW,
    pages: [[0; NUMBERS]; PARTS],
    pool: [0; POOL],
    free: 0,
    last: false,
});
static EMPTY: AtomicU64 = AtomicU64::new(0);
/// The part that runs, in the low bits, and how many before it.
static STEP: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
/// Visits that gave a wrong number, that found something where nothing was or nothing where something was,
/// and that never came to an end.
static WRONG: AtomicU64 = AtomicU64::new(0);
static ABSENT: AtomicU64 = AtomicU64::new(0);
static STUCK: AtomicU64 = AtomicU64::new(0);
/// Parts whose numbers were compared, and changes.
static SEEN: AtomicU64 = AtomicU64::new(0);
static CHANGES: AtomicU64 = AtomicU64::new(0);

const WHAT: [&str; 8] = [
    "programs of several regions",
    "tables of a region come and go",
    "a page is one table and then another",
    "a program has a table of its own in place of its region's",
    "a program goes to another region while it is on no vCPU",
    "a page of a region is another",
    "all of these",
    "all of these, with many regions",
];

pub(super) struct Random(pub(super) u64);
impl Random {
    pub(super) fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }
}

fn part_at(part: usize) -> u64 {
    LOW + PART * (1 + part as u64)
}

fn write(at: u64, value: u64) {
    // SAFETY: an entry of a table of ours, by its address in the high half.
    unsafe { (at as *mut u64).write_volatile(value) };
}

/// Drops a part's addresses on all vCPUs, of one ASID or of all.
fn forget_part(part: usize, asid: Option<u64>) {
    // 1 << 11 pages of 16 KiB.
    let range = 2 << 46 | 2 << 44 | part_at(part) >> 14;
    match asid {
        Some(asid) => maintain!(".arch_extension tlb-rmi\ntlbi rvae1is", range | asid << 48),
        None => maintain!(".arch_extension tlb-rmi\ntlbi rvaae1is", range),
    }
}

/// A number, but not this one.
fn another(old: usize, random: &mut Random) -> usize {
    (old + 1 + random.below(NUMBERS - 1)) % NUMBERS
}

fn asid(program: usize) -> u64 {
    1 + program as u64
}

impl System {
    fn take_page(&mut self) -> u64 {
        self.free -= 1;
        if !self.last {
            self.pool[..=self.free].rotate_left(1);
        }
        self.pool[self.free]
    }

    fn give_page(&mut self, page: u64) {
        self.pool[self.free] = page;
        self.free += 1;
    }

    /// What a program's tables say of a part, if they say all they may.
    fn shown(&self, program: usize, part: usize) -> Part {
        let its = &self.programs[program];
        let (own, shared) = (its.own[part], self.regions[its.region][part]);
        Part {
            changes: own.changes + shared.changes,
            ..if own.table != 0 { own } else { shared }
        }
    }

    /// Writes the two pages of a table, to run and to read. Each of the memory's pages has both.
    fn fill(&self, table: u64, part: usize, numbers: [usize; 2], own: bool) {
        let bits = MEMORY | USER | READ_ONLY | TABLE | if own { NOT_GLOBAL } else { 0 };
        for (n, number) in (0..).zip(numbers) {
            write(
                reach::<u64>(table + n * 8) as u64,
                self.pages[part][number] | bits,
            );
        }
    }

    fn clear(table: u64) {
        for n in 0..2 {
            write(reach::<u64>(table + n * 8) as u64, 0);
        }
    }

    /// A new table for a part, with another number than the last.
    fn made(&mut self, part: usize, old: Part, own: bool, random: &mut Random) -> Part {
        let numbers = old.numbers.map(|old| another(old, random));
        let table = self.take_page();
        self.fill(table, part, numbers, own);
        maintain!("nop");
        Part {
            table,
            numbers,
            changes: old.changes + 1,
            apart: own,
        }
    }

    /// Has a program's entry say what it may. True if it did not.
    fn complete(&self, program: usize, part: usize) -> bool {
        let table = self.shown(program, part).table;
        // SAFETY: an entry of a table of ours.
        let now = unsafe { (self.programs[program].entries[part] as *mut u64).read_volatile() };
        if table == 0 || now != 0 {
            return false;
        }
        write(self.programs[program].entries[part], table | VALID | TABLE);
        maintain!("nop");
        true
    }

    fn members(&self, region: usize) -> impl Iterator<Item = usize> + '_ {
        (0..self.count.0).filter(move |&program| self.programs[program].region == region)
    }

    /// Whether a program of the region has a table of its own there.
    fn replaced(&self, region: usize, part: usize) -> bool {
        self.members(region)
            .any(|program| self.programs[program].own[part].table != 0)
    }

    /// A region gets a table where it had none. Programs get it at once, or when they next miss it.
    fn add(&mut self, region: usize, part: usize, random: &mut Random) {
        let own = self.replaced(region, part);
        let old = self.regions[region][part];
        self.regions[region][part] = self.made(part, old, own, random);
        for program in 0..self.count.0 {
            if self.programs[program].region == region && random.below(2) == 0 {
                self.complete(program, part);
            }
        }
    }

    /// A region loses a table, whose page is free then.
    fn remove(&mut self, region: usize, part: usize, random: &mut Random) {
        let old = self.regions[region][part];
        for program in self.members(region) {
            if self.programs[program].own[part].table == 0 {
                write(self.programs[program].entries[part], 0);
            }
        }
        if random.below(3) == 0 {
            maintain!("tlbi vmalle1is");
        } else {
            forget_part(part, None);
        }
        Self::clear(old.table);
        self.give_page(old.table);
        self.regions[region][part] = Part {
            table: 0,
            changes: old.changes + 1,
            ..old
        };
    }

    /// A place in a region that has a table, or none.
    fn place(&self, full: bool, random: &mut Random) -> Option<(usize, usize)> {
        let all = self.count.1 * PARTS;
        let first = random.below(all);
        (0..all)
            .map(|n| ((n + first) % all / PARTS, (n + first) % all % PARTS))
            // What the small region has none of stays so.
            .filter(|&(region, part)| region != SMALL || part == 0)
            .find(|&(region, part)| (self.regions[region][part].table != 0) == full)
    }

    fn come_and_go(&mut self, random: &mut Random) {
        if random.below(4) != 0
            && let Some((region, part)) = self.place(false, random)
        {
            self.add(region, part, random);
        }
        if random.below(2) == 0
            && let Some((region, part)) = self.place(true, random)
        {
            self.remove(region, part, random);
            if random.below(4) != 0
                && let Some((region, part)) = self.place(false, random)
            {
                self.add(region, part, random);
            }
        }
    }

    /// Has the pages of a region's table be global or not. They are gone in between, so that no vCPU has both.
    fn set_apart(&mut self, region: usize, part: usize, apart: bool) {
        let its = self.regions[region][part];
        if its.table == 0 || its.apart == apart {
            return;
        }
        Self::clear(its.table);
        forget_part(part, None);
        self.fill(its.table, part, its.numbers, apart);
        maintain!("nop");
        self.regions[region][part].apart = apart;
    }

    /// Takes a program's own table away, or gives it one.
    fn replace(&mut self, random: &mut Random) {
        let (program, part) = (random.below(self.count.0), random.below(PARTS));
        let region = self.programs[program].region;
        let old = self.programs[program].own[part];
        if old.table == 0 {
            self.set_apart(region, part, true);
        }
        write(self.programs[program].entries[part], 0);
        forget_part(part, Some(asid(program)));
        if old.table == 0 {
            let shown = self.shown(program, part);
            let numbers = shown.numbers;
            let new = self.made(part, Part { numbers, ..old }, true, random);
            self.programs[program].own[part] = new;
            if random.below(2) == 0 {
                self.complete(program, part);
            }
        } else {
            self.drop_own(program, part);
            if !self.replaced(region, part) {
                self.set_apart(region, part, false);
            }
        }
    }

    /// Nothing leads to this table any more.
    fn drop_own(&mut self, program: usize, part: usize) {
        let own = &mut self.programs[program].own[part];
        let table = core::mem::take(&mut own.table);
        own.changes += 1;
        if table != 0 {
            Self::clear(table);
            self.give_page(table);
        }
    }

    /// Another region for a program that no vCPU is in.
    fn move_one(&mut self, random: &mut Random) {
        let count = self.count.0;
        let first = random.below(count);
        let mut all = (0..count).map(|n| (n + first) % count);
        let Some(program) = all.find(|&program| self.programs[program].users == 0) else {
            return;
        };
        for entry in self.programs[program].entries {
            write(entry, 0);
        }
        maintain!("tlbi aside1is", asid(program) << 48);
        let old = self.programs[program].region;
        for part in 0..PARTS {
            let had = self.programs[program].own[part].table != 0;
            self.drop_own(program, part);
            if had && !self.replaced(old, part) {
                self.set_apart(old, part, false);
            }
        }
        self.programs[program].region = (old + 1 + random.below(self.count.1 - 1)) % self.count.1;
        for part in 0..PARTS {
            if random.below(2) == 0 {
                self.complete(program, part);
            }
        }
    }

    /// Has one page of a region's table be other memory.
    fn turn(&mut self, random: &mut Random) {
        let Some((region, part)) = self.place(true, random) else {
            return;
        };
        let n = random.below(2);
        let its = &mut self.regions[region][part];
        its.changes += 1;
        its.numbers[n] = another(its.numbers[n], random);
        let its = *its;
        write(reach::<u64>(its.table + n as u64 * 8) as u64, 0);
        let page = (part_at(part) + PAGE * n as u64) >> 12;
        if random.below(2) == 0 {
            maintain!("tlbi vaale1is", page);
        } else {
            maintain!("tlbi vaae1is", page);
        }
        self.fill(its.table, part, its.numbers, its.apart);
        maintain!("nop");
    }

    /// Has there be more programs and regions than before.
    fn grow(&mut self, count: (usize, usize), random: &mut Random) {
        let old = core::mem::replace(&mut self.count, count);
        let new = &mut self.programs[old.0..count.0];
        for (program, region) in new.iter_mut().zip((old.1..count.1).cycle()) {
            program.region = region;
        }
        while let Some((region, part)) = self.place(false, random) {
            self.add(region, part, random);
        }
    }

    fn change(&mut self, kind: usize, random: &mut Random) {
        let kind = if kind > 5 { 2 + random.below(4) } else { kind };
        self.last = kind != 1;
        match kind {
            1 | 2 => self.come_and_go(random),
            3 => self.replace(random),
            4 => self.move_one(random),
            5 => self.turn(random),
            _ => return,
        }
        CHANGES.fetch_add(1, SeqCst);
    }
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

fn code(page: u64, words: &[u32]) {
    for (at, word) in (page + CODE..).step_by(4).zip(words) {
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(at).write_volatile(*word) };
    }
    maintain!("dc cvau", reach::<u8>(page + CODE) as u64);
}

extern "C" fn main() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    EMPTY.store(fresh(1), SeqCst);
    SYSTEM.with(|system| {
        for (part, pages) in system.pages.iter_mut().enumerate() {
            for (number, page) in pages.iter_mut().enumerate() {
                *page = fresh(1);
                let next = if part + 1 < PARTS {
                    branch(false, PART - 12)
                } else {
                    RET
                };
                let words = [
                    mov(1 + part, 1 + number),
                    adr(PAGE + DATA - (CODE + 4)),
                    load(1 + PARTS + part),
                    next,
                ];
                code(*page, &words);
                write(reach::<u64>(*page + DATA) as u64, 1 + number as u64);
            }
        }
        for (number, program) in system.programs.iter_mut().enumerate() {
            let tables = Tables::new(Granule::K16);
            let page = fresh(1);
            code(
                page,
                &[mov(0, 1 + number), branch(true, PART - 4), SVC_DONE],
            );
            tables.map(LOW, 3, page, MEMORY | USER | READ_ONLY | NOT_GLOBAL);
            program.root = tables.root;
            program.entries = core::array::from_fn(|part| tables.place(part_at(part), 2) as u64);
            program.region = number % FEW.1;
        }
        maintain!("ic ialluis");
        for _ in 0..POOL {
            system.give_page(fresh(1));
        }
        system.grow(FEW, &mut random);
    });
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    for (kind, what) in WHAT.iter().enumerate() {
        for count in [&LEFT, &WRONG, &ABSENT, &STUCK, &SEEN, &CHANGES] {
            count.store(0, SeqCst);
        }
        if kind + 1 == WHAT.len() {
            SYSTEM.with(|system| system.grow(MANY, &mut random));
        }
        let since = now();
        STEP.fetch_add(1, SeqCst);
        visit_all(0, kind);
        while LEFT.load(SeqCst) != CPUS as u64 {
            spin_loop();
        }
        let took = each_took(since, visits());
        let [wrong, absent, stuck, seen, changes] =
            [&WRONG, &ABSENT, &STUCK, &SEEN, &CHANGES].map(|count| count.load(SeqCst));
        say!(
            "{what}: {wrong} wrong numbers, {absent} wrongly there or not, {stuck} without an end"
        );
        say!("# {seen} parts compared, {changes} changes, {took} ns for a visit");
    }
}

fn visits() -> u64 {
    VISITS * EFFORT.load(SeqCst)
}

pub(crate) fn other(cpu: usize) -> ! {
    for kind in 0..WHAT.len() {
        while STEP.load(SeqCst) != 1 + kind as u64 {
            spin_loop();
        }
        visit_all(cpu, kind);
    }
    cpu_off()
}

/// Where a vCPU is.
struct Place {
    program: Option<usize>,
    region: usize,
}

impl Place {
    /// Goes to a program, and gives what its tables say.
    fn go(&mut self, program: usize, random: &mut Random) -> [Part; PARTS] {
        let (root, region, shown) = SYSTEM.with(|system| {
            system.programs[program].users += 1;
            let its = &system.programs[program];
            let shown = [0, 1, 2].map(|part| system.shown(program, part));
            (its.root, its.region, shown)
        });
        if self.region != region {
            set!("ttbr0_el1", EMPTY.load(SeqCst));
            if random.below(3) == 0 {
                maintain!("tlbi vmalle1");
            } else {
                // The region's three parts, of all ASIDs.
                let range = 2 << 46 | 2 << 44 | 2 << 39 | part_at(0) >> 14;
                maintain!(".arch_extension tlb-rmi\ntlbi rvaae1", range);
            }
            self.region = region;
        }
        set!("ttbr0_el1", root | asid(program) << 48);
        leave(self.program.replace(program));
        shown
    }
}

/// Goes from program to program, and changes something now and then.
fn visit_all(cpu: usize, kind: usize) {
    let mut random = Random((1 + cpu as u64 + (CPUS * kind) as u64) * 0x2545_f491_4f6c_dd1d);
    let empty = EMPTY.load(SeqCst);
    use_low(empty);
    let mut place = Place {
        program: None,
        region: usize::MAX,
    };
    let programs = if kind + 1 == WHAT.len() {
        MANY.0
    } else {
        FEW.0
    };
    for _ in 0..visits() {
        if kind != 0 && random.below(4) == 0 {
            SYSTEM.with(|system| system.change(kind, &mut random));
        }
        let program = random.below(programs);
        let mut before = place.go(program, &mut random);
        for _ in 0..1 + random.below(3) {
            if random.below(4) == 0 {
                // Through another one, of which nothing runs.
                place.go(random.below(programs), &mut random);
                before = place.go(program, &mut random);
            }
            visit(program, &before);
        }
    }
    use_low(empty);
    leave(place.program);
    LEFT.fetch_add(1, SeqCst);
}

fn leave(program: Option<usize>) {
    if let Some(program) = program {
        SYSTEM.with(|system| system.programs[program].users -= 1);
    }
}

/// Runs a program's code once, and compares its numbers.
fn visit(program: usize, before: &[Part; PARTS]) {
    let mut frame = user(LOW + CODE, 0, 0);
    let mut tries = 0;
    // Where it ended: at a part that was not there, or behind all.
    let end = loop {
        enter(&mut frame);
        if frame.class() == SVC && frame.esr & 0xffff == DONE {
            break PARTS;
        }
        let part = (frame.far.wrapping_sub(part_at(0)) / PART) as usize;
        tries += 1;
        if !matches!(frame.class(), 0x20 | 0x24) || part >= PARTS || tries > 1000 {
            STUCK.fetch_add(1, SeqCst);
            return;
        }
        let gone = SYSTEM.with(|system| {
            system.complete(program, part);
            system.shown(program, part).table == 0
        });
        if gone {
            break part;
        }
    };
    let after = SYSTEM.with(|system| [0, 1, 2].map(|part| system.shown(program, part)));
    let mut wrong = frame.x[0] != 1 + program as u64;
    let mut absent = false;
    for part in 0..PARTS.min(end + 1) {
        if before[part].changes != after[part].changes {
            continue;
        }
        SEEN.fetch_add(1, SeqCst);
        let there = before[part].table != 0;
        if there != (part != end) {
            absent = true;
        } else if there {
            let numbers = before[part].numbers.map(|number| 1 + number as u64);
            wrong |= [1 + part, 1 + PARTS + part].map(|x| frame.x[x]) != numbers;
        }
    }
    if wrong {
        WRONG.fetch_add(1, SeqCst);
    }
    if absent {
        ABSENT.fetch_add(1, SeqCst);
    }
}
