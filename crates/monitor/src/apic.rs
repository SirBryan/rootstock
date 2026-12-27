//! The vCPU's local interrupt controller, in x2APIC mode: registers are MSRs, and no page of it is
//! mapped.
use core::arch::asm;

use crate::counts::{self, Them, What};
use crate::x86::{MSR_APIC_BASE, MSR_TSC_DEADLINE, rdmsr, wrmsr};

/// Another vCPU wants something.
pub(crate) const REQUEST: u8 = 0xe1;
pub(crate) const TIMER: u8 = 0xe2;
/// Something waits for this vCPU in the ARM interrupt controller, or it is switched on.
pub(crate) const LOOK: u8 = 0xe3;
pub(crate) const SPURIOUS: u8 = 0xff;

const TASK_PRIORITY: u32 = 0x808;
const END: u32 = 0x80b;
const SPURIOUS_VECTOR: u32 = 0x80f;
/// The interrupts from 0xe0 on that came and are not taken yet.
const REQUESTED: u32 = 0x827;
const COMMAND: u32 = 0x830;
const TIMER_ENTRY: u32 = 0x832;
const DEADLINE_MODE: u64 = 2 << 17;
#[cfg(feature = "selftest")]
const PERIODIC: u64 = 1 << 17;

/// Turns the controller on. Its number stays the vCPU's own, which the VMM gave it.
pub(crate) fn init() {
    // SAFETY: every x86-64 CPU has the register.
    let base = unsafe { rdmsr(MSR_APIC_BASE) };
    for (register, value) in [
        (MSR_APIC_BASE, base | 1 << 11 | 1 << 10),
        (TASK_PRIORITY, 0),
        (SPURIOUS_VECTOR, 1 << 8 | u64::from(SPURIOUS)),
        (TIMER_ENTRY, DEADLINE_MODE | u64::from(TIMER)),
    ] {
        // SAFETY: the VMM promises the controller, x2APIC mode, which the first write turns on, and
        // the deadline timer; the vectors are ours and set up.
        unsafe { wrmsr(register, value) };
    }
}

/// The interrupt being handled is done.
pub(crate) fn end() {
    // SAFETY: the register takes 0 at any time.
    unsafe { wrmsr(END, 0) };
}

/// Interrupts vCPU `cpu` with `vector`. What was written before is seen by its handler.
pub(crate) fn send(cpu: u32, vector: u8) {
    order();
    let command = u64::from(cpu) << 32 | 1 << 14 | u64::from(vector);
    // SAFETY: a fixed interrupt on a vector of ours; a vCPU that isn't there gets none.
    counts::sends(
        kind(vector),
        |other| other == cpu,
        || unsafe { wrmsr(COMMAND, command) },
    );
}

/// The same for every other vCPU.
pub(crate) fn send_others(vector: u8) {
    const ALL_BUT_SELF: u64 = 3 << 18;
    order();
    let command = ALL_BUT_SELF | 1 << 14 | u64::from(vector);
    // SAFETY: as in `send`.
    counts::sends(
        kind(vector),
        |_| true,
        || unsafe { wrmsr(COMMAND, command) },
    );
}

const fn kind(vector: u8) -> fn(Them) -> What {
    if vector == LOOK {
        What::Call
    } else {
        What::Ask
    }
}

/// A write to an x2APIC register serializes nothing, and MFENCE alone lets it overtake.
fn order() {
    // SAFETY: every x86-64 CPU has both, and they only order memory accesses.
    unsafe { asm!("mfence", "lfence", options(nostack, preserves_flags)) };
}

/// Has [`TIMER`] come again and again, some milliseconds apart, or no more. A single one may come before the
/// vCPU sleeps that it is to wake.
#[cfg(feature = "selftest")]
pub(crate) fn ticks(on: bool) {
    const COUNT: u32 = 0x838;
    const DIVIDE: u32 = 0x83e;
    const BY_ONE: u64 = 0b1011;
    let (mode, count) = if on {
        (PERIODIC, 5_000_000)
    } else {
        (DEADLINE_MODE, 0)
    };
    for (register, value) in [
        (COUNT, 0),
        (TIMER_ENTRY, mode | u64::from(TIMER)),
        (DIVIDE, BY_ONE),
        (COUNT, count),
    ] {
        // SAFETY: the registers of the timer, whose vector is ours and set up.
        unsafe { wrmsr(register, value) };
    }
    order();
}

/// Whether [`TIMER`] came and is not taken yet, as interrupts are off.
pub(crate) fn timer_waits() -> bool {
    // SAFETY: a register of the controller, which reading does not change.
    let waiting = unsafe { rdmsr(REQUESTED) };
    waiting >> (TIMER - 0xe0) & 1 != 0
}

/// Asks for [`TIMER`] when the time-stamp counter reaches `at`; 0 takes the wish back.
pub(crate) fn deadline(at: u64) {
    // SAFETY: the register takes any value.
    unsafe { wrmsr(MSR_TSC_DEADLINE, at) };
}
