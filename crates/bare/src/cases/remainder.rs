//! A division with the remainder made from its quotient, as `%` is compiled: a hash table whose size is a prime does it for each
//! key. Each needs the one before it.
use crate::cases::common::{END, Program, TEXT, frame_of, run_el0};
use crate::cases::measure;
use crate::mmu::{Granule, climb};

const PAGE: u64 = 1 << 14;
const TIMES: u64 = 1 << 16;
/// As many places as a table may have.
const PRIME: u64 = 107_897;

/// Goes `x0` times from one number to the next, by its remainder of `x1`.
const fn walk(divide: u32, multiply: u32) -> [u32; 11] {
    [
        0xd293_c6e2, // mov x2, #0x9e37
        0xca02_3442, // eor x2, x2, x2, lsl #13
        0xca42_1c42, // eor x2, x2, x2, lsr #7
        0xca02_4442, // eor x2, x2, x2, lsl #17
        divide,
        multiply,
        0x8b04_0042, // add x2, x2, x4
        0xf100_0400, // subs x0, x0, #1
        0x54ff_ff21, // b.ne, the first eor
        END,
        0,
    ]
}

const PARTS: [(&str, [u32; 11]); 2] = [
    // udiv x3, x2, x1; msub x4, x3, x1, x2
    ("64 bits, unsigned", walk(0x9ac1_0843, 0x9b01_8864)),
    // sdiv w3, w2, w1; msub w4, w3, w1, w2
    ("32 bits, signed", walk(0x1ac1_0c43, 0x1b01_8864)),
];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let program = Program::new(1);
    let pages = || (TEXT..).step_by(PAGE as usize);
    for (at, (_, words)) in pages().zip(&PARTS) {
        program.code(at, frame_of(0, words));
    }
    program.go_first();
    for (at, (name, _)) in pages().zip(PARTS) {
        measure(name, TIMES, || {
            run_el0(at, TIMES, PRIME);
        });
    }
}
