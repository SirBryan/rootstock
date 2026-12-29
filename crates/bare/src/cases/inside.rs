//! Three calls, one in the other, and in the last one something that translated code leaves to the monitor: what that costs, and what
//! it makes of the returns behind it.
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb};

const TIMES: u64 = 500;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Does `$code` with `x0` in the last of three functions, [`TIMES`] times.
macro_rules! inside {
    ($code:literal, $x0:expr) => {{
        let x0: u64 = $x0;
        // SAFETY: the functions change these registers and no memory, and `$code` puts back what is there.
        unsafe {
            core::arch::asm!(".balign 64", "2:", "bl 3f", "subs x12, x12, #1", "b.ne 2b", "b 6f",
                "3:", "mov x9, x30", "bl 4f", "ret x9", "4:", "mov x10, x30", "bl 5f", "ret x10", "5:", $code, "ret", "6:",
                inout("x0") x0 => _, inout("x12") TIMES => _, out("x9") _, out("x10") _, out("x30") _)
        }
    }};
}

extern "C" fn main() {
    let table = read!("ttbr0_el1");
    let nothing: fn(u64) = |_| inside!("nop", 0);
    let read: fn(u64) = |_| inside!("mrs x0, id_aa64mmfr0_el1", 0);
    let written: fn(u64) = |_| inside!("msr cntkctl_el1, x0", 0);
    let tables: fn(u64) = |table| inside!("msr ttbr0_el1, x0", table);
    let forgotten: fn(u64) = |_| inside!("tlbi vaae1, x0", 0x1234);
    for (name, round) in [
        ("three calls", nothing),
        ("three calls and a register read", read),
        ("three calls and a register written", written),
        ("three calls and TTBR0 written", tables),
        ("three calls and a TLBI", forgotten),
    ] {
        (0..8).for_each(|_| round(table));
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            let since = now();
            round(table);
            samples.add(now() - since, TIMES);
        }
        samples.tell();
    }
}
