//! Threads that count who holds their objects, beside others that only run code, on 8 vCPUs or 14: each object is of its own thread, and nobody
//! else ever touches it.
//!
//! The count is in the object's first word, with where its class is. A holder more or less is a pair of exclusives with a load in between: from
//! that word to the class, and from there a flag that says whether the class has a way of its own for this. So runtimes of languages do it that
//! are built for chips without atomic instructions, for every other line of a program. On a real chip that is some nanoseconds, and nothing to the others.
use core::arch::asm;

use super::common::{Line, together};
use super::now;
use crate::mmu::{Granule, MEMORY as NORMAL, PXN, Tables, UXN, climb, fresh, reach, use_low};
use crate::psci::cpu_off;
use crate::start::number;

static CPUS: Line = Line::new();
/// How many of them have objects in each part, which is a fifth of a second.
/// One vCPU is the clock.
const PARTS: [u64; 5] = [0, 1, 2, 4, u64::MAX];
const OBJECTS: u64 = 64;
const PAGE: u64 = 1 << 14;
/// Turns of a loop in a stretch of the others' code, a microsecond or two.
const TURNS: u64 = 1 << 12;

static PART: Line = Line::new();
static DONE: Line = Line::new();
static HELD: Line = Line::new();
static RUN: Line = Line::new();
static MEMORY: Line = Line::new();
static ROOT: Line = Line::new();

pub(crate) fn run(cpus: u64) -> ! {
    CPUS.set(cpus);
    climb(Granule::K16, main)
}

/// Adds `more` to the count of the object at `at`. Classes and objects are at addresses below 2^47.
fn count(at: *mut u64, more: u64) {
    // SAFETY: loads and stores of the object and its class, which are memory of ours, and registers of its own.
    unsafe {
        asm!(
            "2: ldxr {word}, [{at}]",
            "and {class}, {word}, #0x7ffffffffff8",
            "ldr {flag}, [{class}, #32]",
            "tbz {flag:w}, #2, 3f",
            "tbz {word:w}, #0, 3f",
            "add {flag}, {word}, {more}",
            "stlxr {word:w}, {flag}, [{at}]",
            "cbnz {word:w}, 2b",
            "b 4f",
            "3: clrex",
            "4:",
            at = in(reg) at, more = in(reg) more, word = out(reg) _, class = out(reg) _, flag = out(reg) _,
            options(nostack)
        );
    };
}

/// Until the part is over. How many holders it counted.
fn has_objects(part: u64) -> u64 {
    let own = MEMORY.get() + number() as u64 * PAGE;
    let class = MEMORY.get();
    let mut done = 0;
    for n in 0..OBJECTS {
        // SAFETY: memory of ours.
        unsafe { reach::<u64>(own + n * 64).write_volatile(class | 1 | 1 << 56) };
    }
    while PART.get() == part {
        for n in 0..OBJECTS {
            let at = (own + n * 64) as *mut u64;
            count(at, 1 << 56);
            count(at, (1_u64 << 56).wrapping_neg());
        }
        done += 2 * OBJECTS;
    }
    done
}

fn runs_code(part: u64) -> u64 {
    let mut done = 0;
    while PART.get() == part {
        // SAFETY: it counts down a register.
        unsafe {
            asm!(".balign 64", "2: subs {n}, {n}, #1", "b.ne 2b", n = inout(reg) TURNS => _, options(nomem, nostack))
        };
        done += 1;
    }
    done
}

extern "C" fn main() {
    let cpus = CPUS.get();
    // The class, whose flag is set, and a page of objects for each vCPU.
    let memory = fresh(cpus + 1);
    // SAFETY: memory of ours.
    unsafe { reach::<u64>(memory + 32).write_volatile(4) };
    MEMORY.set(memory);
    // Addresses of the low half, as a program's are, or the mask would take more than the count off them.
    let low = Tables::new(Granule::K16);
    for page in 0..=cpus {
        let at = memory + page * PAGE;
        low.map(at, 3, at, NORMAL | PXN | UXN);
    }
    ROOT.set(low.root);
    together(cpus);
    let hz = read!("cntfrq_el0");
    let wait = |ticks: u64| {
        let since = now();
        while now() - since < ticks {
            core::hint::spin_loop();
        }
    };
    let mut counted = 0;
    for (n, &having) in PARTS.iter().enumerate() {
        let having = having.min(cpus - 1);
        HELD.set(0);
        RUN.set(0);
        DONE.set(0);
        let since = now();
        PART.set(n as u64 + 1);
        wait(hz / 5);
        PART.set(0);
        let tenths = u128::from(now() - since) * 10_000_000_000 / u128::from(hz);
        DONE.wait_for(|done| done == cpus - 1);
        // The time that a vCPU had for each. All of it if nothing was done.
        let tell = |what: &str, vcpus: u64, done: u64| {
            let each = tenths * u128::from(vcpus) / u128::from(done.max(1));
            say!(
                "{having} of {cpus} have objects, {what}: {}.{} ns",
                each / 10,
                each % 10
            );
        };
        if having > 0 {
            tell("a holder counted", having, HELD.get());
        }
        if having < cpus - 1 {
            tell(
                "a stretch of the others' code",
                cpus - 1 - having,
                RUN.get(),
            );
        }
        counted += HELD.get();
    }
    PART.set(PARTS.len() as u64 + 1);
    say!("{counted} holders counted");
}

pub(crate) fn other() -> ! {
    use_low(ROOT.get());
    let me = number() as u64;
    for (n, &having) in PARTS.iter().enumerate() {
        let part = n as u64 + 1;
        PART.wait_for(|now| now >= part);
        if me <= having {
            HELD.add(has_objects(part));
        } else {
            RUN.add(runs_code(part));
        }
        DONE.add(1);
    }
    cpu_off()
}
