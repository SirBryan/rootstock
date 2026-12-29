//! Reads and writes of a device's registers, which only the VMM can answer. As with a driver, one instruction does it, on one page,
//! again and again. `cargo run --release -p run-vm --example exits` tells what the same costs in a machine without the monitor.
use core::arch::asm;

use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, reach};

const TIMES: u64 = 200;
/// The serial port's flags, and its mask of interrupts, which nobody uses here.
const FLAGS: u64 = bare::SERIAL + 0x18;
const MASK: u64 = bare::SERIAL + 0x38;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

fn reads() {
    // SAFETY: reads a register of a device, which does nothing else.
    unsafe {
        asm!(".balign 64", "2:", "ldr {value:w}, [{at}]", "subs {n}, {n}, #1", "b.ne 2b",
            at = in(reg) reach::<u32>(FLAGS), n = inout(reg) TIMES => _, value = out(reg) _)
    };
}

fn writes() {
    // SAFETY: no interrupt is let through, as before.
    unsafe {
        asm!(".balign 64", "2:", "str wzr, [{at}]", "subs {n}, {n}, #1", "b.ne 2b",
            at = in(reg) reach::<u32>(MASK), n = inout(reg) TIMES => _)
    };
}

extern "C" fn main() {
    for (name, some) in [
        ("a read of a device", reads as fn()),
        ("a write to a device", writes),
    ] {
        some();
        some();
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            let since = now();
            some();
            samples.add(now() - since, TIMES);
        }
        samples.tell();
    }
}
