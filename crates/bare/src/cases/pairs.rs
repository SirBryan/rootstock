//! Pairs of an exclusive load and store with another load between them, by way of the first, that has a part in what is stored, and what they cost those that have
//! nothing to do with them: one vCPU does the pairs, and seven only run code, a stretch of some 20 us again and again.
//!
//! On a real chip the pairs of one vCPU are no matter to the others. A machine that can't watch an address as the chip does may have to stop
//! all others for each, and then it matters most where nothing comes of a pair: `given up`, where a program goes on without a second try, as a try-lock
//! does, and `interrupted`, where each second try has its thread lose the CPU before the store. At last all eight do such pairs at one
//! address, and each has to get all of its own done.
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cases::apps::Spread;
use crate::cases::common::{Line, together};
use crate::cases::now;
use crate::mmu::{Granule, climb};
use crate::psci::cpu_off;

const CPUS: u64 = 8;
/// What the one does in each part, which is a second.
const PARTS: [&str; 4] = ["none", "done", "given up", "interrupted"];
/// Turns of a loop in a stretch.
const TURNS: u64 = 1 << 14;
/// Of each vCPU, at the end.
const PAIRS: u64 = 4000;

/// Which part it is, from 1 on.
static PART: Line = Line::new();
static DONE: Line = Line::new();
static COUNT: Line = Line::new();
static BESIDE: Line = Line::new();
/// By part, how many stretches all have run.
static RUN: [AtomicU64; PARTS.len()] = [const { AtomicU64::new(0) }; PARTS.len()];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Adds 1 to the count by one pair, and what the other load gives, which is 0, if its store succeeds. If it `loses` its CPU before that, for
/// some 300 us, the store fails for sure.
fn adds(loses: bool) -> bool {
    let failed: u32;
    // SAFETY: loads and stores of two statics' words, and registers of its own.
    unsafe {
        asm!("ldxr {v}, [{a}]", "eor {f:x}, {v}, {v}", "ldr {b:x}, [{b:x}, {f:x}]", "add {v}, {v}, {b:x}", "add {v}, {v}, #1", "cbz {l:w}, 2f",
            "clrex", ".balign 8", "3: subs {l:x}, {l:x}, #1", "b.ne 3b", "2: stxr {f:w}, {v}, [{a}]",
            a = in(reg) COUNT.at(), b = inout(reg) BESIDE.at() => _, l = inout(reg) if loses { 100 * TURNS } else { 0 } => _,
            v = out(reg) _, f = out(reg) failed, options(nostack))
    };
    failed == 0
}

/// Code that nobody else has anything to do with.
fn stretch() {
    let turns = TURNS;
    // SAFETY: it counts down a register.
    unsafe {
        asm!(".balign 64", "2: subs {n}, {n}, #1", "b.ne 2b", n = inout(reg) turns => _, options(nomem, nostack))
    };
}

/// How many pairs it began.
fn goes_through(part: usize) -> u64 {
    let hz = read!("cntfrq_el0");
    let end = now() + hz;
    let mut begun = 0;
    while now() < end {
        let since = now();
        begun += match part {
            0 => 0,
            1 => {
                while !adds(false) {}
                1
            }
            2 => {
                adds(false);
                1
            }
            _ => {
                adds(false);
                adds(true);
                2
            }
        };
        // Ten thousand in a second.
        while now() - since < hz / 10_000 {
            core::hint::spin_loop();
        }
    }
    begun
}

extern "C" fn main() {
    together(CPUS);
    for (part, name) in PARTS.iter().enumerate() {
        PART.set(part as u64 + 1);
        let begun = goes_through(part);
        PART.set(0);
        // What the others say of it.
        DONE.wait_for(|done| done == CPUS - 1);
        DONE.set(0);
        let run = RUN[part].load(SeqCst);
        say!("{name}: {begun} pairs began, and the others ran {run} stretches");
    }
    COUNT.set(0);
    PART.set(PARTS.len() as u64 + 1);
    all_at_once();
    DONE.wait_for(|done| done == CPUS);
    say!("{} of {} pairs", COUNT.get(), CPUS * PAIRS);
}

fn all_at_once() {
    let since = now();
    for _ in 0..PAIRS {
        while !adds(false) {}
    }
    let ns = (now() - since) * 1000 / (read!("cntfrq_el0") / 1_000_000);
    if crate::start::number() == 0 {
        say!("eight at one address, a pair: {} ns", ns / PAIRS);
    }
    DONE.add(1);
}

pub(crate) fn other(number: usize) -> ! {
    for (part, name) in PARTS.iter().enumerate() {
        let mut took = Spread::new();
        PART.wait_for(|now| now == part as u64 + 1);
        let mut stretches = 0;
        while PART.get() == part as u64 + 1 {
            let since = now();
            stretch();
            took.add(now() - since);
            stretches += 1;
        }
        RUN[part].fetch_add(stretches, SeqCst);
        if number == 1 {
            for (which, slower) in [
                ("the middle one", 500),
                ("all but a thousandth", 1),
                ("the slowest", 0),
            ] {
                say!("{name}: a stretch, {which}: {} ns", took.but(slower));
            }
        }
        DONE.add(1);
        PART.wait_for(|now| now != part as u64 + 1);
    }
    PART.wait_for(|now| now == PARTS.len() as u64 + 1);
    all_at_once();
    cpu_off()
}
