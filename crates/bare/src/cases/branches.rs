//! A conditional branch whose target wants a register that only the other way has used. Compiled code is full of them: a few
//! instructions are skipped, and what is behind them goes on with the same values.
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb};

const ROUNDS: u64 = 100_000;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Rounds with one such branch and a call, behind which registers are where every unit expects them.
fn rounds(taken: u64) -> u64 {
    let since = now();
    // SAFETY: only registers that are named here, and code that ends behind it.
    unsafe {
        core::arch::asm!(
            ".balign 64",
            "2:",
            "tbnz {taken}, #0, 3f",
            "add x12, x12, #1",
            "add x12, x12, x13",
            "3:",
            "add x14, x12, x12",
            "eor x15, x14, x12",
            "bl 4f",
            "subs {rounds}, {rounds}, #1",
            "b.ne 2b",
            "b 5f",
            "4:",
            "ret",
            "5:",
            taken = in(reg) taken,
            rounds = inout(reg) ROUNDS => _,
            inout("x12") 0_u64 => _,
            inout("x13") 0_u64 => _,
            out("x14") _,
            out("x15") _,
            out("x30") _,
            options(nomem, nostack),
        );
    }
    now() - since
}

extern "C" fn main() {
    for (name, taken) in [("a branch that is taken", 1), ("one that is not", 0)] {
        rounds(taken);
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            samples.add(rounds(taken), ROUNDS);
        }
        samples.tell();
    }
}
