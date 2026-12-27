//! The interrupt controller, a GICv3: its registers in memory and each vCPU's interface to it.
use bare::{GICD, GICR};

use crate::mmu::reach;
use crate::start::number;

/// Offsets in the distributor, and in the second half of a redistributor for interrupts 0 to 31.
pub(crate) const GROUP: u64 = 0x80;
pub(crate) const ENABLE: u64 = 0x100;
pub(crate) const DISABLE: u64 = 0x180;
pub(crate) const PEND: u64 = 0x200;
pub(crate) const UNPEND: u64 = 0x280;
pub(crate) const ACTIVATE: u64 = 0x300;
pub(crate) const PRIORITY: u64 = 0x400;
pub(crate) const CONFIGURE: u64 = 0xc00;
const ROUTE: u64 = 0x6000;
pub(crate) const REDISTRIBUTOR: u64 = 0x2_0000;
/// What the acknowledge registers give where there is nothing.
pub(crate) const NONE: u64 = 1023;
/// The timers' interrupts, virtual and physical.
pub(crate) const VIRTUAL: u64 = 27;
pub(crate) const PHYSICAL: u64 = 30;

pub(crate) fn get(at: u64) -> u32 {
    // SAFETY: a register of the interrupt controller; the programs know what reading does.
    unsafe { reach::<u32>(at).read_volatile() }
}

pub(crate) fn put(at: u64, value: u32) {
    // SAFETY: as above.
    unsafe { reach::<u32>(at).write_volatile(value) };
}

/// The frame with an interrupt's registers: this vCPU's own below 32.
pub(crate) fn frame(interrupt: u64) -> u64 {
    if interrupt < 32 {
        GICR + REDISTRIBUTOR * number() as u64 + 0x1_0000
    } else {
        GICD
    }
}

/// Reads an interrupt's bit in one of the sets of bits.
pub(crate) fn bit(set: u64, interrupt: u64) -> bool {
    get(frame(interrupt) + set + interrupt / 32 * 4) >> (interrupt % 32) & 1 != 0
}

/// Writes an interrupt's bit there, and nothing for the others.
pub(crate) fn mark(set: u64, interrupt: u64) {
    put(
        frame(interrupt) + set + interrupt / 32 * 4,
        1 << (interrupt % 32),
    );
}

pub(crate) fn set_priority(interrupt: u64, priority: u8) {
    // SAFETY: a register of the interrupt controller.
    unsafe { reach::<u8>(frame(interrupt) + PRIORITY + interrupt).write_volatile(priority) };
}

/// Sends a shared interrupt to a vCPU.
pub(crate) fn route(interrupt: u64, cpu: u64) {
    // SAFETY: as above.
    unsafe { reach::<u64>(GICD + ROUTE + interrupt * 8).write_volatile(cpu) };
}

/// Switches the distributor on, once for all vCPUs: affinity routing, both groups.
pub(crate) fn start() {
    put(GICD, 0);
    wait_for_writes();
    put(GICD, 1 << 4);
    wait_for_writes();
    put(GICD, 1 << 4 | 3);
    wait_for_writes();
}

fn wait_for_writes() {
    while get(GICD) >> 31 != 0 {
        core::hint::spin_loop();
    }
}

/// Switches this vCPU's part on. Its own interrupts are in group 1 with priority 0xa0, all but the
/// SGIs disabled.
pub(crate) fn join() {
    let own = GICR + REDISTRIBUTOR * number() as u64;
    put(own + 0x14, 0);
    // ChildrenAsleep.
    while get(own + 0x14) & 1 << 2 != 0 {
        core::hint::spin_loop();
    }
    put(frame(0) + GROUP, u32::MAX);
    put(frame(0) + DISABLE, 0xffff_0000);
    put(frame(0) + ENABLE, 0xffff);
    (0..32).for_each(|interrupt| set_priority(interrupt, 0xa0));
    set!("s3_0_c12_c12_5", 7); // ICC_SRE_EL1
    set!("s3_0_c4_c6_0", 0xff); // ICC_PMR_EL1
    set!("s3_0_c12_c12_3", 0); // ICC_BPR1_EL1
    set!("s3_0_c12_c12_4", 0); // ICC_CTLR_EL1
    set!("s3_0_c12_c12_7", 1); // ICC_IGRPEN1_EL1
}

/// Takes the most urgent interrupt of group 1, or [`NONE`].
pub(crate) fn acknowledge() -> u64 {
    let interrupt = read!("s3_0_c12_c12_0");
    // SAFETY: only waits, until the acknowledgement counts.
    unsafe { core::arch::asm!("dsb sy", "isb") };
    interrupt
}

/// Ends an interrupt, or with EOImode 1 only its priority.
pub(crate) fn end(interrupt: u64) {
    set!("s3_0_c12_c12_1", interrupt);
}

/// Ends an interrupt whose priority has been dropped.
pub(crate) fn deactivate(interrupt: u64) {
    set!("s3_0_c12_c11_1", interrupt);
}

/// Sends an SGI to the vCPUs of a set of bits, 0 to 15.
pub(crate) fn send(interrupt: u64, to: u64) {
    // SAFETY: only waits: what was written before is there for who gets the interrupt.
    unsafe { core::arch::asm!("dsb ish") };
    set!("s3_0_c12_c11_5", interrupt << 24 | to);
}

/// Sends an SGI to all vCPUs but this one.
pub(crate) fn send_others(interrupt: u64) {
    // SAFETY: as above.
    unsafe { core::arch::asm!("dsb ish") };
    set!("s3_0_c12_c11_5", interrupt << 24 | 1 << 40);
}

/// Whether an IRQ and an FIQ are waiting for PSTATE to let them in: ISR_EL1's I and F.
pub(crate) fn waiting() -> (u64, u64) {
    let isr = read!("isr_el1");
    (isr >> 7 & 1, isr >> 6 & 1)
}

/// Lets interrupts in for one moment.
pub(crate) fn open() {
    // SAFETY: the handler keeps all registers.
    unsafe { core::arch::asm!("msr daifclr, #3", "isb", "nop", "msr daifset, #3", "isb") };
}
