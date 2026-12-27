//! Where code goes by what lies in memory: jump tables as compilers make them for a `switch`, the pointers of stubs between
//! libraries, and what stands behind a call. All of these change after the code that goes by them has run.
//!
//! A translator may look at them to know where a branch leads, but the code has to go where they lead now: to any case, before the
//! code or behind it, and into the middle of one.
use core::arch::{asm, global_asm};

use super::regions::Random;
use crate::cpu::{enter, user};
use crate::mmu::{
    Granule, MEMORY, PXN, READ_ONLY, Tables, USER, UXN, climb, fresh, reach, use_low,
};

const ROUNDS: u64 = 1000;
const LOW: u64 = 0x10_0000_0000;
/// The tables and pointers, a page behind the code.
const DATA: u64 = 0x4000;
const BYTES: u64 = 0x100;
const OTHER: u64 = 0x200;
const POINTERS: [u64; 2] = [0x300, 0x308];

/// Where the code below is put: cases stand before it and behind it.
const CODE: u64 = 0x400;
const BEHIND: u64 = 0x800;
/// So many before and so many behind, of two words each: `mov w0, #n` and `ret`.
const CASES: u64 = 64;
/// What a table's index gives that is over its bound.
const OVER: u64 = 999;

const BOUNDED: u64 = CODE;
const UNBOUNDED: u64 = CODE + 0x40;
/// Behind the two words that say where its table is.
const GIVEN: u64 = CODE + 0x88;
const STUBS: [u64; 2] = [CODE + 0xc0, CODE + 0xd0];
const CALLS: u64 = CODE + 0x100;
/// The word behind its call.
const BEHIND_CALL: u64 = CALLS + 8;
/// For EL0: calls what `x12` says, and tells.
const FROM_EL0: u64 = CODE + 0x140;

global_asm!(
    ".global tables_begin, tables_end",
    "tables_begin:",
    "7:",
    "cmp x0, #4",
    "b.hi 9f",
    "adr x9, 7b + 0x4000 - 0x400",
    "adr x11, 7b",
    "ldrsw x10, [x9, x0, lsl #2]",
    "add x10, x11, x10, lsl #2",
    "br x10",
    "9: mov w0, #999",
    "ret",
    ".org tables_begin + 0x40",
    "adr x9, 7b + 0x4100 - 0x400",
    "adr x11, 7b + 0x800 - 0x400",
    "ldrb w10, [x9, x0]",
    "add x10, x11, w10, uxtb #2",
    "br x10",
    ".org tables_begin + 0x80",
    "adr x9, 7b + 0x4000 - 0x400",
    "adr x11, 7b",
    "ldrsw x10, [x9, x0, lsl #2]",
    "add x10, x11, x10, lsl #2",
    "br x10",
    ".org tables_begin + 0xc0",
    "adrp x16, #0x4000",
    "ldr x16, [x16, #0x300]",
    "br x16",
    ".org tables_begin + 0xd0",
    "adrp x17, #0x4000",
    "add x17, x17, #0x308",
    "ldr x16, [x17]",
    "br x16",
    ".org tables_begin + 0x100",
    "mov x13, x30",
    "bl 8f",
    "nop",
    "mov x30, x13",
    "ret",
    "8: mov w0, #77",
    "ret",
    ".org tables_begin + 0x140",
    "blr x12",
    "svc #0xfff",
    "tables_end:",
);

unsafe extern "C" {
    static tables_begin: [u32; 0];
    static tables_end: [u32; 0];
}

/// `mov w0, #n`.
fn give(n: u64) -> u32 {
    0x5280_0000 | (n as u32 & 0xffff) << 5
}

fn put<T>(at: u64, value: T) {
    // SAFETY: memory from `fresh`.
    unsafe { reach::<T>(at).write_volatile(value) };
}

/// Puts a word of code, and tells of it as a program does.
fn put_code(at: u64, word: u32) {
    put(at, word);
    let at = reach::<u8>(at) as u64;
    // SAFETY: cleans and drops a cache line, which changes no contents.
    unsafe { asm!("dc cvau, {a}", "dsb ish", "ic ivau, {a}", "dsb ish", "isb", a = in(reg) at) };
}

/// Where a case begins, in its page. The odd ones are the second word of the one before, which leaves `x0` as it was.
fn place(case: u64) -> u64 {
    let from = if case < 2 * CASES { 0 } else { BEHIND };
    from + case % (2 * CASES) * 4
}

fn gives(case: u64, x0: u64) -> u64 {
    if case % 2 == 0 { case } else { x0 }
}

