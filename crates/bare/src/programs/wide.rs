//! Memory in more places than a machine can have page tables of its own for: a kernel and four programs, by turns on each of several
//! vCPUs, of whom each comes to 10,000 pages that lie 2 MiB apart.
//!
//! A machine that makes tables for its CPU from these ones needs a table for each page. So each of the five wants more than all that
//! there is room for, while the others go on. They have to come to an end, and to read what is there.
//!
//! Whoever takes a table away has the CPU forget what it knows of it. Two things can show if it isn't so, by luck: neither was seen
//! on a Cortex-A72, where it was tried.
//! - The programs have other pages at the same addresses, take their turns in no order, and go to each place on two turns. Who gets
//!   the CPU's number of another one then reads that one's page, where the CPU still knows it.
//! - Each place has two pages, of which every other place is come to by the first or the second. Behind that the one before is read
//!   at the same page, for the first time. If its table has gone and is the new place's by now, a CPU that remembers where it was
//!   finds the new place's page there.
//!
//! The tables here are few, as many entries lead to the same one. Each of the five has them in another order.
use core::arch::global_asm;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::regions::Random;
use super::{EFFORT, now};
use crate::cpu::{DONE, SVC, enter, user};
use crate::mmu::{
    Granule, MEMORY, NOT_GLOBAL, PXN, READ_ONLY, TABLE, Tables, USER, UXN, VALID, climb, fresh,
    physical, reach, settle,
};

const CPUS: u64 = bare::RACERS as u64;
const PROGRAMS: u64 = 4;
const PLACES: u64 = 10_000;
/// So many of its places somebody goes to before the next one has his turn, and so many further on he begins the next time.
const VISIT: u64 = 40;
const ON: u64 = VISIT / 2;
const STEP: u64 = 2 << 20;
const _: () = assert!(STEP == 0x200 << 12 && PAGE == 1 << 14);
const PAGE: u64 = 1 << 14;
/// What a table of the last level is for, and how many there are.
const PART: u64 = 1 << 25;
const PARTS: u64 = 8;
const CODE: u64 = 0x10_0000_0000;
const LOW: u64 = 0x20_0000_0000;
const HIGH: u64 = 0xffff_a000_0000_0000;

global_asm!(
    ".balign 64",
    ".global wide_program, wide_program_end",
    // x0 is the first address and x1 how many there are.
    "wide_program: mov x2, x0",
    "mov x0, xzr",
    "1: ubfx x4, x2, #21, #1",
    "lsl x4, x4, #14",
    "ldr x3, [x2, x4]",
    "eor x0, x3, x0, ror #7",
    "sub x5, x2, #0x200, lsl #12",
    "ldr x3, [x5, x4]",
    "eor x0, x3, x0, ror #7",
    "add x2, x2, #0x200, lsl #12",
    "subs x1, x1, #1",
    "b.ne 1b",
    "svc #{DONE}",
    "wide_program_end:",
    DONE = const DONE,
);
unsafe extern "C" {
    static wide_program: [u32; 0];
    static wide_program_end: [u32; 0];
}

