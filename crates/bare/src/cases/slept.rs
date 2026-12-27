//! A vCPU sleeps while others change tables. When it wakes, it goes on in the program that it was in, whose pages are as they
//! were: once after a sleep with nobody else at work, and after a short and a long one while three vCPUs do `TLBI`s for a page that
//! nobody has, as often as macOS does them while it is busy.
//!
//! Nothing here faults on a real chip, and the pages cost it the same each time. A machine that keeps tables of its own has to
//! hear of each `TLBI` that came while a vCPU slept, or to throw all of them away.
use core::arch::asm;
use core::hint::spin_loop;

use crate::cases::common::{DATA, END, Line, PAGE, Program, TEXT, frame_of, run_el0, together};
use crate::cases::{Samples, now};
use crate::gic::{self, NONE, VIRTUAL, acknowledge, end};
use crate::mmu::{Granule, climb, fresh};
use crate::psci::cpu_off;

const CPUS: u64 = 4;
/// The program's pages, four in each 2 MiB.
const PAGES: u64 = 512;
const APART: u64 = 1 << 19;
/// `TLBI`s in a second, by all three.
const OFTEN: u64 = 15_000;
/// Sleeps in a part.
const TIMES: usize = 20;
/// What a `TLBI` for a page takes that nobody has: an ASID of nobody.
const NOWHERE: u64 = 0xf0 << 48 | DATA >> 12;

static WORKS: Line = Line::new();
static DONE: Line = Line::new();

/// Reads a word of each page: `x0` is the address of the first one, `x1` that behind the last.
const READS: [u32; 5] = [
    0xf940_0002, // ldr x2, [x0]
    0x9142_0000, // add x0, x0, #0x80, lsl #12
    0xeb01_001f, // cmp x0, x1
    0x54ff_ffa3, // b.lo, to the first
    END,
];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    gic::start();
    gic::join();
    gic::mark(gic::ENABLE, VIRTUAL);
    let program = Program::new(1);
    program.code(TEXT, frame_of(0, &READS));
    let frames = fresh(PAGES);
    for page in 0..PAGES {
        program.data(DATA + page * APART, frames + page * PAGE);
    }
    program.go_first();
    together(CPUS);
    for (name, ms, works) in [
        ("a page behind 100 ms asleep", 100, 0),
        ("a page behind 20 ms asleep, TLBIs meanwhile", 20, 1),
        ("a page behind 100 ms asleep, TLBIs meanwhile", 100, 1),
    ] {
        WORKS.set(works);
        over();
        let mut samples = Samples::begin(name);
        for _ in 0..TIMES {
            sleep(ms);
            samples.add(over(), PAGES);
        }
        samples.tell();
    }
    let mut samples = Samples::begin("a page without a sleep");
    (0..TIMES).for_each(|_| samples.add(over(), PAGES));
    samples.tell();
    WORKS.set(2);
    DONE.wait_for(|done| done == CPUS - 1);
}

/// Goes over the program's pages. Gives the ticks.
fn over() -> u64 {
    let since = now();
    run_el0(TEXT, DATA, DATA + PAGES * APART);
    now() - since
}

/// Interrupts are masked all the time, so the one that ends it is taken here.
pub(crate) fn sleep(ms: u64) {
    set!("cntv_tval_el0", read!("cntfrq_el0") * ms / 1000);
    set!("cntv_ctl_el0", 1);
    loop {
        // SAFETY: only waits for an interrupt.
        unsafe { asm!("dsb sy", "wfi", "isb") };
        let interrupt = acknowledge();
        if interrupt < NONE {
            set!("cntv_ctl_el0", 0);
            end(interrupt);
        }
        if interrupt == VIRTUAL {
            return;
        }
    }
}

pub(crate) fn other() -> ! {
    let each = read!("cntfrq_el0") * (CPUS - 1) / OFTEN;
    let mut next = now();
    loop {
        match WORKS.get() {
            0 => next = now(),
            1 if now() >= next => {
                maintain!("tlbi vae1is", NOWHERE);
                next += each;
            }
            1 => spin_loop(),
            _ => break,
        }
    }
    DONE.add(1);
    cpu_off()
}
