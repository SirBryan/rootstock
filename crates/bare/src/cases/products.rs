//! The innermost loop of a product of matrices in single precision, as the libraries for ARM have it: four, six or eight rows of input by
//! eight columns of weights. Two registers of sums for each row go round the loop, and with one register of input a row and two of weights
//! it uses 14, 20 or 26 of the 32. All of them have a home on a CPU with AVX-512 alone. What stays in memory elsewhere decides how long a turn takes: a sum
//! there makes each turn wait for the one before, and an input there is loaded eight times a turn.
use core::arch::asm;

use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb};

const TURNS: u64 = 1024;

/// Whole numbers, so that nothing is rounded.
static NUMBERS: [f32; 8] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// The next weights, and a lane of each row's input times them.
macro_rules! column {
    ($lane:literal, $([$input:literal $low:literal $high:literal])+) => {
        concat!(
            "ldp q30, q31, [{from}]\n",
            $("fmla v", $low, ".4s, v30.4s, v", $input, ".s[", $lane, "]\n",
            "fmla v", $high, ".4s, v31.4s, v", $input, ".s[", $lane, "]\n",)+
        )
    };
}

/// A register of input and two of sums for each row.
macro_rules! rows {
    ($name:literal, $([$input:literal $low:literal $high:literal])+) => {{
        let round = || {
            // SAFETY: the code reads `NUMBERS` and changes these registers alone, and this program doesn't use those of floating point otherwise.
            unsafe {
                asm!(".arch_extension fp", ".arch_extension simd",
                    $(concat!("movi v", $low, ".2d, #0"), concat!("movi v", $high, ".2d, #0"),)+
                    ".balign 64", "2:",
                    $(concat!("ldr q", $input, ", [{from}, #16]"),)+
                    column!(0, $([$input $low $high])+), column!(1, $([$input $low $high])+),
                    column!(2, $([$input $low $high])+), column!(3, $([$input $low $high])+),
                    "subs {n}, {n}, #1", "b.ne 2b", ".arch_extension nosimd", ".arch_extension nofp",
                    from = in(reg) NUMBERS.as_ptr(), n = inout(reg) TURNS => _, out("v30") _, out("v31") _,
                    out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _, out("v7") _,
                    out("v8") _, out("v9") _, out("v10") _, out("v11") _, out("v12") _, out("v13") _, out("v14") _, out("v15") _,
                    out("v16") _, out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _, out("v22") _, out("v23") _,
                    options(nostack, readonly))
            }
        };
        (0..64).for_each(|_| round());
        let mut samples = Samples::begin($name);
        while !samples.is_full() {
            let since = now();
            (0..4).for_each(|_| round());
            samples.add(now() - since, 4 * TURNS);
        }
        samples.tell();
    }};
}

extern "C" fn main() {
    // Floating point for both levels.
    set!("cpacr_el1", 3 << 20);
    rows!("four rows by eight columns", [16 0 1] [17 2 3] [18 4 5] [19 6 7]);
    rows!("six rows by eight columns", [16 0 1] [17 2 3] [18 4 5] [19 6 7] [20 8 9] [21 10 11]);
    rows!("eight rows by eight columns", [16 0 1] [17 2 3] [18 4 5] [19 6 7] [20 8 9] [21 10 11] [22 12 13] [23 14 15]);
}