/// Calls the code at a place of the page, at EL1 or at EL0.
fn call(el0: bool, to: u64, x0: u64, [table, base]: [u64; 2]) -> u64 {
    if el0 {
        let mut frame = user(LOW + FROM_EL0, x0, 0);
        (frame.x[9], frame.x[11], frame.x[12]) = (table, base, LOW + to);
        enter(&mut frame);
        return if frame.esr & 0xffff == 0xfff {
            frame.x[0]
        } else {
            u64::MAX
        };
    }
    let answer: u64;
    // SAFETY: the code above, which changes no register that a function has to keep, and no memory.
    unsafe {
        asm!("blr {f}", f = in(reg) LOW + to, inout("x0") x0 => answer, in("x9") table, in("x11") base,
            clobber_abi("C"));
    };
    answer
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let low = Tables::new(Granule::K16);
    use_low(low.root);
    let (code, data) = (fresh(1), fresh(1));
    for case in (0..4 * CASES).step_by(2) {
        put_code(code + place(case), give(case));
        put_code(code + place(case) + 4, 0xd65f_03c0);
    }
    let from = &raw const tables_begin;
    let words = (&raw const tables_end as usize - from as usize) / 4;
    for word in 0..words {
        // SAFETY: one of the words above.
        let place = unsafe { from.cast::<u32>().add(word) };
        // SAFETY: as above.
        let word_there = unsafe { place.read() };
        put_code(code + CODE + word as u64 * 4, word_there);
    }
    low.map(LOW, 3, code, MEMORY | READ_ONLY | USER);
    low.map(LOW + DATA, 3, data, MEMORY | USER | PXN | UXN);

    let mut random = Random(0x1234_5678_9abc_def1);
    for el0 in [false, true] {
        let level = if el0 { "el0" } else { "el1" };
        let mut good = [0; 5];
        for round in 0..ROUNDS {
            // At first cases near each other, later any: so that a unit that has been made knows a short range.
            let any = |random: &mut Random, from: u64, count: u64| {
                let near = if round % 100 < 20 { 8 } else { count };
                from + random.below(near as usize) as u64
            };
            let all = |random: &mut Random| {
                any(random, if round % 100 < 20 { 160 } else { 0 }, 4 * CASES)
            };

            let cases: [u64; 5] = core::array::from_fn(|_| all(&mut random));
            for (at, &case) in (0..).zip(&cases) {
                put(data + at * 4, (place(case) as i64 - CODE as i64) as i32 / 4);
            }
            good[0] += (0..7)
                .filter(|&x0| {
                    let gives = cases.get(x0 as usize).map_or(OVER, |&case| gives(case, x0));
                    call(el0, BOUNDED, x0, [0; 2]) == gives
                })
                .count();

            let cases: [u64; 8] = core::array::from_fn(|_| any(&mut random, 2 * CASES, 2 * CASES));
            for (at, &case) in (0..).zip(&cases) {
                put(data + BYTES + at, ((place(case) - BEHIND) / 4) as u8);
            }
            good[1] += (0..)
                .zip(&cases)
                .filter(|&(x0, &case)| call(el0, UNBOUNDED, x0, [0; 2]) == gives(case, x0))
                .count();

            // Not the table and the base that the words before name.
            let base = [0, CODE, BEHIND][random.below(3)];
            let cases: [u64; 5] = core::array::from_fn(|_| all(&mut random));
            for (at, &case) in (0..).zip(&cases) {
                put(
                    data + OTHER + at * 4,
                    (place(case) as i64 - base as i64) as i32 / 4,
                );
            }
            good[2] += (0..)
                .zip(&cases)
                .filter(|&(x0, &case)| {
                    let registers = [LOW + DATA + OTHER, LOW + base];
                    call(el0, GIVEN, x0, registers) == gives(case, x0)
                })
                .count();

            for (stub, pointer) in STUBS.into_iter().zip(POINTERS) {
                // It stays for some calls, as most do.
                for x0 in 1000..1000 + random.below(4) as u64 {
                    let case = all(&mut random);
                    put(data + pointer, LOW + place(case));
                    let goes = |_: &i32| call(el0, stub, x0, [0; 2]) == gives(case, x0);
                    good[3] += usize::from((0..3).filter(goes).count() == 3);
                }
            }

            // `sub sp, sp, #0` is what a function might begin with.
            let (word, answer) = if round % 2 == 0 {
                (0xd100_03ff, 77)
            } else {
                (give(round), round)
            };
            put_code(code + BEHIND_CALL, word);
            good[4] += usize::from(call(el0, CALLS, 0, [0; 2]) == answer);
        }
        say!("{level}: by a table with a bound: {}", good[0]);
        say!("{level}: by a table without one: {}", good[1]);
        say!(
            "{level}: by another table than the words before say: {}",
            good[2]
        );
        say!("{level}: through the pointer of a stub: {}", good[3]);
        say!("{level}: on behind a call: {}", good[4]);
    }
}
