//! Code that three vCPUs run all the time while its page, or its bytes, become others.
//!
//! The code gives two numbers and jumps to a second page and back in between. That page never changes. Once
//! a change is announced, both numbers are the new ones, until the next change begins.
//!
//! Then the three are in a loop that has no end, until its code gets one, or goes.
//!
//! **Choices.** The first vCPU changes instructions that others may be running, which ARM only defines for a
//! few. What they get meanwhile is not looked at.
use core::arch::asm;
use core::array;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cpu::{DONE, Frame, SVC, enter, hook, step_over, user};
use crate::mmu::{Granule, HIGH, MEMORY, NOT_GLOBAL, Tables, USER, climb, fresh, reach, use_low};
use crate::programs::{EFFORT, each_took, now};
use crate::psci::cpu_off;

const CPUS: usize = bare::RACERS;
const ROUNDS: u64 = 600;
const LOW: u64 = 0x10_0000_0000;
/// Behind the memory, where the high half has nothing.
const FREE: u64 = HIGH + 0x10_0000_0000;
const PAGE: u64 = 1 << 14;
/// The same pages again, but global, and the first again for EL0.
const GLOBAL: u64 = LOW + 4 * PAGE;
const USERS: u64 = LOW + 8 * PAGE;
/// How the two pages lie in memory: the code is not at its page's start, so that its lines are not either.
const AT: u64 = 0x1040;
/// EL0's code in the same page.
const USERS_AT: u64 = 0x2000;

/// The number that every vCPU has in TPIDR_EL0. Code that reads it there may be done otherwise than code that needs
/// nothing but the CPU.
const IN_REGISTER: u64 = 4003;
/// The loop in the same page.
const LOOP_AT: u64 = 0x3000;

const RET: u32 = 0xd65f_03c0;
/// `mov w0, #n`.
fn first(n: u64) -> u32 {
    0x5280_0000 | (n as u32 & 0xffff) << 5
}
/// `mov w1, #n`.
fn second(n: u64) -> u32 {
    first(n) | 1
}
const NOP: u32 = 0xd503_201f;
/// `ldadd x0, x1, [x2]`, which some CPUs lack.
const ADD: u32 = 0xf820_0041;
/// `b` by so many bytes.
fn branch(bytes: i64) -> u32 {
    0x1400_0000 | (bytes / 4) as u32 & 0x03ff_ffff
}

/// A number on cache lines of its own.
#[repr(align(128))]
struct Line(AtomicU64);
impl Line {
    const fn new() -> Line {
        Line(AtomicU64::new(0))
    }
    fn get(&self) -> u64 {
        self.0.load(SeqCst)
    }
    fn set(&self, value: u64) {
        self.0.store(value, SeqCst);
    }
    fn add(&self) {
        self.0.fetch_add(1, SeqCst);
    }
}

/// What the others do now, in the last three bits, and which step this is, in the others.
static STEP: Line = Line::new();
const NOTHING: u64 = 0;
const CALL: u64 = 1;
const SWITCH: u64 = 2;
const END: u64 = 3;
const LOOP: u64 = 4;
/// The code, and the two sets of tables for the low half, which have other pages for it.
static CODE: Line = Line::new();
static ROOTS: [Line; 2] = [const { Line::new() }; 2];
/// What goes on from tables to tables: a place in the list of `main`.
static KIND: Line = Line::new();
/// The last change that began, the last that was announced, and the number that it gives.
static BEGUN: Line = Line::new();
static ANNOUNCED: Line = Line::new();
static NUMBER: Line = Line::new();
/// Calls of each vCPU that count, how many gave something else, and how many faulted.
static CALLS: [Line; CPUS] = [const { Line::new() }; CPUS];
static OLD: Line = Line::new();
static FAULTS: Line = Line::new();
static LEFT: Line = Line::new();
/// What the loop of each vCPU adds to.
static ADDED: [Line; CPUS] = [const { Line::new() }; CPUS];
/// When the others began, by the counter.
static START: Line = Line::new();

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

