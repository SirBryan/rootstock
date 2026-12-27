//! The pointers by which code goes from one library to another, or sends a message: what comes of it when they change, or
//! their page or the code's does, between two calls of one stub.
//!
//! Stubs of all shapes stand on two pages, one of them across the border. Two places in the address space have these pages in
//! common, and each has its own table of pointers, two pages further on. A model of a few lines says where a call has to end, and
//! with which registers and flags. Between the calls, at random: a pointer gets another value, a good one or one that no CPU can
//! go to; the table comes in another frame, or as a device's memory, or is away until the fault, and then the stub's page is
//! too; the functions change; and the top byte of an address counts, or doesn't.
//!
//! Then another vCPU writes a pointer and says so: from then on nobody may go by the one before.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Release, SeqCst},
};

use super::regions::Random;
use crate::cpu::{DONE, Frame, SVC, enter, hook, user};
use crate::mmu::{
    ACCESSED, DEVICE, Granule, HIGH, MEMORY, NORMAL, PXN, READ_ONLY, SHARED, TABLE, Tables,
    UNCACHED, USER, UXN, VALID, climb, fresh, reach, use_low,
};
use crate::psci::{cpu_off, start};

const CALLS: usize = 6000;
/// How many pointers the other vCPU writes for each level.
const HANDED: u64 = 4000;
/// How far it may be ahead of the reader.
const AHEAD: u64 = 4;

const PAGE: u64 = 1 << 14;
const PLACES: [u64; 2] = [0x10_0000_0000, 0x11_2344_8000];
/// The pages of a place: two with the stubs, the pointers, and the functions.
const PAGES: usize = 4;
const STUBS: usize = 0;
const BEHIND: usize = 1;
const POINTERS: usize = 2;
const FUNCTIONS: usize = 3;
/// Nothing is there.
const NOWHERE: u64 = 9 * PAGE;

const CODE: u64 = MEMORY | READ_ONLY | USER | TABLE;
const DATA: u64 = VALID | SHARED | ACCESSED | USER | PXN | UXN | TABLE;

/// Pointers in a table, and as many names behind them.
const SLOTS: usize = 4;
/// How many tables a place has.
const FRAMES: usize = 3;
/// The functions of a page, which are of four words.
const COUNT: usize = 64;
/// Where a function comes back to that EL0 has called.
const BACK: u64 = PAGE + 0x100;
/// TCR_EL1.TBI0.
const TOP_BYTE_IGNORED: u64 = 1 << 37;

/// What a stub is made of. The numbers are registers.
#[derive(Clone, Copy)]
enum Step {
    /// The address of the page with the pointers, by `adrp`.
    Page(usize),
    /// `add` of a slot's place in it.
    Add(usize, usize),
    /// `ldr` by a register, and a slot's place if that isn't in it.
    Load(usize, usize, Option<usize>),
    /// `br`, or `braa` with the register that says what the pointer was signed for: no key is on.
    Go(usize, Option<usize>),
    /// `blr` or `blraa`.
    Call(usize, Option<usize>),
    /// `cmp x2, x3`: flags that are just made when the pointer is looked at.
    Compare,
    /// Keeps where to go back to.
    Keep,
    /// Goes back there.
    Return,
}
use Step::{Add, Call, Compare, Go, Keep, Load, Page, Return};

const STEPS: usize = 7;
const SHAPES: usize = 9;
/// This one's shape is where the page ends.
const CUT: usize = 2;

/// A stub for a slot. Behind its end stands what nothing comes to.
fn shape(number: usize, slot: usize) -> [Step; STEPS] {
    let name = SLOTS + slot;
    let mut steps = [Return; STEPS];
    let mut put = |some: &[Step]| steps[..some.len()].copy_from_slice(some);
    match number {
        0 => put(&[Page(16), Load(16, 16, Some(slot)), Go(16, None)]),
        1 => put(&[Page(17), Add(17, slot), Load(16, 17, None), Go(16, None)]),
        CUT | 3 => put(&[
            Page(17),
            Add(17, slot),
            Load(16, 17, None),
            Go(16, Some(17)),
        ]),
        4 => put(&[
            Page(1),
            Load(1, 1, Some(name)),
            Page(17),
            Add(17, slot),
            Load(16, 17, None),
            Go(16, Some(17)),
        ]),
        5 => put(&[
            Page(1),
            Load(1, 1, Some(name)),
            Page(16),
            Load(16, 16, Some(slot)),
            Go(16, None),
        ]),
        6 => put(&[Keep, Call(16, None), Return]),
        7 => put(&[
            Keep,
            Page(17),
            Load(16, 17, Some(slot)),
            Call(16, Some(17)),
            Return,
        ]),
        _ => put(&[Compare, Page(16), Load(16, 16, Some(slot)), Go(16, None)]),
    }
    steps
}

