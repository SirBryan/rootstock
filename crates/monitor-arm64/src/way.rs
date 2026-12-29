//! Into guest code and out of it, and the CPU's registers that the monitor sets.
use core::arch::{asm, global_asm};
use core::mem::offset_of;

use state::{Cpu, Flags, Vcpu, to_arm};
use unit::FlagsAt;

use crate::log;

/// Where the way in and out keeps what `Cpu` has no other place for: its scratch words.
const SPSR: usize = 0;
const ESR: usize = 1;
const FAR: usize = 2;
/// TPIDR_EL0, in which a stub keeps a register of the guest's.
const LENT: usize = 3;

const fn scratch(n: usize) -> usize {
    offset_of!(Cpu, scratch) + 8 * n
}

/// Why guest code stopped.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Stop {
    /// The CPU's ESR_EL1 and FAR_EL1.
    Exception {
        esr: u64,
        far: u64,
    },
    Interrupt,
}

global_asm!(
    ".macro from_el0 kind",
    ".balign 128",
    "stp x0, x1, [sp, #-16]!",
    "ldr x0, [sp, #16]",
    "mov x1, #\\kind",
    "b 2f",
    ".endm",
    ".macro never kind",
    ".balign 128",
    "mov x0, #\\kind",
    "b 1f",
    ".endm",
    ".balign 2048",
    ".global vectors",
    "vectors:",
    ".irp kind, 0, 1, 2, 3, 4, 5, 6, 7",
    "never \\kind",
    ".endr",
    "from_el0 0",
    "from_el0 1",
    "never 10",
    "never 11",
    ".irp kind, 12, 13, 14, 15",
    "never \\kind",
    ".endr",
    ".balign 128",
    "1:",
    "mrs x1, esr_el1",
    "mrs x2, elr_el1",
    "mrs x3, far_el1",
    "bl {lost}",
    "2:",
    "stp x2, x3, [x0, #{x} + 16]",
    "stp x4, x5, [x0, #{x} + 32]",
    "stp x6, x7, [x0, #{x} + 48]",
    "stp x8, x9, [x0, #{x} + 64]",
    "stp x10, x11, [x0, #{x} + 80]",
    "stp x12, x13, [x0, #{x} + 96]",
    "stp x14, x15, [x0, #{x} + 112]",
    "stp x16, x17, [x0, #{x} + 128]",
    "stp x18, x19, [x0, #{x} + 144]",
    "stp x20, x21, [x0, #{x} + 160]",
    "stp x22, x23, [x0, #{x} + 176]",
    "stp x24, x25, [x0, #{x} + 192]",
    "stp x26, x27, [x0, #{x} + 208]",
    "stp x28, x29, [x0, #{x} + 224]",
    "mrs x2, sp_el0",
    "stp x30, x2, [x0, #{x} + 240]",
    "ldp x2, x3, [sp], #16",
    "stp x2, x3, [x0, #{x}]",
    "mrs x2, elr_el1",
    "str x2, [x0, #{pc}]",
    "mrs x2, spsr_el1",
    "str x2, [x0, #{spsr}]",
    "mrs x2, esr_el1",
    "str x2, [x0, #{esr}]",
    "mrs x2, far_el1",
    "str x2, [x0, #{far}]",
    "mrs x2, tpidr_el0",
    "str x2, [x0, #{lent}]",
    "mov x0, x1",
    "ldp x19, x20, [sp, #16]",
    "ldp x21, x22, [sp, #32]",
    "ldp x23, x24, [sp, #48]",
    "ldp x25, x26, [sp, #64]",
    "ldp x27, x28, [sp, #80]",
    "ldp x29, x30, [sp, #96]",
    "add sp, sp, #112",
    "ret",
    // x0: the `Vcpu`. Returns at the next exception.
    ".global enter_guest",
    "enter_guest:",
    "sub sp, sp, #112",
    "str x0, [sp]",
    "stp x19, x20, [sp, #16]",
    "stp x21, x22, [sp, #32]",
    "stp x23, x24, [sp, #48]",
    "stp x25, x26, [sp, #64]",
    "stp x27, x28, [sp, #80]",
    "stp x29, x30, [sp, #96]",
    "ldr x2, [x0, #{pc}]",
    "msr elr_el1, x2",
    "ldr x2, [x0, #{spsr}]",
    "msr spsr_el1, x2",
    "ldr x2, [x0, #{lent}]",
    "msr tpidr_el0, x2",
    "ldp x30, x2, [x0, #{x} + 240]",
    "msr sp_el0, x2",
    "ldp x2, x3, [x0, #{x} + 16]",
    "ldp x4, x5, [x0, #{x} + 32]",
    "ldp x6, x7, [x0, #{x} + 48]",
    "ldp x8, x9, [x0, #{x} + 64]",
    "ldp x10, x11, [x0, #{x} + 80]",
    "ldp x12, x13, [x0, #{x} + 96]",
    "ldp x14, x15, [x0, #{x} + 112]",
    "ldp x16, x17, [x0, #{x} + 128]",
    "ldp x18, x19, [x0, #{x} + 144]",
    "ldp x20, x21, [x0, #{x} + 160]",
    "ldp x22, x23, [x0, #{x} + 176]",
    "ldp x24, x25, [x0, #{x} + 192]",
    "ldp x26, x27, [x0, #{x} + 208]",
    "ldp x28, x29, [x0, #{x} + 224]",
    "ldp x0, x1, [x0, #{x}]",
    "eret",
    x = const offset_of!(Cpu, x),
    pc = const offset_of!(Cpu, pc),
    spsr = const scratch(SPSR),
    esr = const scratch(ESR),
    far = const scratch(FAR),
    lent = const scratch(LENT),
    lost = sym lost,
);
// The assembly counts on this.
const _: () =
    assert!(offset_of!(Vcpu, cpu) == 0 && offset_of!(Cpu, sp) == offset_of!(Cpu, x) + 31 * 8);