fn rounds() -> u64 {
    ROUNDS * EFFORT.load(SeqCst)
}

/// Writes one word of a page and nothing else.
fn put(frame: u64, at: u64, word: u32) {
    // SAFETY: a page of ours.
    unsafe { reach::<u32>(frame + at).write_volatile(word) };
}

/// The two numbers of the code in this frame.
fn number(frame: u64, n: u64) {
    /// `mrs x1, tpidr_el0`.
    const READ: u32 = 0xd53b_d041;
    put(frame, AT, first(n));
    // On another line than the first.
    let second = if n == IN_REGISTER { READ } else { second(n) };
    put(frame, AT + 64, second);
}

/// Tells of code that changed in this frame, by the address that reaches all memory.
fn announce(frame: u64) {
    for line in [AT, AT + 64] {
        maintain!("dc cvau", reach::<u8>(frame + line) as u64);
        maintain!("ic ivau", reach::<u8>(frame + line) as u64);
    }
}

extern "C" fn main() {
    let lows = [Tables::new(Granule::K16), Tables::new(Granule::K16)];
    let high = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_f000,
    };
    use_low(lows[0].root);
    hook(Some(faulted));
    let frames = [fresh(1), fresh(1)];
    let still = fresh(1);
    let back = AT + 64;
    for (n, frame) in (1..).zip(frames) {
        number(frame, n);
        put(frame, AT + 4, branch((PAGE + AT) as i64 - (AT + 4) as i64));
        put(frame, back + 4, RET);
        let users = [
            0x9400_0003, // bl 3
            first(n),
            0xd401_ffe1, // svc #0xfff
            0xd400_0021, // svc #1
            RET,
        ];
        for (at, word) in (USERS_AT..).step_by(4).zip(users) {
            put(frame, at, word);
        }
        maintain!("dc cvau", reach::<u8>(frame + USERS_AT) as u64);
        announce(frame);
    }
    put(still, AT, branch(back as i64 - (PAGE + AT) as i64));
    announce(still);
    for (low, (root, frame)) in lows.iter().zip(ROOTS.iter().zip(frames)) {
        root.set(low.root);
        low.map(LOW, 3, frame, MEMORY | NOT_GLOBAL);
        low.map(LOW + PAGE, 3, still, MEMORY | NOT_GLOBAL);
        low.map(GLOBAL, 3, frame, MEMORY);
        low.map(GLOBAL + PAGE, 3, still, MEMORY);
        low.map(USERS, 3, frame, MEMORY | NOT_GLOBAL | USER);
    }
    high.map(FREE + PAGE, 3, still, MEMORY);
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    for (name, tables, va, bits) in [
        ("the high half", &high, FREE, MEMORY),
        ("the low half", &lows[0], LOW, MEMORY | NOT_GLOBAL),
    ] {
        begin(CALL, va + AT);
        for n in 1..=rounds() {
            BEGUN.set(n);
            let page = (va >> 12) & ((1 << 44) - 1);
            tables.set(va, 3, 0);
            match n % 4 {
                0 => maintain!("tlbi vaae1is", page),
                1 => maintain!("tlbi vae1is", page),
                2 => maintain!("tlbi vaale1is", page),
                _ => maintain!("tlbi vmalle1is"),
            }
            tables.map(va, 3, frames[n as usize % 2], bits);
            tell(n, 1 + n % 2);
        }
        end(&format_args!("another page in {name}"));

        let frame = frames[rounds() as usize % 2];
        begin(CALL, va + AT);
        for n in 1..=rounds() {
            BEGUN.set(n);
            // Every other time it stays as it was, and some times it only was something else meanwhile.
            let value = if n / 2 % 5 == 0 {
                IN_REGISTER
            } else {
                3 + n / 2 % 4000
            };
            match n % 8 {
                3 => number(frame, 0xfff),
                6 => number(frame, IN_REGISTER),
                _ => {}
            }
            number(frame, value);
            announce(frame);
            tell(n, value);
        }
        end(&format_args!("other code in {name}"));
        for (n, frame) in (1..).zip(frames) {
            number(frame, n);
            announce(frame);
        }
    }
    // Each vCPU goes from one set of tables to the other and back.
    lows[0].map(LOW, 3, frames[0], MEMORY | NOT_GLOBAL);
    maintain!("tlbi vmalle1is");
    for (kind, name) in (0..).zip([
        "other tables with the same ASID",
        "other tables with another ASID",
        "other tables, global pages",
        "a return into other tables",
    ]) {
        KIND.set(kind);
        begin(SWITCH, 0);
        switch(0, kind);
        // One that had no CPU all the while has yet to see that it was to do the same.
        wait_for_others();
        end(&format_args!("{name}"));
    }
    change_global_page(&lows, frames);
    leave_loops(&lows[0], frames);
    next(END);
}