/// Where a stub is in its place.
fn stub_at(number: usize, slot: usize) -> u64 {
    if number == CUT {
        return PAGE - 8;
    }
    0x40 * (number * SLOTS + slot) as u64
}

/// Where a slot is in its page.
fn slot_at(slot: usize) -> u64 {
    0x300 + 8 * slot as u64
}

/// The word of a step that is `at` so many bytes in its place.
fn word(step: Step, at: u64) -> u32 {
    let signed = |plain: u32, to: usize, by: Option<usize>| match by {
        None => plain | (to << 5) as u32,
        Some(by) => plain | 0x0100_0800 | (to << 5 | by) as u32,
    };
    match step {
        Page(to) => {
            let pages = ((POINTERS as u64 * PAGE) >> 12) - (at >> 12);
            0x9000_0000 | (pages as u32 & 3) << 29 | (pages as u32 >> 2) << 5 | to as u32
        }
        Add(to, slot) => 0x9100_0000 | (slot_at(slot) as u32) << 10 | (to << 5 | to) as u32,
        Load(to, by, slot) => {
            let far = slot.map_or(0, slot_at) as u32 / 8;
            0xf940_0000 | far << 10 | (by << 5 | to) as u32
        }
        Go(to, by) => signed(0xd61f_0000, to, by),
        Call(to, by) => signed(0xd63f_0000, to, by),
        Compare => 0xeb03_005f,
        // mov x13, x30
        Keep => 0xaa1e_03ed,
        // ret x13. Behind a stub that never comes back it is what nothing comes to.
        Return => 0xd65f_01a0,
    }
}

/// Of the address space, for the handler: the root of its tables, and what each page's entry is when it is there.
static ROOT: AtomicU64 = AtomicU64::new(0);
static ENTRIES: [[AtomicU64; PAGES]; 2] = [const { [const { AtomicU64::new(0) }; PAGES] }; 2];
/// Whether the stubs' pages go once the table comes back.
static STUBS_GO: AtomicU64 = AtomicU64::new(0);
static MENDED: AtomicU64 = AtomicU64::new(0);
/// ESR, ELR and FAR of the exception at EL1 that nothing mends. ESR is 0 if there was none.
static SEEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn entry(at: u64) -> *mut u64 {
    let granule = Granule::K16;
    let root = ROOT.load(SeqCst);
    Tables { granule, root }.place(at, 3)
}

fn page_at(place: usize, page: usize) -> u64 {
    PLACES[place] + page as u64 * PAGE
}

/// Maps nothing at a page until the next fault there.
fn take(place: usize, page: usize) {
    let at = page_at(place, page);
    // SAFETY: an entry of a table of ours. What is on the page is looked for there again.
    unsafe { entry(at).write_volatile(0) };
    maintain!("tlbi vaae1is", at >> 12);
}

fn give(place: usize, page: usize) {
    let bits = ENTRIES[place][page].load(SeqCst);
    // SAFETY: as above.
    unsafe { entry(page_at(place, page)).write_volatile(bits) };
    crate::mmu::settle();
}

/// Has something else at a page.
fn exchange(place: usize, page: usize, bits: u64) {
    ENTRIES[place][page].store(bits, SeqCst);
    take(place, page);
    give(place, page);
}

/// Brings back the page that a fault asks for, if one was taken.
fn mended(frame: &Frame) -> bool {
    if !matches!(frame.class(), 0x20 | 0x21 | 0x24 | 0x25) {
        return false;
    }
    let far = frame.far << 8 >> 8;
    for (place, &from) in PLACES.iter().enumerate() {
        let page = (far.wrapping_sub(from) / PAGE) as usize;
        if page >= PAGES {
            continue;
        }
        // SAFETY: an entry of a table of ours.
        if unsafe { entry(far).read_volatile() } != 0 {
            continue;
        }
        give(place, page);
        MENDED.fetch_add(1, SeqCst);
        if page == POINTERS && STUBS_GO.swap(0, SeqCst) != 0 {
            take(place, STUBS);
            take(place, BEHIND);
        }
        return true;
    }
    false
}

