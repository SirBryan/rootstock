//! Calls and jumps through a register within one large piece of the kernel's code, in the high half.
//!
//! The functions do 20 plain instructions each. In an operating system's kernel there are many such branches, nearly each of which
//! goes to one function, or to a few: here some or many, each with a function of its own, with two in turn, or with one of four.
//! And one branch that goes to a random one each time, of 16, which are in every cache, or of 4096, which the CPU has to
//! fetch. For comparison, the same calls by the function's address in the instruction.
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
const COUNTS: u32 = 0x9100_05ad;
/// `add x1, x1, x2`, `eor x2, x2, x1, lsl #3`: each waits for the one before.
const WORK: [u32; 2] = [0x8b02_0021, 0xca01_0c42];
/// The work of a function that does any.
const SOME: usize = 19;
/// `ret`
const RETURNS: &[u32] = &[0xd65f_03c0];
/// `ldr x9, [x10], #8`
const NEXT: u32 = 0xf840_8549;
/// `br x9`
const JUMPS: &[u32] = &[NEXT, 0xd61f_0120];
/// `blr x9`
const CALL: u32 = 0xd63f_0120;
/// `subs x12, x12, #1`
const LESS: u32 = 0xf100_058c;
/// `ret x11`
const DONE: u32 = 0xd65f_0160;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Writes code to `at`.
fn write(at: u64, code: impl IntoIterator<Item = u32>) {
    for (at, word) in (at..).step_by(4).zip(code) {
        // SAFETY: the callers' own pages.
        unsafe { (at as *mut u32).write_volatile(word) };
    }
}

fn work() -> impl Iterator<Item = u32> {
    let some = WORK.into_iter().cycle().take(SOME);
    [COUNTS].into_iter().chain(some)
}

/// Functions that end with `end`, and the address of the first.
fn functions(end: &[u32]) -> u64 {
    let first = reach::<u32>(fresh(FUNCTIONS * APART / PAGE)) as u64;
    for n in 0..FUNCTIONS {
        write(function(first, n), work().chain(end.iter().copied()));
    }
    first
}

/// How a loop calls.
#[derive(Clone, Copy)]
enum How {
    /// It does the functions' work itself.
    Not,
    /// By `bl`.
    ByName,
    ThroughARegister,
}

/// A loop from `at` on with so many `places`. Each takes the next address from the list and calls its own function, by its number.
fn callers(at: u64, places: u64, how: How, first: u64) {
    let mut to = at;
    for place in 0..places {
        write(to, [NEXT]);
        to += 4;
        match how {
            How::Not => {
                write(to, work());
                to += 4 * (1 + SOME as u64);
            }
            How::ByName => {
                let words = (function(first, own(place)).wrapping_sub(to) as i64 / 4) as u32;
                write(to, [0x9400_0000 | words & 0x3ff_ffff]);
                to += 4;
            }
            How::ThroughARegister => {
                write(to, [CALL]);
                to += 4;
            }
        }
    }
    // And `b.ne` to the first.
    let back = (at.wrapping_sub(to + 4) as i64 / 4) as u32;
    write(to, [LESS, 0x5400_0001 | (back & 0x7_ffff) << 5, DONE]);
}

/// The function of a place, one of 1024: far from that of the next place.
fn own(place: u64) -> u64 {
    place * 389 % 1024
}

/// Where a function begins. No two are a multiple of 256 KiB apart: those would have one place in a table of 65,536
/// entries that goes by the address, which is another matter.
/// And not all are at multiples of a large number, as a CPU may go by the lowest bits of an address to guess the next one.
fn function(first: u64, n: u64) -> u64 {
    first + n * APART + n % 4 * 20 + n / 1024 * 32
}

/// Which functions the branches go to.
#[derive(Clone, Copy)]
enum To {
    /// Each place to its own.
    Own,
    /// Each place to its own and another one in turn.
    TwoInTurn,
    /// Each place to one of four, at random.
    OneOf4,
    /// To one of so many at random, which are spread over all of the code.
    AnyOf(u64),
}

