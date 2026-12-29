//! What each kind of atomic and ordered access takes where nobody else has its line, as nearly all have it in an operating system's
//! kernel: locks and counters. A loop does one and nothing else; the first part is the loop alone. The last is a pair of exclusives with a
//! load in between, as whoever takes the first node off a list has it, by a vCPU alone and beside three that run code of their own.
use core::arch::asm;

use crate::cases::common::{Line, together};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach};

const TIMES: u64 = 4096;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

macro_rules! part {
    ($name:expr, $at:expr, $($code:literal),+) => {{
        let round = || {
            // SAFETY: the code reads and writes the 16 bytes at `$at` and changes these registers.
            unsafe {
                asm!(".arch_extension lse", ".balign 64", "2:", $($code,)+ "subs {n}, {n}, #1", "b.ne 2b",
                    n = inout(reg) TIMES => _, in("x9") $at, inout("x1") 1_u64 => _, out("x2") _, inout("x3") 0_u64 => _,
                    out("x4") _, out("x5") _, options(nostack))
            }
        };
        (0..64).for_each(|_| round());
        let mut samples = Samples::begin($name);
        while !samples.is_full() {
            let since = now();
            (0..4).for_each(|_| round());
            samples.add(now() - since, 4 * TIMES);
        }
        samples.tell();
    }};
}

extern "C" fn main() {
    let at: *mut u64 = reach(fresh(1));
    part!("the loop alone", at, "nop");
    part!("LDADD", at, "ldadd x1, x2, [x9]");
    part!("LDADDAL of 4 bytes", at, "ldaddal w1, w2, [x9]");
    part!("STADD", at, "stadd x1, [x9]");
    part!("LDSET", at, "ldset x1, x2, [x9]");
    part!("STCLR", at, "stclr x1, [x9]");
    part!("SWP", at, "swp x1, x2, [x9]");
    part!("LDR and CASAL", at, "ldr x2, [x9]", "casal x2, x1, [x9]");
    part!(
        "a lock taken by CASA and given back by STLR",
        at,
        "mov w2, wzr",
        "casa w2, w1, [x9]",
        "stlr wzr, [x9]"
    );
    part!(
        "LDXR and STXR",
        at,
        "ldxr x2, [x9]",
        "add x2, x2, #1",
        "stxr w4, x2, [x9]"
    );
    part!(
        "CASPAL",
        at,
        "ldp x2, x3, [x9]",
        "mov x4, x2",
        "mov x5, x3",
        "caspal x2, x3, x4, x5, [x9]"
    );
    part!("LDAR", at, "ldar x2, [x9]");
    part!("STLR", at, "stlr x1, [x9]");
    part!("DMB ISH", at, "dmb ish");
    for name in [
        "LDXR, LDR and STXR until it stores",
        "the same beside three vCPUs that run",
    ] {
        part!(
            name,
            at,
            "3:",
            "ldxr x2, [x9]",
            "eor x5, x2, x2",
            "ldr x5, [x9, x5]",
            "stxr w4, x2, [x9]",
            "cbnz w4, 3b"
        );
        if BUSY.get() == 0 {
            together(CPUS);
            BUSY.wait_for(|busy| busy == CPUS - 1);
        }
    }
}

const CPUS: u64 = 4;
/// So many of the others run.
static BUSY: Line = Line::new();

pub(crate) fn other() -> ! {
    BUSY.add(1);
    loop {
        // SAFETY: it does nothing. A hint to wait would leave the ARM code.
        unsafe { asm!("nop", options(nomem, nostack)) };
    }
}