/// For exceptions from EL1: goes on, or notes it and comes back to where the last call came from.
fn at_el1(frame: &mut Frame) {
    if mended(frame) {
        return;
    }
    let seen = [frame.esr, frame.elr, frame.far];
    SEEN.iter()
        .zip(seen)
        .for_each(|(to, seen)| to.store(seen, SeqCst));
    frame.elr = frame.x[30];
    // Not SPSR_EL1.IL.
    frame.spsr &= !(1 << 20);
}

/// x0 to x3, x16 and x17.
type Registers = [u64; 6];
const X16: usize = 4;

fn index(register: usize) -> usize {
    if register < X16 {
        register
    } else {
        register - 16 + X16
    }
}

/// ESR, and the address that both ELR and FAR name.
type Fault = Option<(u64, u64, u64)>;

/// Calls what is at `to`.
fn call(el0: bool, to: u64, flags: u64, registers: Registers) -> (Registers, Fault) {
    let [mut x0, mut x1, mut x2, mut x3, mut x16, mut x17] = registers;
    if !el0 {
        SEEN[0].store(0, SeqCst);
        // SAFETY: a stub or a function from above, or an exception, whose handler comes back here. They change no register
        // that a function has to keep, and no memory.
        unsafe {
            asm!("msr nzcv, x10", "blr x9", in("x9") to, in("x10") flags, inout("x0") x0, inout("x1") x1,
                inout("x2") x2, inout("x3") x3, inout("x16") x16, inout("x17") x17, clobber_abi("C"));
        }
        let [esr, elr, far] = [0, 1, 2].map(|n: usize| SEEN[n].load(SeqCst));
        let fault = (esr != 0).then_some((esr, elr, far));
        return ([x0, x1, x2, x3, x16, x17], fault);
    }
    let mut frame = user(to, x0, x1);
    (frame.x[2], frame.x[3], frame.x[16], frame.x[17]) = (x2, x3, x16, x17);
    frame.x[30] = PLACES[usize::from(to >= PLACES[1])] + BACK;
    frame.spsr = flags;
    loop {
        enter(&mut frame);
        let registers = [0, 1, 2, 3, 16, 17].map(|n: usize| frame.x[n]);
        if frame.class() == SVC && frame.esr & 0xffff == DONE {
            return (registers, None);
        }
        if !mended(&frame) {
            return (registers, Some((frame.esr, frame.elr, frame.far)));
        }
    }
}

/// Writes 8 bytes that somebody may read by an address without the caches.
fn put(at: u64, value: u64) {
    let at = reach::<u64>(at);
    // SAFETY: memory from `fresh`.
    unsafe { at.write_volatile(value) };
    // SAFETY: changes no contents.
    unsafe { asm!("dc civac, {at}", "dsb ish", at = in(reg) at) };
}

fn put_code(at: u64, word: u32) {
    let at = reach::<u32>(at);
    // SAFETY: memory from `fresh`.
    unsafe { at.write_volatile(word) };
    // SAFETY: changes no contents.
    unsafe {
        asm!("dc cvau, {at}", "dsb ish", "ic ivau, {at}", "dsb ish", "isb", at = in(reg) at);
    }
}

/// `movz w0, #n`, the third word of a function.
fn number(n: u16) -> u32 {
    0x5280_0000 | u32::from(n) << 5
}

struct Model {
    random: Random,
    /// The tables of each place, and which one is there.
    tables: [[u64; FRAMES]; 2],
    values: [[[u64; 2 * SLOTS]; FRAMES]; 2],
    table: [usize; 2],
    /// Two pages of functions, what each gives, and which page is where.
    functions: [u64; 2],
    numbers: [[u16; COUNT]; 2],
    page: [usize; 2],
    top_byte_ignored: bool,
}

