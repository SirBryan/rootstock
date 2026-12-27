//! Ways back to a program, to a place in the middle of its code where a fault or an interrupt stopped it. Such a place is
//! seldom one that jumps lead to, so the monitor's table for jumps does not have it, and with as much code as a desktop runs that table
//! could not hold them all: 1.3 million places in 40,000 pages. What is kept about each page and its units has to be asked,
//! which is far more than the CPU's caches hold.
//!
//! Eight vCPUs do the same at once, each at places of its own choice. Between two ways back each reads other memory, about as much
//! as a system's code does in the 26 us between two of them while people log in, so that what one way back read
//! is not at hand for the next one.
use core::hint::spin_loop;

use bare::{FAR, FAR_LEN};

use crate::cases::common::{
    DATA, END, Line, PAGE, Program, RUN, TEXT, first, run_el0, together, write,
};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};
use crate::psci::cpu_off;

const CPUS: u64 = 8;
const PAGES: u64 = 40_000;
const PLACES: u64 = 32;
/// So many pages lie where one has code: the libraries of a system are never all in use.
const APART: u64 = 4;
/// Frames of the code. A page's units are kept by its address too, so a frame may be many pages.
const FRAMES: u64 = 64;
/// Lines of other memory between two ways back.
const LINES: u64 = 120;
/// Ways back in a sample.
const STEPS: u64 = 1 << 14;
const TIMES: usize = 12;

/// What runs at a place.
const PLACE: [u32; 3] = [
    0x8b01_0000, // add x0, x0, x1
    0xca40_0c00, // eor x0, x0, x0, lsr #3
    END,
];

static ROOT: Line = Line::new();
/// The part that all vCPUs are in, and how many are ready for it.
static PART: Line = Line::new();
static READY: Line = Line::new();

/// Numbers that look like chance.
struct Chance(u64);
impl Chance {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32
    }

    /// One of so many. Half are among the first eighth.
    fn of(&mut self, count: u64) -> u64 {
        const ONE: u64 = 1 << 20;
        let part = self.next() % ONE;
        (part * part / ONE * part / ONE * count / ONE + self.next() % (count / 64 + 1)) % count
    }
}

/// A place's address by its number. Pages far apart have numbers beside each other.
fn place(n: u64) -> u64 {
    let n = n.wrapping_mul(0x9e37_79b1) % (PAGES * PLACES);
    let (page, at) = (n / PLACES, n % PLACES);
    TEXT + page * APART * PAGE + word(page % FRAMES, at) * 4
}

/// The word of a place in a frame.
const fn word(frame: u64, at: u64) -> u64 {
    at * (PAGE / 4 / PLACES) + frame * 7 % 100
}

/// What each vCPU does in a part.
struct Step {
    chance: Chance,
    sum: u64,
}
impl Step {
    /// Goes to a place, and says how long that took to the call that ends it. What it reads then is not in the time.
    fn go(&mut self, places: u64, lines: u64) -> u64 {
        let to = place(self.chance.of(places));
        let since = now();
        self.sum = run_el0(to, self.sum, 1);
        let took = now() - since;
        for _ in 0..lines {
            let at = self.chance.next() * 64 % FAR_LEN;
            // SAFETY: memory that nobody writes.
            self.sum ^= unsafe { ((DATA + at) as *const u64).read_volatile() };
        }
        took
    }
}

/// How many places, and how many lines between: parts 1 to 3.
const PARTS: [(&str, u64, u64); 3] = [
    ("back to one of 256 places, nothing between", 256, 0),
    (
        "back to one of 256 places, 120 lines read between",
        256,
        LINES,
    ),
    (
        "back to one of 1.3 million places, 120 lines read between",
        PAGES * PLACES,
        LINES,
    ),
];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let program = Program::new(1);
    let text = fresh(FRAMES);
    for frame in 0..FRAMES {
        for at in 0..PLACES {
            write(text + frame * PAGE + 4 * word(frame, at), &PLACE);
        }
    }
    maintain!("ic ialluis");
    for page in 0..PAGES {
        program.code(TEXT + page * APART * PAGE, text + page % FRAMES * PAGE);
    }
    const { assert!(PAGES * APART * PAGE < 128 * RUN) };
    for at in (0..FAR_LEN).step_by(RUN as usize) {
        program.kernels(DATA + at, FAR + at);
    }
    program.go_first();
    for at in (0..FAR_LEN).step_by(4096) {
        // Before that a host may have one page of zeros for all.
        // SAFETY: memory of the case's own.
        unsafe { ((DATA + at) as *mut u64).write_volatile(at) };
    }
    ROOT.set(program.root());
    together(CPUS);
    let mut step = begin(0);
    READY.wait_for(|ready| ready == CPUS);
    for (part, (name, places, lines)) in (1..).zip(PARTS) {
        PART.set(part);
        (0..STEPS).for_each(|_| _ = step.go(places, lines));
        let mut samples = Samples::begin(name);
        for _ in 0..TIMES {
            samples.add((0..STEPS).map(|_| step.go(places, lines)).sum(), STEPS);
        }
        samples.tell();
    }
    PART.set(PARTS.len() as u64 + 1);
    READY.wait_for(|ready| ready == 1);
}

/// Goes to places of every page once, so that this vCPU knows them all, and all vCPUs together to every place.
fn begin(cpu: u64) -> Step {
    for page in 0..PAGES {
        for at in (0..PLACES).skip(cpu as usize).step_by(CPUS as usize) {
            run_el0(
                TEXT + page * APART * PAGE + word(page % FRAMES, at) * 4,
                0,
                1,
            );
        }
    }
    READY.add(1);
    Step {
        chance: Chance(0x9e37_79b9_7f4a_7c15 ^ cpu << 40),
        sum: 0,
    }
}

pub(crate) fn other(cpu: usize) -> ! {
    first(ROOT.get());
    let mut step = begin(cpu as u64);
    loop {
        match (PART.get() as usize).checked_sub(1) {
            None => spin_loop(),
            Some(part) => match PARTS.get(part) {
                Some(&(_, places, lines)) => (0..64).for_each(|_| _ = step.go(places, lines)),
                None => break,
            },
        }
    }
    READY.add(u64::MAX);
    cpu_off()
}
