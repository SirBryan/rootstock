//! The vCPU's local interrupt controller, in x2APIC mode: registers are MSRs, and no page of it is
//! mapped.
use core::arch::asm;

use crate::x86::{MSR_APIC_BASE, MSR_TSC_DEADLINE, rdmsr, wrmsr};

/// Another vCPU wants something.
pub(crate) const REQUEST: u8 = 0xe1;
pub(crate) const TIMER: u8 = 0xe2;
pub(crate) const SPURIOUS: u8 = 0xff;

const TASK_PRIORITY: u32 = 0x808;
const END: u32 = 0x80b;
const SPURIOUS_VECTOR: u32 = 0x80f;
const COMMAND: u32 = 0x830;
const TIMER_ENTRY: u32 = 0x832;
const DEADLINE_MODE: u64 = 2 << 17;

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
    // A write to an x2APIC register serializes nothing, and MFENCE alone lets it overtake.
    // SAFETY: every x86-64 CPU has both, and they only order memory accesses.
    unsafe { asm!("mfence", "lfence", options(nostack, preserves_flags)) };
    // SAFETY: a fixed interrupt on a vector of ours; a vCPU that isn't there gets none.
    unsafe { wrmsr(COMMAND, u64::from(cpu) << 32 | 1 << 14 | u64::from(vector)) };
}

/// Asks for [`TIMER`] when the time-stamp counter reaches `at`; 0 takes the wish back.
pub(crate) fn deadline(at: u64) {
    // SAFETY: the register takes any value.
    unsafe { wrmsr(MSR_TSC_DEADLINE, at) };
}