impl Model {
    fn new() -> Model {
        let code = fresh(2);
        for number in 0..SHAPES {
            for slot in 0..SLOTS {
                if number == CUT && slot > 0 {
                    continue;
                }
                let at = stub_at(number, slot);
                for (at, step) in (at..).step_by(4).zip(shape(number, slot)) {
                    put_code(code + at, word(step, at));
                }
            }
        }
        // svc #0xfff
        put_code(code + BACK, 0xd401_ffe1);
        let mut model = Model {
            random: Random(0x1234_5678_9abc_def1),
            tables: [[0; FRAMES]; 2].map(|all| all.map(|_: u64| fresh(1))),
            values: [[[0; 2 * SLOTS]; FRAMES]; 2],
            table: [0; 2],
            functions: [fresh(1), fresh(1)],
            numbers: [[0; COUNT]; 2],
            page: [0; 2],
            top_byte_ignored: false,
        };
        for page in 0..2 {
            for function in 0..COUNT {
                let at = model.functions[page] + 16 * function as u64;
                // adr x3, . ; mrs x2, nzcv ; ret
                put_code(at, 0x1000_0003);
                put_code(at + 4, 0xd53b_4202);
                put_code(at + 12, 0xd65f_03c0);
                model.renumber(page, function);
            }
        }
        for place in 0..2 {
            for frame in 0..FRAMES {
                (0..2 * SLOTS).for_each(|slot| model.point(place, frame, slot));
            }
            exchange(place, STUBS, code | CODE);
            exchange(place, BEHIND, (code + PAGE) | CODE);
            exchange(place, POINTERS, model.tables[place][0] | DATA | NORMAL);
            exchange(place, FUNCTIONS, model.functions[0] | CODE);
        }
        model
    }

    fn below(&mut self, n: usize) -> u64 {
        self.random.below(n) as u64
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.random.below(n) == 0
    }

    fn renumber(&mut self, page: usize, function: usize) {
        let n = self.below(1 << 16) as u16;
        self.numbers[page][function] = n;
        put_code(self.functions[page] + 16 * function as u64 + 8, number(n));
    }

    /// A pointer to a function, or seldom to somewhere inside.
    fn good(&mut self) -> u64 {
        let place = self.random.below(2);
        let within = if self.one_in(4) { self.below(4) } else { 0 };
        page_at(place, FUNCTIONS) + 16 * self.below(COUNT) + 4 * within
    }

    fn pointer(&mut self) -> u64 {
        let good = self.good();
        let place = PLACES[self.random.below(2)];
        let any = 4 * self.below(1000);
        match self.below(24) {
            0 => place + NOWHERE + any,
            1 => place + POINTERS as u64 * PAGE + any,
            2 => good + 1 + self.below(3),
            3 => good | 1 << 50,
            4 => HIGH + (0x70 << 32) + any,
            5..8 => good | self.below(256) << 56,
            _ => good,
        }
    }

    /// Another pointer or name in a table.
    fn point(&mut self, place: usize, frame: usize, slot: usize) {
        let value = if slot < SLOTS {
            self.pointer()
        } else {
            self.below(1 << 40)
        };
        self.values[place][frame][slot] = value;
        put(self.tables[place][frame] + slot_at(slot), value);
    }

    /// Something happens between two calls.
    fn change(&mut self) {
        let place = self.random.below(2);
        match self.below(16) {
            0..8 => {
                let slot = self.random.below(2 * SLOTS);
                self.point(place, self.table[place], slot);
            }
            8 | 9 => {
                let frame = self.random.below(FRAMES);
                let slot = self.random.below(2 * SLOTS);
                self.point(place, frame, slot);
                self.table[place] = frame;
                let kind = [NORMAL, NORMAL, UNCACHED, DEVICE][self.random.below(4)];
                exchange(place, POINTERS, self.tables[place][frame] | DATA | kind);
            }
            10 | 11 => {
                take(place, POINTERS);
                STUBS_GO.store(self.below(2), SeqCst);
            }
            12 => take(place, FUNCTIONS),
            13 => {
                self.page[place] ^= 1;
                exchange(place, FUNCTIONS, self.functions[self.page[place]] | CODE);
            }
            14 => {
                let (page, function) = (self.random.below(2), self.random.below(COUNT));
                self.renumber(page, function);
            }
            _ => {
                if self.one_in(4) {
                    self.top_byte_ignored ^= true;
                    set!("tcr_el1", read!("tcr_el1") ^ TOP_BYTE_IGNORED);
                    maintain!("tlbi vmalle1is");
                }
            }
        }
    }