/// A page that two programs share, as each has it as global in tables of its own, becomes another one. A `TLBI` for its
/// address, or for a range with it, drops it for both, whatever ASID it names.
fn change_global_page(lows: &[Tables; 2], frames: [u64; 2]) {
    let looks_like = |number: u64| {
        // SAFETY: the page of the code, which is mapped.
        let word = unsafe { ((GLOBAL + AT) as *const u32).read_volatile() };
        word == first(number) && call(GLOBAL + AT) == Some([number; 2])
    };
    let map = |frame| {
        for low in lows {
            low.map(GLOBAL, 3, frame, MEMORY);
        }
    };
    for low in lows {
        low.set(GLOBAL, 3, 0);
    }
    maintain!("tlbi vmalle1is");
    map(frames[0]);
    let mut old = 0;
    for n in 1..=rounds() {
        // Both have used the page, and one of them is there still.
        for which in [n % 2, 1 - n % 2] {
            enter_tables(which as usize, 1 + which);
            old += u64::from(!looks_like(1 + (n - 1) % 2));
        }
        for low in lows {
            low.set(GLOBAL, 3, 0);
        }
        // The ASID of the one, of the other, and of neither.
        let page = GLOBAL >> 12 | (1 + n % 3) << 48;
        if n / 3 % 2 == 0 {
            maintain!("tlbi vae1is", page);
        } else {
            // macOS has this for all its libraries again and again: here 2 MiB with the page.
            let pages = (1 + n % 3) << 48 | 2 << 46 | 1 << 44 | 1 << 39 | GLOBAL >> 14;
            maintain!(".arch_extension tlb-rmi\ntlbi rvae1is", pages);
        }
        map(frames[n as usize % 2]);
        for which in [1 - n % 2, n % 2] {
            enter_tables(which as usize, 1 + which);
            old += u64::from(!looks_like(1 + n % 2));
        }
    }
    enter_tables(0, 0);
    maintain!("tlbi vmalle1is");
    say!(
        "a global page becomes another by any ASID, named alone or in a range: {old} times the old one"
    );
}

