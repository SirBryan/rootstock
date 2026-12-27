//! A row of an image or of a neural network's numbers made from two others, each number the sum of four with a weight, as programs
//! do that enlarge one: single numbers one by one, with FPCR.FZ as libraries for this set it. What matters is what the
//! numbers are: denormal ones, whose sums are zero then, the least normal ones, whose parts are denormal, or none at all.
use crate::cases::common::{DATA, END, Program, TEXT, frame_of, run_el0, write};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};

/// Numbers in a row that is made.
const WIDTH: u64 = 500;
/// A row is as far behind the other.
const ROW: u64 = 0x800;

/// Makes `x0` numbers from what is at `x1`: 8 bytes for FPCR, and the two rows.
const LOOP: [u32; 25] = [
    0xf840_8424, // ldr x4, [x1], #8
    0xd53b_4405, // mrs x5, fpcr
    0xd51b_4404, // msr fpcr, x4
    0x9120_0022, // add x2, x1, #ROW
    0x9140_0443, // add x3, x2, #0x1000
    0x1e2a_1000, // fmov s0, #0.25
    0x1e2a_1001, // fmov s1, #0.25
    0x1e2a_1002, // fmov s2, #0.25
    0x1e2a_1003, // fmov s3, #0.25
    0xbc40_4424, // ldr s4, [x1], #4
    0xbd40_0025, // ldr s5, [x1]
    0xbc40_4446, // ldr s6, [x2], #4
    0xbd40_0047, // ldr s7, [x2]
    0x1e20_0884, // fmul s4, s4, s0
    0x1e21_08a5, // fmul s5, s5, s1
    0x1e22_08c6, // fmul s6, s6, s2
    0x1e23_08e7, // fmul s7, s7, s3
    0x1e25_2884, // fadd s4, s4, s5
    0x1e26_2884, // fadd s4, s4, s6
    0x1e27_2884, // fadd s4, s4, s7
    0xbc00_4464, // str s4, [x3], #4
    0xf100_0400, // subs x0, x0, #1
    0x54ff_fe61, // b.ne, the first load
    0xd51b_4405, // msr fpcr, x5
    END,
];

const FZ: u32 = 1 << 24;
const DN: u32 = 1 << 25;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    // Floating point for EL0.
    set!("cpacr_el1", 3 << 20);
    let program = Program::new(1);
    program.code(TEXT, frame_of(0, &LOOP));
    let rows = fresh(1);
    program.data(DATA, rows);
    program.go_first();
    // Three quarters of it are not exact, as nearly every sum in a program. FPSR has that from the first rows on.
    let ordinary = 1.1f32.to_bits();
    // A quarter of it is not exact.
    let least = f32::MIN_POSITIVE.to_bits() + 1;
    let none = f32::NAN.to_bits();
    for (name, fpcr, number) in [
        ("ordinary numbers", 0, ordinary),
        ("ordinary numbers, FZ", FZ, ordinary),
        ("denormal numbers, FZ", FZ, 0x1234),
        ("the least normal numbers, FZ", FZ, least),
        ("no numbers, FZ", FZ, none),
        ("no numbers, FZ and DN", FZ | DN, none),
        ("every 16th number denormal, FZ", FZ, 0x8000_1234),
    ] {
        write(rows, &[fpcr, 0]);
        for n in 0..2 * ROW / 4 {
            // The sign says that only some are so.
            let is_so = number >> 31 == 0 || n % 16 == 0;
            let its = if is_so { number & !(1 << 31) } else { ordinary };
            write(rows + 8 + 4 * n, &[its]);
        }
        let round = || {
            let since = now();
            for _ in 0..8 {
                run_el0(TEXT, WIDTH, DATA);
            }
            now() - since
        };
        round();
        round();
        let mut samples = Samples::begin(name);
        for _ in 0..40 {
            samples.add(round(), 8 * WIDTH);
        }
        samples.tell();
    }
}