unsafe extern "C" {
    fn enter_guest(vcpu: *mut Vcpu) -> u64;
}

/// An exception that guest code can't raise: a fault of the monitor's own, or of the machine.
extern "C" fn lost(kind: u64, esr: u64, elr: u64, far: u64) -> ! {
    log::crash(format_args!(
        "exception {kind} at {elr:#x}: ESR {esr:#x}, FAR {far:#x}"
    ))
}

/// Runs guest code from the state in `vcpu` until it stops. The vector registers, FPCR and FPSR stay in the
/// CPU: [`load_vectors`] and [`store_vectors`].
///
/// # Safety
/// The page tables and the other registers are the guest's, by its present level.
pub(crate) unsafe fn enter(vcpu: &mut Vcpu) -> Stop {
    // SAFETY: the caller's.
    unsafe { enter_masked(vcpu, false) }
}

/// The same, and with `masked` no interrupt stops it.
///
/// # Safety
/// As for [`enter`]. Masked code ends soon.
pub(crate) unsafe fn enter_masked(vcpu: &mut Vcpu, masked: bool) -> Stop {
    const DAIF: u64 = 15 << 6;
    let cpu = &mut vcpu.cpu;
    // EL0.
    let mask = if masked { DAIF } else { 0 };
    cpu.scratch[SPSR] = u64::from(to_arm(FlagsAt::Saved, cpu.flags, 0)) | mask;
    // SAFETY: the caller's word: guest code reaches nothing that is ours but the registers in `Private`, which are its
    // kernel's.
    let interrupt = unsafe { enter_guest(vcpu) } != 0;
    let cpu = &mut vcpu.cpu;
    cpu.flags = Flags::from_arm(cpu.scratch[SPSR] as u32 & 0xf000_0000);
    if interrupt {
        Stop::Interrupt
    } else {
        Stop::Exception {
            esr: cpu.scratch[ESR],
            far: cpu.scratch[FAR],
        }
    }
}

/// The guest's register that a stub has put into TPIDR_EL0.
pub(crate) fn lent(cpu: &Cpu) -> u64 {
    cpu.scratch[LENT]
}