/// Has the others go into a loop, and ends it for them: its last word becomes another, or its page.
fn leave_loops(tables: &Tables, frames: [u64; 2]) {
    let [frame, open] = frames;
    let last = LOOP_AT + 4;
    let end_it = |word| {
        put(frame, last, word);
        maintain!("dc cvau", reach::<u8>(frame + last) as u64);
    };
    for (frame, last_word) in [(frame, branch(-4)), (open, NOP)] {
        put(frame, LOOP_AT, ADD);
        put(frame, last, last_word);
        put(frame, last + 4, RET);
        maintain!("dc cvau", reach::<u8>(frame + LOOP_AT) as u64);
    }
    maintain!("ic ialluis");
    let page = LOW >> 12;
    for (kind, name) in (0..).zip([
        "its line is dropped",
        "all code is dropped",
        "its page goes",
        "its page becomes another",
    ]) {
        KIND.set(kind);
        begin(LOOP, LOW + LOOP_AT);
        for n in 1..=rounds() {
            ANNOUNCED.set(n);
            // All are in the loop.
            let before = array::from_fn::<_, { CPUS - 1 }, _>(|n| ADDED[n + 1].get());
            while (1..CPUS).any(|cpu| ADDED[cpu].get() < before[cpu - 1] + 20) {
                spin_loop();
            }
            match kind {
                0 => {
                    end_it(NOP);
                    maintain!("ic ivau", reach::<u8>(frame + last) as u64);
                }
                1 => {
                    end_it(NOP);
                    maintain!("ic ialluis");
                }
                2 => {
                    tables.set(LOW, 3, 0);
                    maintain!("tlbi vaae1is", page);
                }
                _ => {
                    tables.set(LOW, 3, 0);
                    maintain!("tlbi vmalle1is");
                    tables.map(LOW, 3, open, MEMORY | NOT_GLOBAL);
                }
            }
            while (1..CPUS).any(|cpu| CALLS[cpu].get() != n) {
                spin_loop();
            }
            // As it was, for the next time.
            if kind < 2 {
                end_it(branch(-4));
                maintain!("ic ivau", reach::<u8>(frame + last) as u64);
            } else {
                tables.set(LOW, 3, 0);
                maintain!("tlbi vaae1is", page);
                tables.map(LOW, 3, frame, MEMORY | NOT_GLOBAL);
            }
        }
        let took = each_took(START.get(), rounds());
        next(NOTHING);
        let faults = FAULTS.get();
        let wrong = match kind {
            0 | 1 => faults,
            2 => rounds() * (CPUS as u64 - 1) - faults,
            // Between the two pages there is none.
            _ => 0,
        };
        say!("a loop without end, and {name}: {wrong} ended in another way");
        say!("# {took} ns each time");
    }
}

fn next(what: u64) {
    STEP.set(((STEP.get() >> 3) + 1) << 3 | what);
}

/// Has the others call the code at this address.
fn begin(step: u64, code: u64) {
    for line in CALLS
        .iter()
        .chain([&BEGUN, &ANNOUNCED, &OLD, &FAULTS, &LEFT])
    {
        line.set(0);
    }
    CODE.set(code);
    START.set(now());
    next(step);
}

/// Announces a change, and now and then waits until all have run what it made.
fn tell(n: u64, number: u64) {
    NUMBER.set(number);
    ANNOUNCED.set(n);
    if n % 4 == 0 {
        let before = array::from_fn::<_, { CPUS - 1 }, _>(|n| CALLS[n + 1].get());
        while (1..CPUS).any(|cpu| CALLS[cpu].get() < before[cpu - 1] + 2) {
            spin_loop();
        }
    }
}

/// Until all are done with this step.
fn wait_for_others() {
    while LEFT.get() != CPUS as u64 - 1 {
        spin_loop();
    }
}

fn end(what: &core::fmt::Arguments<'_>) {
    let took = each_took(START.get(), rounds());
    next(NOTHING);
    wait_for_others();
    say!(
        "{what}: {} calls gave another number, {} faulted",
        OLD.get(),
        FAULTS.get()
    );
    say!("# {took} ns each time");
}

/// Calls the code. Gives its two numbers, or nothing if it was not there.
fn call(code: u64) -> Option<[u64; 2]> {
    let (a, b, faulted): (u64, u64, u64);
    // SAFETY: the code writes x0 and x1 alone. If the page is not there, the handler comes back from the
    // call with x9 set.
    unsafe {
        asm!("isb", "mov x9, #0", "blr {code}", "dmb ish", code = in(reg) code, out("x0") a, out("x1") b,
            out("x9") faulted, clobber_abi("C"))
    };
    (faulted == 0).then_some([a, b])
}

