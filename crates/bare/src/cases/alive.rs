//! A browser, or another large program that runs as many processes at once: each has the same 2,000 pages of code, in the same memory,
//! at an address of its own. Up to 40 are there together. What a page costs as one more begins, what it costs as each runs again in
//! turn, and what it costs as one ends beside the others and another begins at other addresses.
//!
//! On a real chip each finds the code in the caches. A machine that keeps translated code by its address has to make, or to copy, it for
//! each, and keeps it as often. `slide` has a page for one program at a time.
use core::array::from_fn;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cases::common::{DATA, END, PAGE, Program, TEXT, branch, frame_of, run_el0};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};

/// Pages of code of each.
const PAGES: usize = 2000;
const PROGRAMS: usize = 40;
/// Pieces of a page, each of which goes on to the next by a branch.
const PIECES: usize = 8;
const WORDS: usize = 12;
/// Each begins at one of so many pages.
const PLACES: u64 = 3 * 2048;
/// So many end, and another one begins in place of each.
const FOLLOW: u64 = 10;

/// Where the pages are.
static FRAMES: [AtomicU64; PAGES] = [const { AtomicU64::new(0) }; PAGES];

/// The page's code: each piece reads a number, which is 0, and leaves the page if it isn't, and the last one goes on to the next page. No other
/// page has the same words.
fn page(at: usize) -> [u32; PIECES * WORDS] {
    from_fn(|n| match (n / WORDS, n % WORDS) {
        (_, 0) => 0xf940_0022, // ldr x2, [x1]
        (_, 1) => 0xb400_0042, // cbz x2, over the next
        (_, 2) => END,
        (_, 3) => 0xd280_0003 | (at as u32) << 5, // movz x3, #at
        (_, 11) if n + 1 < PIECES * WORDS => branch(false, 4),
        (_, 11) if at + 1 < PAGES => branch(false, PAGE as i64 - n as i64 * 4),
        (_, 11) => END,
        _ => 0x9100_0400, // add x0, x0, #1
    })
}

/// One of the processes, and the page of the addresses at which it begins.
#[derive(Clone, Copy)]
struct Process {
    program: Program,
    asid: u64,
    first: u64,
}

impl Process {
    fn new(number: usize, data: u64) -> Process {
        let asid = number as u64 + 1;
        let program = Program::new(asid);
        program.data(DATA, data);
        let process = Process {
            program,
            asid,
            first: place(asid),
        };
        process.map();
        process
    }

    fn va(&self, at: usize) -> u64 {
        TEXT + (self.first + at as u64) * PAGE
    }

    fn map(&self) {
        for (at, frame) in FRAMES.iter().enumerate() {
            self.program.code(self.va(at), frame.load(SeqCst));
        }
        wait_for_stores();
    }

    /// It ends, and another one with its number begins elsewhere.
    fn follow(&mut self, turn: u64) {
        for at in 0..PAGES {
            // SAFETY: an entry of its own tables, whose program doesn't run.
            unsafe { self.program.entry(self.va(at)).write_volatile(0) };
        }
        wait_for_stores();
        maintain!("tlbi aside1is", self.asid << 48);
        self.first = place(PROGRAMS as u64 + turn);
        self.map();
    }

    /// Runs all its pages once. Gives the ticks.
    fn run(&self) -> u64 {
        self.program.go();
        let since = now();
        let sum = run_el0(self.va(0), 0, DATA);
        let ticks = now() - since;
        if sum != (PAGES * PIECES * (WORDS - 5)) as u64 {
            say!("the program went wrong: {sum}");
            crate::psci::off();
        }
        ticks
    }
}

/// Where the program of a turn begins.
const fn place(turn: u64) -> u64 {
    turn * 0x9e37_79b9 % PLACES
}

fn wait_for_stores() {
    // SAFETY: only waits for the stores to the tables.
    unsafe { core::arch::asm!("dsb ishst", "isb") };
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// How often each of these runs once, one after the other.
fn sample(name: &'static str, processes: &[Process]) {
    let mut samples = Samples::begin(name);
    for process in processes {
        samples.add(process.run(), PAGES as u64);
    }
    samples.tell();
}

extern "C" fn main() {
    for (at, frame) in FRAMES.iter().enumerate() {
        frame.store(frame_of(0, &page(at)), SeqCst);
    }
    let data = fresh(1);
    let mut processes: [Process; PROGRAMS] = from_fn(|number| Process::new(number, data));
    processes[0].program.go_first();
    sample("the first begins", &processes[..1]);
    sample("the first runs again", &processes[..1]);
    sample("9 more begin", &processes[1..10]);
    sample("10 run in turn", &processes[..10]);
    follow("one follows beside 9", &mut processes[..10], 0);
    sample("30 more begin", &processes[10..]);
    sample("40 run in turn", &processes);
    follow("one follows beside 39", &mut processes, FOLLOW);
}

/// One after the other ends, and another one begins.
fn follow(name: &'static str, processes: &mut [Process], from: u64) {
    let mut samples = Samples::begin(name);
    let count = processes.len();
    for turn in from..from + FOLLOW {
        let process = &mut processes[turn as usize * 7 % count];
        process.follow(turn);
        samples.add(process.run(), PAGES as u64);
    }
    samples.tell();
}
