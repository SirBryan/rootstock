//! A large program begins again and again, as a compiler does in a build: its pages of code are the same memory each time, and come one by
//! one, as it gets to them. It begins at the same address each time, or each time at another one, as systems do so that nobody can guess
//! them. One vCPU does so with a program of its own, and then all four at once, each with its own.
//!
//! Each piece of its code goes on in another page, so what is measured is how a machine that keeps translated code gets from one page to
//! the next again. `slide` has fewer pages, which are all there at once and hardly lead to each other.
use core::array::from_fn;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cases::common::{DATA, END, Line, PAGE, Program, TEXT, branch, frame_of, together};
use crate::cases::{Samples, now};
use crate::cpu::{DONE, SVC, enter, user};
use crate::mmu::{Granule, climb, fresh, use_low};
use crate::psci::cpu_off;

const CPUS: u64 = 4;
/// The program's pages of code.
const PAGES: usize = 256;
/// Pieces of a page. The first of each page run one after the other, then the second ones, and so on.
const PIECES: usize = 32;
const WORDS: usize = 12;
const ROUNDS: usize = 30;
/// Those that are in no sample.
const WARM: usize = 4;
/// The program begins at one of so many pages of its 32 MiB.
const PLACES: u64 = 1500;
/// The class of an instruction whose page isn't there, at EL0.
const NO_PAGE: u64 = 0x20;

static GOES: Line = Line::new();
static ENDED: Line = Line::new();

/// The page's code: each piece reads a number, which is 0, and ends if it isn't, and then goes on with that of the next page.
fn page(at: usize) -> [u32; PIECES * WORDS] {
    from_fn(|n| match (n / WORDS, n % WORDS) {
        (_, 0) => 0xf940_0022, // ldr x2, [x1]
        (_, 1) => 0xb400_0042, // cbz x2, over the next
        (_, 2) => END,
        (_, 11) if at + 1 < PAGES => branch(false, PAGE as i64 - 4 * (WORDS as i64 - 1)),
        (piece, 11) if piece + 1 < PIECES => branch(false, 4 - (PAGES as i64 - 1) * PAGE as i64),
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
    put(cpu, 0, 0);
}

/// Writes the entry of one page of the program's 32 MiB.
fn put(cpu: usize, at: u64, entry: u64) {
    let entries = OWN[cpu].entries.load(SeqCst) as *mut u64;
    // SAFETY: within the program's table of the last level, which has 2048 entries.
    let place = unsafe { entries.add(at as usize) };
    // SAFETY: as above, and only this vCPU's walks read it.
    unsafe { place.write_volatile(entry) };
}

fn wait_for_stores() {
    // SAFETY: only waits for the stores to the tables.
    unsafe { core::arch::asm!("dsb ishst", "isb") };
}

/// The program begins at that page, runs and ends. Gives the ticks of its run, with a fault for each page.
fn once(cpu: usize, first: u64) -> u64 {
    let begin = TEXT + first * PAGE;
    let since = now();
    let mut frame = user(begin, 0, DATA);
    loop {
        enter(&mut frame);
        let at = frame.far.wrapping_sub(begin) / PAGE;
        if frame.class() != NO_PAGE || at >= PAGES as u64 {
            break;
        }
        put(cpu, first + at, OWN[cpu].pages[at as usize].load(SeqCst));
        wait_for_stores();
    }
    let ticks = now() - since;
    let is_right = frame.class() == SVC && frame.esr & 0xffff == DONE;
    if !is_right || frame.x[0] != (PAGES * PIECES * (WORDS - 4)) as u64 {
        say!(
            "the program went wrong: {} at {:#x}, esr {:#x}",
            frame.x[0],
            frame.elr,
            frame.esr
        );
        crate::psci::off();
    }
    for at in 0..PAGES as u64 {
        put(cpu, first + at, 0);
    }
    wait_for_stores();
    maintain!("tlbi aside1is", (cpu as u64 + 1) << 48);
    ticks
}

/// Where it begins.
const fn first(moves: bool, turn: u64) -> u64 {
    if moves {
        turn * 0x9e37_79b9 % PLACES
    } else {
        0
    }
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    (0..CPUS as usize).for_each(get_ready);
    use_low(OWN[0].program.load(SeqCst));
    together(CPUS);
    let mut turns = 1..;
    for (name, goes, moves) in [
        ("same address, alone", 0, false),
        ("another one, alone", 0, true),
        ("same address, 4", 1, false),
        ("another one, 4", 2, true),
    ] {
        GOES.set(goes);
        for turn in turns.by_ref().take(WARM) {
            once(0, first(moves, turn));
        }
        let mut samples = Samples::begin(name);
        for turn in turns.by_ref().take(ROUNDS) {
            samples.add(once(0, first(moves, turn)), PAGES as u64);
        }
        samples.tell();
    }
    GOES.set(3);
    ENDED.wait_for(|ended| ended == CPUS - 1);
}

pub(crate) fn other(cpu: usize) -> ! {
    use_low(OWN[cpu].program.load(SeqCst));
    let mut turn = 0;
    loop {
        let goes = GOES.wait_for(|goes| goes > 0);
        if goes == 3 {
            break;
        }
        turn += 1;
        once(cpu, first(goes == 2, turn));
    }
    ENDED.add(1);
    cpu_off()
}