fn list(order: *mut u64, first: u64, places: u64, to: To, end: u64) {
    let mut random = 0x9e37_79b9_7f4a_7c15_u64;
    let all = (0..BRANCHES).map(|n| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        let own = own(n % places);
        let number = match to {
            To::Own => own,
            To::TwoInTurn => own + n / places % 2 * 1024,
            To::OneOf4 => own + random % 4 * 1024,
            To::AnyOf(several) => random % several * (FUNCTIONS / several),
        };
        function(first, number)
    });
    for (at, to) in (order as u64..).step_by(8).zip(all.chain([end])) {
        // SAFETY: in the list's own pages.
        unsafe { (at as *mut u64).write_volatile(to) };
    }
}

/// Goes through the list with the loop at `code`, which has so many places. How many functions ran.
fn go(code: u64, places: u64, order: *mut u64) -> u64 {
    let mut count = 0;
    // SAFETY: the code changes these registers and nothing else, and ends with `ret x11`.
    unsafe {
        asm!("adr x11, 2f", "br {code}", "2:", code = in(reg) code,
            inout("x10") order => _, inout("x12") BRANCHES / places => _, inout("x1") 1_u64 => _,
            inout("x2") 2_u64 => _, inout("x13") count, out("x9") _, out("x11") _, out("x30") _)
    };
    count
}

extern "C" fn main() {
    use How::{ByName, Not, ThroughARegister};
    use To::{AnyOf, OneOf4, Own, TwoInTurn};
    let returning = functions(RETURNS);
    let jumping = functions(JUMPS);
    let order: *mut u64 = reach(fresh(((BRANCHES + 1) * 8).div_ceil(PAGE)));
    let ends = reach::<u32>(fresh(1)) as u64;
    write(ends, [DONE]);
    write(ends + 64, JUMPS.iter().copied());
    clean(returning, FUNCTIONS * APART);
    clean(jumping, FUNCTIONS * APART);
    clean(ends, PAGE);

    for (name, places, how, to) in [
        ("the 20 instructions in the loop", 1, Not, Own),
        ("1 place, by name", 1, ByName, Own),
        ("1 place, through a register", 1, ThroughARegister, Own),
        ("64 places, by name", 64, ByName, Own),
        ("64 places, through a register", 64, ThroughARegister, Own),
        ("64 places, two in turn", 64, ThroughARegister, TwoInTurn),
        ("64 places, one of 4", 64, ThroughARegister, OneOf4),
        ("1024 places, by name", 1024, ByName, Own),
        (
            "1024 places, through a register",
            1024,
            ThroughARegister,
            Own,
        ),
        (
            "1024 places, two in turn",
            1024,
            ThroughARegister,
            TwoInTurn,
        ),
        ("1 place, any of 16", 1, ThroughARegister, AnyOf(16)),
        ("1 place, any of 4096", 1, ThroughARegister, AnyOf(4096)),
    ] {
        // Each part has a loop of its own, as the last one's may be remembered.
        let code = reach::<u32>(fresh(2)) as u64;
        callers(code, places, how, returning);
        clean(code, 2 * PAGE);
        list(order, returning, places, to, ends);
        measure(name, || go(code, places, order));
    }
    list(order, jumping, 1, AnyOf(16), ends);
    measure("a jump at the end of each of 16", || {
        go(ends + 64, 1, order)
    });
    list(order, jumping, 1, AnyOf(4096), ends);
    measure("a jump at the end of each of 4096", || {
        go(ends + 64, 1, order)
    });
}

/// Has instructions that were written be found.
fn clean(from: u64, len: u64) {
    for line in (from..from + len).step_by(64) {
        maintain!("dc cvau", line);
    }
    maintain!("ic ialluis");
}

fn measure(name: &'static str, round: impl Fn() -> u64) {
    (0..12).for_each(|_| {
        round();
    });
    let (mut count, mut rounds) = (0, 0);
    let mut samples = Samples::begin(name);
    while !samples.is_full() {
        let since = now();
        count += round();
        rounds += 1;
        samples.add(now() - since, BRANCHES);
    }
    samples.tell();
    assert!(count == rounds * BRANCHES, "{count} functions ran");
}
