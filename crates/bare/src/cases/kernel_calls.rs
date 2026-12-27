//! Calls and jumps through a register within one large piece of the kernel's code, in the high half.
//!
//! The functions do 20 plain instructions each, which is about how far apart such branches are in an operating system's
//! kernel, and the next one is always another random one. 16 of them are in every cache, and where a branch goes is mostly foretold;
//! with 4096 the CPU has to guess, and to fetch what it finds there.
use core::arch::asm;

use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach};

/// The bytes from one function to the next, and how many functions there are in all: 1 MiB of code, 64 pages.
const APART: u64 = 256;
const FUNCTIONS: u64 = 4096;
/// The branches of one round.
const BRANCHES: u64 = 1 << 14;
const PAGE: u64 = Granule::K16.page();

/// `add x13, x13, #1`: each function counts itself.
const COUNTS: &[u32] = &[0x9100_05ad];
/// `add x1, x1, x2`, `eor x2, x2, x1, lsl #3`
const WORK: [u32; 2] = [0x8b02_0021, 0xca01_0c42];
/// `ret`
const RETURNS: &[u32] = &[0xd65f_03c0];
/// `ldr x9, [x10], #8`, `br x9`
const JUMPS: &[u32] = &[0xf840_8549, 0xd61f_0120];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Functions that end with `end`, and the address of the first.
fn functions(end: &[u32]) -> u64 {
    let first = reach::<u32>(fresh(FUNCTIONS * APART / PAGE)) as u64;
    for n in 0..FUNCTIONS {
        let work = WORK.iter().cycle().take(19);
        let words = COUNTS.iter().chain(work).chain(end);
        for (at, &word) in (function(first, n)..).step_by(4).zip(words) {
            // SAFETY: in the functions' own pages.
            unsafe { (at as *mut u32).write_volatile(word) };
        }
    }
    for line in (first..first + FUNCTIONS * APART).step_by(64) {
        maintain!("dc cvau", line);
    }
    maintain!("ic ialluis");
    first
}

/// Where a function begins. No two are a multiple of 256 KiB apart: those would have one place in a table of 65,536
/// entries that goes by the address, which is another matter.
fn function(first: u64, n: u64) -> u64 {
    first + n * APART + n / 1024 * 32
}

/// The next function for each branch: one of `several`, which are spread over all of the code.
fn list(order: *mut u64, first: u64, several: u64, end: u64) {
    let mut random = 0x9e37_79b9_7f4a_7c15_u64;
    let random = core::iter::from_fn(|| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        Some(function(first, random % several * (FUNCTIONS / several)))
    });
    let all = random.take(BRANCHES as usize).chain([end]);
    for (at, to) in (order as u64..).step_by(8).zip(all) {
        // SAFETY: in the list's own pages.
        unsafe { (at as *mut u64).write_volatile(to) };
    }
}

/// Goes through the list. How many functions ran.
fn calls(order: *mut u64) -> u64 {
    let mut count = 0;
    // SAFETY: the functions change these registers and nothing else.
    unsafe {
        asm!("2:", "ldr x9, [x10], #8", "blr x9", "subs x12, x12, #1", "b.ne 2b",
            inout("x10") order => _, inout("x12") BRANCHES => _, inout("x1") 1_u64 => _,
            inout("x2") 2_u64 => _, inout("x13") count, out("x9") _, out("x30") _)
    };
    count
}

fn jumps(order: *mut u64) -> u64 {
    let mut count = 0;
    // SAFETY: the same. The last one goes to `ret x11`.
    unsafe {
        asm!("adr x11, 2f", "ldr x9, [x10], #8", "br x9", "2:",
            inout("x10") order => _, inout("x1") 1_u64 => _, inout("x2") 2_u64 => _,
            inout("x13") count, out("x9") _, out("x11") _)
    };
    count
}

extern "C" fn main() {
    let (returning, jumping) = (functions(RETURNS), functions(JUMPS));
    let order: *mut u64 = reach(fresh(((BRANCHES + 1) * 8).div_ceil(PAGE)));
    let end: u64;
    // SAFETY: only takes an address.
    unsafe { asm!("adr {}, 9f", "b 8f", "9:", "ret x11", "8:", out(reg) end) };
    for (name, several, first, round) in [
        ("calls of 16 functions", 16, returning, calls as fn(_) -> _),
        ("jumps to 16", 16, jumping, jumps),
        ("calls of 256", 256, returning, calls),
        ("jumps to 256", 256, jumping, jumps),
        ("calls of 4096", 4096, returning, calls),
        ("jumps to 4096", 4096, jumping, jumps),
    ] {
        list(order, first, several, end);
        (0..8).for_each(|_| {
            round(order);
        });
        let (mut count, mut rounds) = (0, 0);
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            let since = now();
            count += round(order);
            rounds += 1;
            samples.add(now() - since, BRANCHES);
        }
        samples.tell();
        assert!(count == rounds * BRANCHES, "{count} functions ran");
    }
}
