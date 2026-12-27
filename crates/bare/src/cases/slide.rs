//! A program begins again and again, each time at other addresses, as systems do so that nobody can guess them: its pages of code
//! are the same memory. One vCPU does so with a program of its own, and then all four at once, each with its own.
//!
//! On a real chip the code is in the caches, and a page costs what a walk to it takes. A machine that keeps translated code by its
//! address has to move what it has, or to make it once more.
use core::array::from_fn;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cases::common::{
    DATA, END, Line, PAGE, Program, TEXT, branch, frame_of, run_el0, together,
};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, use_low};
use crate::psci::cpu_off;

const CPUS: u64 = 4;
/// The program's pages of code.
const PAGES: usize = 32;
/// Pieces of a page, each of which goes on to the next by a branch.
const PIECES: usize = 32;
const WORDS: usize = 12;
const ROUNDS: usize = 60;
/// Those that are in no sample.
const WARM: usize = 8;
/// The program begins at one of so many pages of its 32 MiB.
const PLACES: u64 = 1500;

static GOES: Line = Line::new();
static DONE: Line = Line::new();

/// The page's code: each piece reads a number, which is 0, and leaves the page if it isn't, and the last one goes on to the next page.
fn page(at: usize) -> [u32; PIECES * WORDS] {
    from_fn(|n| match (n / WORDS, n % WORDS) {
        (_, 0) => 0xf940_0022, // ldr x2, [x1]
        (_, 1) => 0xb400_0042, // cbz x2, over the next
        (_, 2) => END,
        (_, 11) if n + 1 < PIECES * WORDS => branch(false, 4),
        (_, 11) if at + 1 < PAGES => branch(false, PAGE as i64 - n as i64 * 4),
        (_, 11) => END,
        _ => 0x9100_0400, // add x0, x0, #1
    })
}

/// Each vCPU's program: where its entries of the last level begin, and its pages' entries.
struct Own {
    program: AtomicU64,
    entries: AtomicU64,
    pages: [AtomicU64; PAGES],
}
static OWN: [Own; CPUS as usize] = [const {
    Own {
        program: AtomicU64::new(0),
        entries: AtomicU64::new(0),
        pages: [const { AtomicU64::new(0) }; PAGES],
    }
}; CPUS as usize];

/// By the first vCPU, as it alone takes memory.
fn get_ready(cpu: usize) {
    let own = &OWN[cpu];
    let program = Program::new(cpu as u64 + 1);
    program.data(DATA, fresh(1));
    for (at, entry) in own.pages.iter().enumerate() {
        program.code(TEXT, frame_of(0, &page(at)));
        // SAFETY: the entry that was written just now.
        entry.store(unsafe { program.entry(TEXT).read_volatile() }, SeqCst);
    }
    own.entries.store(program.entry(TEXT) as u64, SeqCst);
    own.program.store(program.root(), SeqCst);
    put(cpu, 0, |_| 0);
}

/// Writes the entries of the program's pages, when it begins at that page of its 32 MiB.
fn put(cpu: usize, first: u64, entry: impl Fn(usize) -> u64) {
    let entries = OWN[cpu].entries.load(SeqCst) as *mut u64;
    for at in 0..PAGES {
        // SAFETY: within the program's table of the last level, which has 2048 entries.
        let place = unsafe { entries.add(first as usize + at) };
        // SAFETY: as above, and only this vCPU's walks read it, or none yet.
        unsafe { place.write_volatile(entry(at)) };
    }
    // SAFETY: only waits for these stores.
    unsafe { core::arch::asm!("dsb ishst", "isb") };
}

/// The program begins, runs and ends. Gives the ticks of its run.
fn once(cpu: usize, turn: u64) -> u64 {
    let first = turn * 0x9e37_79b9 % PLACES;
    put(cpu, first, |at| OWN[cpu].pages[at].load(SeqCst));
    let since = now();
    let sum = run_el0(TEXT + first * PAGE, 0, DATA);
    let ticks = now() - since;
    if sum != (PAGES * PIECES * (WORDS - 4)) as u64 {
        say!("the program went wrong: {sum}");
        crate::psci::off();
    }
    put(cpu, first, |_| 0);
    maintain!("tlbi aside1is", (cpu as u64 + 1) << 48);
    ticks
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    (0..CPUS as usize).for_each(get_ready);
    use_low(OWN[0].program.load(SeqCst));
    together(CPUS);
    let mut turns = 0..;
    for (name, goes) in [("a page, alone", 0), ("a page, 4 at once", 1)] {
        GOES.set(goes);
        for turn in turns.by_ref().take(WARM) {
            once(0, turn);
        }
        let mut samples = Samples::begin(name);
        for turn in turns.by_ref().take(ROUNDS) {
            samples.add(once(0, turn), PAGES as u64);
        }
        samples.tell();
    }
    GOES.set(2);
    DONE.wait_for(|done| done == CPUS - 1);
}

pub(crate) fn other(cpu: usize) -> ! {
    use_low(OWN[cpu].program.load(SeqCst));
    let mut turn = 0;
    while GOES.wait_for(|goes| goes > 0) == 1 {
        turn += 1;
        once(cpu, turn);
    }
    DONE.add(1);
    cpu_off()
}
