//! The vCPU's local interrupt controller, in x2APIC mode: registers are MSRs, and no page of it is
//! mapped.
//!
//! Where the CPU doesn't do the controller itself for a virtual machine, as most AMD CPUs in PCs, KVM does, and each
//! access leaves the machine for some 0.8 us. So the end of an interrupt is told in memory where KVM looks for it there
//! ([its documentation](https://docs.kernel.org/virt/kvm/x86/msr.html), under `MSR_KVM_EOI_EN`), and the timer is set
//! no more often than it must be: [`deadline_by`](crate::rest::deadline_by).
use core::arch::asm;
use core::sync::atomic::AtomicU32;

use crate::counts::{self, Exit, Them, What};
use crate::hearing;
use crate::percpu::me;
use crate::x86::{self, MSR_APIC_BASE, MSR_TSC_DEADLINE, rdmsr, wrmsr};

/// Another vCPU wants something.
pub(crate) const REQUEST: u8 = 0xe1;
pub(crate) const TIMER: u8 = 0xe2;
/// Something waits for this vCPU in the ARM interrupt controller, or it is switched on.
pub(crate) const LOOK: u8 = 0xe3;
pub(crate) const SPURIOUS: u8 = 0xff;

const TASK_PRIORITY: u32 = 0x808;
/// The first of eight registers with a bit for each vector that waits to be taken.
#[cfg(feature = "selftest")]
const WAITING: u32 = 0x820;
const END: u32 = 0x80b;
const SPURIOUS_VECTOR: u32 = 0x80f;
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

/// A word of each vCPU's in which KVM says, by bit 0, that taking the bit out ends the interrupt being handled.
#[repr(align(64))]
struct Ending(AtomicU32);

static ENDING: [Ending; abi::MAX_CPUS as usize] =
    [const { Ending(AtomicU32::new(0)) }; abi::MAX_CPUS as usize];

/// Has KVM look for the end of an interrupt in memory, if it does.
pub(crate) fn end_in_memory() {
    const IN_MEMORY: u32 = 1 << 6;
    const MSR_END: u32 = 0x4b56_4d04;
    const ON: u64 = 1;
    if x86::kvm_features() & IN_MEMORY != 0 {
        let at = crate::start::physical(&raw const ENDING[me().number as usize]);
        // SAFETY: the feature is there. The memory is a static of the image, aligned to 4 bytes as KVM wants it, and
        // nothing else ever is there.
        unsafe { wrmsr(MSR_END, at | ON) };
    }
}

/// The interrupt being handled is done.
pub(crate) fn end() {
    let word = ENDING[me().number as usize].0.as_ptr();
    let told: u8;
    // SAFETY: the word is this vCPU's. KVM changes it only while the vCPU doesn't run, so one instruction is one step
    // to it, as its documentation says.
    unsafe {
        asm!("btr dword ptr [{}], 0", "setc {}", in(reg) word, out(reg_byte) told, options(nostack));
    }
    if told != 0 {
        return;
    }
    // SAFETY: the register takes 0 at any time.
    counts::exit(Exit::End, || unsafe { wrmsr(END, 0) });
}

/// Interrupts vCPU `cpu` with `vector`. What was written before is seen by its handler.
pub(crate) fn send(cpu: u32, vector: u8) {
    order();
    let command = u64::from(cpu) << 32 | 1 << 14 | u64::from(vector);
    // SAFETY: a fixed interrupt on a vector of ours; a vCPU that isn't there gets none.
    counts::sends(
        kind(vector),
        |other| other == cpu,
        || counts::exit(Exit::Send, || unsafe { wrmsr(COMMAND, command) }),
    );
}

/// The same for each of `cpus`, a bit each by number, with one exit for up to 16 of them: x2APIC mode
/// gives a vCPU the logical address of its number's group of 16, in the high half, and a bit below. Newer Intel CPUs send
/// one to a single vCPU without an exit, but only by its number.
pub(crate) fn send_set(cpus: u64, vector: u8) {
    const LOGICAL: u64 = 1 << 11;
    if cpus.count_ones() < 2 {
        if cpus != 0 {
            send(cpus.trailing_zeros(), vector);
        }
        return;
    }
    order();
    let send = || {
        for group in 0..4 {
            let members = cpus >> (16 * group) & 0xffff;
            if members != 0 {
                let to = group << 16 | members;
                // SAFETY: as in `send`.
                counts::exit(Exit::Send, || unsafe {
                    wrmsr(COMMAND, to << 32 | LOGICAL | 1 << 14 | u64::from(vector))
                });
            }
        }
    };
    counts::sends(kind(vector), |other| cpus >> other & 1 != 0, send);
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
        || counts::exit(Exit::Send, || unsafe { wrmsr(COMMAND, command) }),
    );
}

const fn kind(vector: u8) -> fn(Them) -> What {
    if vector == LOOK {
        What::Call
    } else {
        What::Ask
    }
}

/// A write to an x2APIC register serializes nothing, and MFENCE alone lets it overtake what was written before, or be overtaken by a load
/// behind it: MFENCE is about loads and stores alone. LFENCE begins once all before it is done on this CPU, and nothing behind it begins before.
pub(crate) fn order() {
    // SAFETY: every x86-64 CPU has both, and they only order memory accesses.
    unsafe { asm!("mfence", "lfence", options(nostack, preserves_flags)) };
}

/// Has [`TIMER`] wait to be taken, as interrupts are off.
#[cfg(feature = "selftest")]
#[expect(
    clippy::disallowed_methods,
    reason = "for this vCPU's own timer, in a test"
)]
pub(crate) fn timer_waits() {
    deadline(x86::rdtsc());
    let (register, bit) = (WAITING + u32::from(TIMER) / 32, TIMER % 32);
    // SAFETY: only reads which interrupts wait.
    while unsafe { rdmsr(register) } >> bit & 1 == 0 {
        core::hint::spin_loop();
    }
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

/// Asks for [`TIMER`] when the time-stamp counter reaches `at`; 0 takes the wish back. It leaves the machine.
pub(crate) fn deadline(at: u64) {
    me().timer.set(at);
    hearing::set();
    // SAFETY: the register takes any value.
    counts::exit(Exit::Timer, || unsafe { wrmsr(MSR_TSC_DEADLINE, at) });
}