    /// What a load gives.
    fn read(&self, at: u64) -> u64 {
        let place = usize::from(at >= PLACES[1]);
        let slot = (at - page_at(place, POINTERS) - slot_at(0)) / 8;
        self.values[place][self.table[place]][slot as usize]
    }

    /// Goes where a pointer says: what a function there leaves in the registers, or the class of the exception and the address.
    fn go(&self, to: u64, flags: u64, x: &mut Registers) -> Result<(), (u64, u64)> {
        let to = if self.top_byte_ignored {
            ((to << 8) as i64 >> 8) as u64
        } else {
            to
        };
        if !to.is_multiple_of(4) {
            return Err((0x22, to));
        }
        for place in 0..2 {
            let far = to.wrapping_sub(page_at(place, FUNCTIONS));
            let (function, word) = ((far / 16) as usize, far % 16 / 4);
            if function >= COUNT {
                continue;
            }
            if word == 0 {
                x[3] = to;
            }
            if word <= 1 {
                x[2] = flags;
            }
            if word <= 2 {
                x[0] = self.numbers[self.page[place]][function].into();
            }
            return Ok(());
        }
        Err((0x20, to))
    }

    /// What a call of a stub does from one of its steps on.
    fn run(
        &self,
        place: usize,
        steps: &[Step],
        mut flags: u64,
        mut x: Registers,
    ) -> (Registers, Option<(u64, u64)>) {
        for &step in steps {
            match step {
                Page(to) => x[index(to)] = page_at(place, POINTERS),
                Add(to, slot) => x[index(to)] += slot_at(slot),
                Load(to, by, slot) => {
                    let at = x[index(by)] + slot.map_or(0, slot_at);
                    x[index(to)] = self.read(at);
                }
                Go(to, _) => {
                    let went = self.go(x[index(to)], flags, &mut x);
                    return (x, went.err());
                }
                Call(to, _) => {
                    if let Err(why) = self.go(x[index(to)], flags, &mut x) {
                        return (x, Some(why));
                    }
                }
                Compare => {
                    let (less, over) = (x[2] as i64).overflowing_sub(x[3] as i64);
                    let all = [less < 0, less == 0, x[2] >= x[3], over];
                    let all = all
                        .into_iter()
                        .fold(0, |all, one| all << 1 | u64::from(one));
                    flags = all << 28;
                }
                Keep => {}
                Return => break,
            }
        }
        (x, None)
    }
}

/// How often each value was seen.
struct Counts([(u64, u64); 16]);

impl Counts {
    fn add(&mut self, value: u64) {
        let has_room = |(seen, count): &&mut (u64, u64)| *seen == value || *count == 0;
        if let Some(place) = self.0.iter_mut().find(has_room) {
            *place = (value, place.1 + 1);
        }
    }
}

