//! Blocks of memory that a program moves, on both kinds of host.
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

mod made;

use made::words::{add, ldr, str};
use made::{DATA, EXECUTE, PAGE, READ, Segment, call, elf, ended, movz, start};

const EXIT: u32 = 94;
const MREMAP: u32 = 216;
const MMAP: u32 = 222;
const MPROTECT: u32 = 226;
const BASE: u64 = 0x40_0000;

/// `blr xN`
const fn blr(n: u32) -> u32 {
    0xd63f_0000 | n << 5
}

/// `mprotect(xN, PAGE, rights)`
fn protect(n: u32, rights: u32) -> Vec<u32> {
    let arguments = [add(0, n, 0), movz(1, PAGE, 0), movz(2, rights, 0)];
    [&arguments[..], &call(MPROTECT)].concat()
}

/// The code is one that an ARMv8.0 host has another word for. It runs, is opened to writes, moved and run
/// again, and what the program reads there on the way is what it wrote.
#[test]
fn code_that_is_moved_between_two_runs_is_the_programs_own() {
    /// `ldapr x0, [x1]` and `ret`.
    const LOADS: u64 = 0xd65f_03c0_f8bf_c020;
    const READ_EXECUTE: u32 = 5;
    const READ_WRITE: u32 = 3;
    // X21 is the data's address, X19 the block's and X20 where it is later.
    let runs = |at: u32| {
        [
            &protect(at, READ_EXECUTE)[..],
            // ic ivau, x9; dsb ish; isb
            &[add(9, at, 0), 0xd50b_7529, 0xd503_3b9f, 0xd503_3fdf],
            &[add(1, 21, 8), blr(at)],
        ]
        .concat()
    };
    let code = [
        &[movz(21, 0x40, 1), add(21, 21, DATA)][..],
        &[movz(0, 0, 0), movz(1, PAGE, 0), movz(2, READ_WRITE, 0)],
        &[movz(3, 0x22, 0), movz(4, 0, 0), movz(5, 0, 0)],
        &call(MMAP),
        &[add(19, 0, 0), ldr(10, 21), str(10, 19)],
        &runs(19),
        &[add(22, 0, 0)],
        &protect(19, READ_WRITE),
        &[
            add(0, 19, 0),
            movz(1, PAGE, 0),
            movz(2, 1, 1),
            movz(3, 1, 0),
        ],
        &call(MREMAP),
        // eor x23, x23, x10; lsr x23, x23, #16
        &[add(20, 0, 0), ldr(23, 20), 0xca0a_02f7, 0xd350_fef7],
        &runs(20),
        // add x0, x0, x22; add x0, x0, x23
        &[0x8b16_0000, 0x8b17_0000],
        &call(EXIT),
    ]
    .concat();
    let data = [LOADS, 5].map(u64::to_le_bytes).concat();
    let rights = READ | EXECUTE;
    let file = elf(2, BASE, &[Segment { rights, code, data }]);
    ended(&start("moved", &file, &[]), 10, "");
}