static ROOTS: [AtomicU64; PROGRAMS as usize] = [const { AtomicU64::new(0) }; PROGRAMS as usize];
static WANTED: AtomicU64 = AtomicU64::new(0);
static OTHER: AtomicU64 = AtomicU64::new(0);
static STOPPED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let code = fresh(1);
    let from = physical(&raw const wide_program);
    let len = &raw const wide_program_end as u64 - &raw const wide_program as u64;
    for n in (0..len).step_by(4) {
        // SAFETY: one of the words above.
        let word = unsafe { reach::<u32>(from + n).read_volatile() };
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(code + n).write_volatile(word) };
        maintain!("dc cvau", reach::<u8>(code + n) as u64);
    }
    maintain!("ic ialluis");
    let mut random = Random(0x0123_4567_89ab_cdef);
    // The programs', and the kernel's, which are there for all of them.
    let parts = fresh(2 * PARTS);
    for table in 0..2 * PARTS {
        let its = if table < PARTS { USER | NOT_GLOBAL } else { 0 };
        for place in 0..2 * PART / STEP {
            let page = fresh(1);
            random.below(2);
            // SAFETY: as above.
            unsafe { reach::<u64>(page).write_volatile(random.0) };
            let entry = parts + table * PAGE + (place / 2 * (STEP / PAGE) + place % 2) * 8;
            // SAFETY: as above.
            unsafe { reach::<u64>(entry).write_volatile(page | MEMORY | TABLE | PXN | UXN | its) };
        }
    }
    let kernel = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_f000,
    };
    let mut fill = |tables: &Tables, base: u64, parts: u64| {
        for at in (base..base + (PLACES + VISIT) * STEP).step_by(PART as usize) {
            let part = parts + random.below(PARTS as usize) as u64 * PAGE;
            tables.set(at, 2, part | VALID | TABLE);
        }
    };
    fill(&kernel, HIGH, parts + PARTS * PAGE);
    for root in &ROOTS {
        let low = Tables::new(Granule::K16);
        fill(&low, LOW, parts);
        low.map(CODE, 3, code, MEMORY | READ_ONLY | USER | NOT_GLOBAL);
        root.store(low.root, SeqCst);
    }
    settle();
    let since = now();
    WANTED.store(turns(), SeqCst);
    say!("what they come to: {:#018x}", WANTED.load(SeqCst));
    say!(
        "# alone in {} ms",
        (now() - since) * 1000 / read!("cntfrq_el0")
    );
    let since = now();
    for cpu in 1..CPUS {
        crate::psci::start(cpu);
    }
    work();
    while STOPPED.load(SeqCst) < CPUS {
        spin_loop();
    }
    say!(
        "vCPUs on which they came to something else: {}",
        OTHER.load(SeqCst)
    );
    say!(
        "# on all vCPUs in {} ms",
        (now() - since) * 1000 / read!("cntfrq_el0")
    );
}

pub(crate) fn other() -> ! {
    work();
    crate::psci::cpu_off()
}

fn work() {
    for _ in 0..EFFORT.load(SeqCst) {
        OTHER.fetch_add(u64::from(turns() != WANTED.load(SeqCst)), SeqCst);
    }
    STOPPED.fetch_add(1, SeqCst);
}

/// Everybody goes to all his places three times, some at a time, on two turns each.
fn turns() -> u64 {
    let mut all = [0u64; PROGRAMS as usize + 1];
    let mut order: [usize; PROGRAMS as usize + 1] = core::array::from_fn(|n| n);
    let mut random = Random(0xfeed_f00d);
    for from in (0..3 * PLACES).step_by(ON as usize) {
        let first = (1 + from % PLACES) * STEP;
        let count = order.len();
        for n in 0..count {
            order.swap(n, random.below(count));
        }
        for who in order {
            let result = match ROOTS.get(who) {
                Some(root) => {
                    set!("ttbr0_el1", root.load(SeqCst) | (who as u64 + 1) << 48);
                    settle();
                    let mut frame = user(CODE, LOW + first, VISIT);
                    enter(&mut frame);
                    if frame.class() != SVC {
                        say!("ended with esr {:08x} at {:x}", frame.esr, frame.far);
                    }
                    frame.x[0]
                }
                None => (0..2 * VISIT).fold(0u64, |sum, n| {
                    let place = HIGH + first + n / 2 * STEP;
                    let at = place + place / STEP % 2 * PAGE - n % 2 * STEP;
                    // SAFETY: mapped by `main`, and never written again.
                    unsafe { (at as *const u64).read_volatile() ^ sum.rotate_right(7) }
                }),
            };
            all[who] = all[who].rotate_left(9) ^ result;
        }
    }
    all.iter().fold(0, |sum, one| sum.rotate_left(13) ^ one)
}