macro_rules! vectors {
    ($op:literal, $at:expr) => {
        asm!(
            ".arch_extension fp",
            ".arch_extension simd",
            concat!($op, " q0, q1, [{at}]"),
            concat!($op, " q2, q3, [{at}, #32]"),
            concat!($op, " q4, q5, [{at}, #64]"),
            concat!($op, " q6, q7, [{at}, #96]"),
            concat!($op, " q8, q9, [{at}, #128]"),
            concat!($op, " q10, q11, [{at}, #160]"),
            concat!($op, " q12, q13, [{at}, #192]"),
            concat!($op, " q14, q15, [{at}, #224]"),
            concat!($op, " q16, q17, [{at}, #256]"),
            concat!($op, " q18, q19, [{at}, #288]"),
            concat!($op, " q20, q21, [{at}, #320]"),
            concat!($op, " q22, q23, [{at}, #352]"),
            concat!($op, " q24, q25, [{at}, #384]"),
            concat!($op, " q26, q27, [{at}, #416]"),
            concat!($op, " q28, q29, [{at}, #448]"),
            concat!($op, " q30, q31, [{at}, #480]"),
            at = in(reg) $at,
            options(nostack, preserves_flags),
        )
    };
}

/// The bits of FPCR that an ARMv8.0 CPU has: AHP, DN, FZ and the rounding. Those for half precision are kept
/// in `Cpu::fpcr` alone, as the instructions they are for are not the CPU's.
pub(crate) const FPCR: u32 = 0x07c0_0000;

/// The CPU's vector registers and FPSR to `cpu`, by its number, as the monitor's target has no name for it. FPCR is there already: a write of it traps.
pub(crate) fn store_vectors(cpu: &mut Cpu) {
    // SAFETY: this code uses none of these registers, and the place has room for all.
    unsafe { vectors!("stp", cpu.v.as_mut_ptr()) };
    let fpsr: u64;
    // SAFETY: only reads a register.
    unsafe { asm!("mrs {}, s3_3_c4_c4_1", out(reg) fpsr, options(nostack, preserves_flags)) };
    cpu.set_fpsr(fpsr as u32);
}

/// And back, with FPCR.
pub(crate) fn load_vectors(cpu: &Cpu) {
    // SAFETY: as above.
    unsafe { vectors!("ldp", cpu.v.as_ptr()) };
    let (fpcr, fpsr) = (u64::from(cpu.fpcr & FPCR), u64::from(cpu.fpsr()));
    // SAFETY: nothing here depends on them.
    unsafe {
        asm!("msr s3_3_c4_c4_0, {}", "msr s3_3_c4_c4_1, {}", in(reg) fpcr, in(reg) fpsr, options(nostack, preserves_flags));
    };
}

macro_rules! read {
    ($name:literal) => {{
        let value: u64;
        // SAFETY: reading this register changes nothing.
        unsafe { core::arch::asm!(concat!("mrs {}, ", $name), out(reg) value, options(nomem, nostack, preserves_flags)) };
        value
    }};
}
pub(crate) use read;

/// Writes a system register. What that does to guest or monitor is the caller's to know, in an unsafe block.
macro_rules! write {
    ($name:literal, $value:expr) => {{
        let value: u64 = $value;
        core::arch::asm!(concat!("msr ", $name, ", {}"), in(reg) value, options(nostack, preserves_flags))
    }};
}
pub(crate) use write;

/// `ISB`.
pub(crate) fn synchronize() {
    // SAFETY: a barrier.
    unsafe { asm!("isb", options(nostack, preserves_flags)) };
}

/// Forgets, on all vCPUs, what is mapped at `va` under any address space's number.
pub(crate) fn forget(va: u64) {
    // SAFETY: a TLB holds nothing that the tables don't.
    unsafe {
        asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) va >> 12 & 0xfff_ffff_ffff,
            options(nostack, preserves_flags));
    };
}