/// Runs the loop until it ends. False: by a fault, as the code is not there.
fn is_left(code: u64, count: &Line) -> bool {
    let faulted: u64;
    // SAFETY: the loop adds x0 to the counter and changes x1. If its page is not there, the handler comes back from
    // the call with x9 set.
    unsafe {
        asm!("isb", "mov x9, #0", "blr {code}", code = in(reg) code, in("x0") 1, out("x1") _,
            in("x2") count.0.as_ptr(), out("x9") faulted, clobber_abi("C"))
    };
    faulted == 0
}

fn count(cpu: usize, got: Option<[u64; 2]>, number: u64) {
    match got {
        None => FAULTS.add(),
        Some(got) if got != [number; 2] => OLD.add(),
        Some(_) => {}
    }
    CALLS[cpu].add();
}

/// Goes from tables to tables again and again, as at each switch between programs. What must be forgotten
/// then, this vCPU's TLB forgets, and no other's.
fn switch(cpu: usize, kind: u64) {
    for n in 0..rounds() {
        let to = n as usize % 2;
        let number = 1 + to as u64;
        match kind {
            0 => {
                enter_tables(to, 0);
                match n % 3 {
                    0 => forget_range(LOW),
                    1 => maintain!("tlbi aside1", 0),
                    _ => maintain!("tlbi vmalle1"),
                }
                count(cpu, call(LOW + AT), number);
            }
            1 => {
                enter_tables(to, 1 + to as u64);
                count(cpu, call(LOW + AT), number);
            }
            // As with pages that all programs share, but for some that share others.
            2 => {
                enter_tables(to, 1 + to as u64);
                forget_range(GLOBAL);
                count(cpu, call(GLOBAL + AT), number);
            }
            // EL0 calls a function in one program, and comes back from it in the other.
            _ => {
                enter_tables(1 - to, 2 - to as u64);
                let mut frame = user(USERS + USERS_AT, 0, 0);
                enter(&mut frame);
                enter_tables(to, 1 + to as u64);
                enter(&mut frame);
                let ended = frame.class() == SVC && frame.esr & 0xffff == DONE;
                count(cpu, ended.then_some([frame.x[0]; 2]), number);
            }
        }
    }
    enter_tables(0, 0);
    maintain!("tlbi vmalle1");
}

fn enter_tables(which: usize, asid: u64) {
    set!("ttbr0_el1", ROOTS[which].get() | asid << 48);
}

/// Drops the two pages of 16 KiB from an address on, of all ASIDs and the global ones, on this vCPU.
fn forget_range(at: u64) {
    maintain!(".arch_extension tlb-rmi\ntlbi rvaae1", at >> 14 | 2 << 46);
}

/// Notes the fault in `x9`, and comes back from the call.
fn faulted(frame: &mut Frame) {
    frame.x[9] = 1;
    step_over(frame);
}

pub(crate) fn other(cpu: usize) -> ! {
    use_low(ROOTS[0].get());
    hook(Some(faulted));
    set!("tpidr_el0", IN_REGISTER);
    // The first may have begun by now.
    let mut done = 0;
    loop {
        let step = STEP.get();
        if step == done {
            spin_loop();
            continue;
        }
        done = step;
        match step & 7 {
            CALL => {
                while STEP.get() == step {
                    let (announced, number) = (ANNOUNCED.get(), NUMBER.get());
                    let got = call(CODE.get());
                    if announced != 0 && BEGUN.get() == announced {
                        count(cpu, got, number);
                    }
                }
            }
            SWITCH => switch(cpu, KIND.get()),
            LOOP => {
                for n in 1..=rounds() {
                    while ANNOUNCED.get() != n {
                        spin_loop();
                    }
                    if !is_left(CODE.get(), &ADDED[cpu]) {
                        FAULTS.add();
                    }
                    CALLS[cpu].add();
                }
                // `begin` of the next one waits for nobody.
                while STEP.get() == step {
                    spin_loop();
                }
            }
            END => cpu_off(),
            _ => continue,
        }
        LEFT.add();
    }
}
