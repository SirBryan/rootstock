//! Reads from anywhere in 512 MiB, each only when the one before is there: nearly every one misses the CPU's caches and
//! its TLB, so it has the price of a page walk in it. The memory is mapped by pages of 16 KiB in no order, as a system's
//! programs have it, and by blocks of 32 MiB, as its kernel has it. What the walk costs depends as well on the pages that
//! the host has for this memory: `cargo xtask case far --small-pages`.
use bare::FAR;

use crate::cases::common::{DATA, END, PAGE, Program, RUN, TEXT, frame_of, run_el0};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb};

const PAGES: u64 = (512 << 20) / PAGE;
const LOADS: u64 = 1 << 20;
/// Where the blocks are.
const BLOCKS: u64 = DATA + (1 << 36);

/// Writes to each 4 KiB of the `x0` from `x1` on. Before that a host may have one page of zeros for all.
const WRITE: [u32; 6] = [
    0xf900_003f, // str xzr, [x1]
    0x9140_0421, // add x1, x1, #4096
    0xf100_0400, // subs x0, x0, #1
    0x54ff_ffa1, // b.ne, the first one
    END,
    0,
];

/// Reads `x0` times from the 512 MiB at `x1`, which are all zero.
const READ: [u32; 11] = [
    0xd293_c6e2, // mov x2, #0x9e37
    0xca02_3442, // eor x2, x2, x2, lsl #13
    0xca42_1c42, // eor x2, x2, x2, lsr #7
    0xca02_4442, // eor x2, x2, x2, lsl #17
    0x927d_6443, // and x3, x2, #0x1ffffff8
    0xf863_6824, // ldr x4, [x1, x3]
    0x8b04_0042, // add x2, x2, x4
    0xf100_0400, // subs x0, x0, #1
    0x54ff_ff21, // b.ne, the first eor
    END,
    0,
];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let program = Program::new(1);
    let (read, write) = (TEXT - RUN, TEXT);
    program.code(read, frame_of(0, &READ));
    program.code(write, frame_of(0, &WRITE));
    for n in 0..PAGES {
        program.data(DATA + n * PAGE, FAR + n * 20_011 % PAGES * PAGE);
    }
    for n in 0..PAGES * PAGE / RUN {
        program.block(BLOCKS + n * RUN, FAR + n * RUN);
    }
    program.go_first();
    run_el0(write, PAGES * 4, BLOCKS);
    for (name, at) in [
        ("512 MiB by pages of 16 KiB", DATA),
        ("512 MiB by blocks of 32 MiB", BLOCKS),
    ] {
        let round = || {
            let since = now();
            run_el0(read, LOADS, at);
            now() - since
        };
        round();
        let mut samples = Samples::begin(name);
        for _ in 0..8 {
            samples.add(round(), LOADS);
        }
        samples.tell();
    }
}