/// The same for each of these addresses, with one wait for all.
pub(crate) fn forget_each(at: &[u64]) {
    // SAFETY: as above.
    unsafe { asm!("dsb ishst", options(nostack, preserves_flags)) };
    for va in at {
        // SAFETY: as above.
        unsafe {
            asm!("tlbi vaae1is, {}", in(reg) va >> 12 & 0xfff_ffff_ffff, options(nostack, preserves_flags));
        };
    }
    // SAFETY: it only waits.
    unsafe { asm!("dsb ish", "isb", options(nostack, preserves_flags)) };
}

/// The CPU has been told to forget what it knew, so tables that nothing leads to any more can become something else. Without it
/// they can't be freed: a walk that began before might read them still, and no test on a Cortex-A72 has seen one do so.
pub(crate) struct Forgotten(());

/// Forgets all but the global mappings of one address space's number.
pub(crate) fn forget_space(asid: u16) -> Forgotten {
    // SAFETY: as above.
    unsafe {
        asm!("dsb ishst", "tlbi aside1is, {}", "dsb ish", "isb", in(reg) u64::from(asid) << 48,
            options(nostack, preserves_flags));
    };
    Forgotten(())
}

/// Forgets everything, on all vCPUs.
pub(crate) fn forget_everywhere() {
    // SAFETY: as above.
    unsafe {
        asm!(
            "dsb ishst",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags)
        );
    };
}

/// Forgets everything of this vCPU's.
pub(crate) fn forget_all() -> Forgotten {
    // SAFETY: as above.
    unsafe {
        asm!(
            "dsb nshst",
            "tlbi vmalle1",
            "dsb nsh",
            "isb",
            options(nostack, preserves_flags)
        );
    };
    Forgotten(())
}

/// Has what was written to the `len` bytes at `at` seen by the CPU's fetches after the next [`fetch_again`], of any
/// address.
///
/// # Safety
/// They are mapped memory.
pub(crate) unsafe fn written(at: *const u8, len: usize) {
    const LINE: usize = 64;
    let first = at.addr() & !(LINE - 1);
    for line in (first..at.addr() + len).step_by(LINE) {
        // SAFETY: the caller's; it changes nothing but caches.
        unsafe { asm!("dc cvau, {}", in(reg) line, options(nostack, preserves_flags)) };
    }
}

/// Lets the CPU run what was written to the `len` bytes at `at`.
///
/// # Safety
/// They are mapped memory.
pub(crate) unsafe fn fetch_again(at: *const u8, len: usize) {
    // SAFETY: the caller's.
    unsafe { written(at, len) };
    // The code is run at another address than this, so all of the instruction cache goes.
    // SAFETY: caches alone.
    unsafe {
        asm!(
            "dsb ish",
            "ic ialluis",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags)
        )
    };
}

/// Has the line at `at` come nearer to the CPU. No address is wrong for this.
#[inline]
pub(crate) fn prefetch(at: *const u8) {
    // SAFETY: a hint, which neither faults nor writes.
    unsafe {
        asm!("prfm pldl1keep, [{}]", in(reg) at, options(nostack, preserves_flags, readonly));
    };
}

macro_rules! plain {
    ($word:literal, $($value:tt)*) => {
        // SAFETY: the caller's.
        unsafe { asm!($word, $($value)*, options(nostack, preserves_flags)) }
    };
}

/// One access of 1, 2, 4 or 8 bytes by a plain instruction, the only kind whose exit from the virtual
/// machine tells KVM all it needs to know.
///
/// # Safety
/// `at` is mapped, and a multiple of `bytes`; a device answers a read as that device does.
pub(crate) unsafe fn load(at: *const u8, bytes: usize) -> u64 {
    let value: u64;
    match bytes {
        1 => plain!("ldrb {0:w}, [{1}]", out(reg) value, in(reg) at),
        2 => plain!("ldrh {0:w}, [{1}]", out(reg) value, in(reg) at),
        4 => plain!("ldr {0:w}, [{1}]", out(reg) value, in(reg) at),
        _ => plain!("ldr {0}, [{1}]", out(reg) value, in(reg) at),
    }
    value
}