fn at_random(model: &mut Model, el0: bool) {
    let level = if el0 { "el0" } else { "el1" };
    let (mut good, mut wrong) = (0_u64, 0_u64);
    let mut faults = Counts([(0, 0); 16]);
    MENDED.store(0, SeqCst);
    for _ in 0..CALLS {
        for _ in 0..model.below(3) {
            model.change();
        }
        let place = model.random.below(2);
        let (number, mut slot) = (model.random.below(SHAPES), model.random.below(SLOTS));
        if number == CUT {
            slot = 0;
        }
        let steps = shape(number, slot);
        let mut given: Registers = [0; 6].map(|_: u64| model.below(1 << 40));
        // Alike, or one of them below 0.
        match model.below(4) {
            0 => given[3] = given[2],
            n => given[n as usize] |= 1 << 63,
        }
        // Some come in further on, as whoever has the registers already does.
        let mut from = 0;
        if number == 6 {
            given[X16] = model.pointer();
        } else if model.one_in(4) {
            let loads = |step: &Step| matches!(step, Load(16, ..));
            from = steps.iter().position(loads).unwrap_or(0);
            let other = page_at(model.random.below(2), POINTERS);
            if let Load(_, by, slot) = steps[from] {
                given[index(by)] = match slot {
                    Some(_) => other,
                    None => other + slot_at(model.random.below(SLOTS)),
                };
            }
            // The one that keeps its way back does that in its first step.
            if number == 7 {
                from = 0;
            } else if model.one_in(2) {
                from += 1;
                given[X16] = model.pointer();
            }
        }
        let flags = model.below(16) << 28;
        let to = PLACES[place] + stub_at(number, slot) + 4 * from as u64;
        for _ in 0..=model.below(4) {
            let (registers, fault) = call(el0, to, flags, given);
            let (its, expected) = model.run(place, &steps[from..], flags, given);
            let is_right = match (fault, expected) {
                (None, None) => true,
                (Some((esr, elr, far)), Some((class, at))) => {
                    faults.add(esr);
                    // A fetch at EL1 has a class of its own.
                    let class = class + u64::from(class == 0x20 && !el0);
                    esr >> 26 == class && [elr, far] == [at; 2]
                }
                _ => false,
            };
            if is_right && registers == its {
                good += 1;
                continue;
            }
            wrong += 1;
            if wrong <= 4 {
                say!("{level}: stub {number} at {to:x}, given {given:x?}, flags {flags:x}:");
                say!("  {registers:x?}, {fault:x?}");
                say!("  is to be {its:x?}, {expected:x?}");
            }
        }
    }
    say!("{level}: {good} calls well, {wrong} not");
    for (esr, count) in faults.0.into_iter().filter(|(_, count)| *count > 0) {
        say!("{level}: esr {esr:08x} from {count} of them");
    }
    let mended = MENDED.load(SeqCst);
    say!("{level}: {mended} times a page was there again behind a fault");
}

/// The physical address of the pointer that another vCPU writes, how many it has written, and how many have been met.
static WRITTEN_AT: AtomicU64 = AtomicU64::new(0);
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static MET: AtomicU64 = AtomicU64::new(0);

fn handed(n: u64) -> u64 {
    page_at(0, FUNCTIONS) + n % COUNT as u64 * 16
}

pub(crate) fn other() -> ! {
    let at = reach::<u64>(WRITTEN_AT.load(SeqCst));
    for n in 1..=2 * HANDED {
        while n > MET.load(Acquire) + AHEAD {
            spin_loop();
        }
        // SAFETY: a pointer in a table of ours, and nobody has a reference to it.
        unsafe { at.write_volatile(handed(n)) };
        WRITTEN.store(n, Release);
    }
    cpu_off();
}

/// Calls the stubs of a pointer that another vCPU writes.
fn by_another(el0: bool) {
    let level = if el0 { "el0" } else { "el1" };
    let end = HANDED * (1 + u64::from(el0));
    let mut wrong = 0_u64;
    for round in 0_usize.. {
        let number = [0, 1, 2, 3, 4, 5, 7, 8][round % 8];
        let least = WRITTEN.load(Acquire);
        let (registers, fault) = call(el0, PLACES[0] + stub_at(number, 0), 0, [0; 6]);
        // The next one may be there before it is told.
        let most = WRITTEN.load(Acquire) + 1;
        let is_one = (least..=most).any(|n| handed(n) == registers[3]);
        if fault.is_some() || !is_one {
            wrong += 1;
            if wrong <= 4 {
                say!(
                    "{level}: stub {number}: {registers:x?}, {fault:x?}, between {least} and {most}"
                );
            }
        }
        MET.store(least, Release);
        if least >= end {
            break;
        }
    }
    say!("{level}: {wrong} calls went by a pointer from before the one that was told of");
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let low = Tables::new(Granule::K16);
    use_low(low.root);
    ROOT.store(low.root, SeqCst);
    let mut model = Model::new();
    hook(Some(at_el1));
    for el0 in [false, true] {
        at_random(&mut model, el0);
    }
    // For the other vCPU, all is as it was at first.
    STUBS_GO.store(0, SeqCst);
    for place in 0..2 {
        exchange(place, POINTERS, model.tables[place][0] | DATA | NORMAL);
        exchange(place, FUNCTIONS, model.functions[0] | CODE);
    }
    let pointer = model.tables[0][0] + slot_at(0);
    put(pointer, handed(0));
    WRITTEN_AT.store(pointer, SeqCst);
    start(1);
    for el0 in [false, true] {
        by_another(el0);
    }
    hook(None);
}