/// The same for a store.
///
/// # Safety
/// As for [`load`], and nothing of the monitor's own is there.
pub(crate) unsafe fn store(at: *mut u8, bytes: usize, value: u64) {
    match bytes {
        1 => plain!("strb {0:w}, [{1}]", in(reg) value, in(reg) at),
        2 => plain!("strh {0:w}, [{1}]", in(reg) value, in(reg) at),
        4 => plain!("str {0:w}, [{1}]", in(reg) value, in(reg) at),
        _ => plain!("str {0}, [{1}]", in(reg) value, in(reg) at),
    }
}

/// The guest's instructions that go through or not by its own word, as bits of SCTLR_EL1.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Allowed(u64);

impl Allowed {
    /// By the guest's own SCTLR_EL1 and level. With its MMU off all memory is a device's: an access has to be
    /// aligned, and no block can be zeroed. The monitor's own accesses always are.
    pub(crate) fn of(sctlr: u64, el0: bool) -> Allowed {
        const MMU: u64 = 1 << 0;
        const ALIGNED: u64 = 1 << 1;
        const EL1_SP: u64 = 1 << 3;
        const EL0_SP: u64 = 1 << 4;
        const DC_ZVA: u64 = 1 << 14;
        const WFE: u64 = 1 << 18;
        /// DC by address, and IC. No page with such a word of a program's, or with a kernel's IC, runs itself: they trap in a
        /// copy. So this is the same at both levels, and a system call changes nothing here.
        const CACHES: u64 = 1 << 26;
        let mut allowed = if el0 {
            sctlr & (EL0_SP | DC_ZVA | WFE)
        } else {
            DC_ZVA | WFE | if sctlr & EL1_SP != 0 { EL0_SP } else { 0 }
        };
        allowed |= CACHES | sctlr & ALIGNED;
        if sctlr & MMU == 0 {
            allowed = allowed & !DC_ZVA | ALIGNED;
        }
        Allowed(allowed)
    }

    pub(crate) fn set(self) {
        // SAFETY: none of these bits is about EL1.
        unsafe { write!("sctlr_el1", crate::start::SCTLR | self.0) };
    }
}

/// The word that the CPU has at `va` now, whether it is the guest's or stands in a copy.
pub(crate) fn fetched(va: u64) -> Option<u32> {
    const FAILED: u64 = 1;
    let found: u64;
    // SAFETY: it only asks the CPU how it translates an address.
    unsafe {
        asm!("at s1e1r, {}", "isb", "mrs {}, par_el1", in(reg) va, out(reg) found, options(nostack, preserves_flags));
    };
    let at = found & 0xf_ffff_f000 | va & 0xffc;
    // SAFETY: the tables lead to nothing but memory, which stays readable here, whoever has it by now.
    (found & FAILED == 0).then(|| unsafe { load(crate::start::at(at), 4) as u32 })
}

/// Sleeps until there is an interrupt, which stays masked.
pub(crate) fn sleep() {
    // SAFETY: it waits, and no more.
    unsafe { asm!("dsb sy", "wfi", options(nostack, preserves_flags)) };
}

/// PSCI, the machine's own.
pub(crate) fn firmware(function: u64, [a, b, c]: [u64; 3]) -> u64 {
    let answer;
    // SAFETY: KVM's calls keep to the convention: all but X0 to X17 stays.
    unsafe {
        asm!("hvc #0", inlateout("x0") function => answer, in("x1") a, in("x2") b, in("x3") c,
            clobber_abi("C"), options(nostack));
    };
    answer
}

/// Switches the machine off.
pub(crate) fn off() -> ! {
    const SYSTEM_OFF: u64 = 0x8400_0008;
    loop {
        firmware(SYSTEM_OFF, [0; 3]);
        sleep();
    }
}

/// An entry that was written to a page table, where there was none, is seen by the next walk.
pub(crate) fn store_is_seen() {
    // SAFETY: barriers.
    unsafe { asm!("dsb ishst", "isb", options(nostack, preserves_flags)) };
}
