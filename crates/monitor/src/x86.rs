//! The x86 instructions Rust has no word for.
use core::arch::asm;

pub(crate) const MSR_APIC_BASE: u32 = 0x1b;
/// What an Intel CPU says of its own faults.
const MSR_ARCH_CAPABILITIES: u32 = 0x10a;
pub(crate) const MSR_TSC_DEADLINE: u32 = 0x6e0;
pub(crate) const MSR_EFER: u32 = 0xc000_0080;
pub(crate) const MSR_STAR: u32 = 0xc000_0081;
pub(crate) const MSR_LSTAR: u32 = 0xc000_0082;
pub(crate) const MSR_FMASK: u32 = 0xc000_0084;
pub(crate) const MSR_GS_BASE: u32 = 0xc000_0101;

/// `syscall` is on.
pub(crate) const EFER_SCE: u64 = 1 << 0;

pub(crate) const CR0_WP: u64 = 1 << 16;
pub(crate) const CR4_PGE: u64 = 1 << 7;
pub(crate) const CR4_FSGSBASE: u64 = 1 << 16;
pub(crate) const CR4_PCIDE: u64 = 1 << 17;
pub(crate) const CR4_OSXSAVE: u64 = 1 << 18;
pub(crate) const CR4_SMEP: u64 = 1 << 20;
pub(crate) const CR4_SMAP: u64 = 1 << 21;

/// A model-specific register's value.
///
/// # Safety
/// The register exists.
pub(crate) unsafe fn rdmsr(n: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: the caller's; it reads no memory.
    unsafe {
        asm!("rdmsr", in("ecx") n, out("eax") low, out("edx") high,
            options(nomem, nostack, preserves_flags));
    }
    u64::from(high) << 32 | u64::from(low)
}

/// Writes a model-specific register.
///
/// # Safety
/// The register exists, takes this value, and nothing the program relies on breaks by it.
pub(crate) unsafe fn wrmsr(n: u32, value: u64) {
    // SAFETY: the caller's.
    unsafe {
        asm!("wrmsr", in("ecx") n, in("eax") value as u32, in("edx") (value >> 32) as u32,
            options(nostack, preserves_flags));
    }
}

macro_rules! control_register {
    ($read:ident, $write:ident, $name:literal) => {
        pub(crate) fn $read() -> u64 {
            let value: u64;
            // SAFETY: ring 0 may read it, and reading changes nothing.
            unsafe {
                asm!(concat!("mov {}, ", $name), out(reg) value,
                    options(nomem, nostack, preserves_flags));
            }
            value
        }

        /// # Safety
        /// The value is a valid one, under which the program's memory stays as it is.
        pub(crate) unsafe fn $write(value: u64) {
            // SAFETY: the caller's.
            unsafe {
                asm!(concat!("mov ", $name, ", {}"), in(reg) value,
                    options(nostack, preserves_flags));
            }
        }
    };
}
control_register!(read_cr0, write_cr0, "cr0");
control_register!(read_cr3, write_cr3, "cr3");
control_register!(read_cr4, write_cr4, "cr4");

/// Reads 1, 2, 4 or 8 bytes with one plain `mov`, which is all that a VMM can be relied on to do for a
/// device.
///
/// # Safety
/// They can be read.
pub(crate) unsafe fn load(at: *const u8, bytes: usize) -> u64 {
    macro_rules! load {
        ($kind:ty, $mov:literal, $class:tt) => {{
            let part: $kind;
            // SAFETY: the caller's.
            unsafe { asm!($mov, out($class) part, in("rsi") at, options(nostack, preserves_flags)) };
            u64::from(part)
        }};
    }
    match bytes {
        1 => load!(u8, "mov {}, [rsi]", reg_byte),
        2 => load!(u16, "mov {:x}, [rsi]", reg),
        4 => load!(u32, "mov {:e}, [rsi]", reg),
        _ => load!(u64, "mov {}, [rsi]", reg),
    }
}

/// Writes the low 1, 2, 4 or 8 bytes in the same way.
///
/// # Safety
/// They can be written, and are no reference's.
pub(crate) unsafe fn store(at: *mut u8, bytes: usize, value: u64) {
    macro_rules! store {
        ($mov:literal, $class:tt, $value:expr) => {
            // SAFETY: the caller's.
            unsafe { asm!($mov, in($class) $value, in("rdi") at, options(nostack, preserves_flags)) }
        };
    }
    match bytes {
        1 => store!("mov [rdi], {}", reg_byte, value as u8),
        2 => store!("mov [rdi], {:x}", reg, value as u16),
        4 => store!("mov [rdi], {:e}", reg, value as u32),
        _ => store!("mov [rdi], {}", reg, value),
    }
}

/// Reads 16 bytes at once, as a CPU with AVX does by the makers' word. The monitor uses no vector register,
/// so what is in this one is the ARM program's.
///
/// # Safety
/// They can be read, `at` is a multiple of 16, and the CPU has AVX.
pub(crate) unsafe fn load_16(at: *const u8) -> u128 {
    let (mut kept, mut value) = ([0_u128; 2], 0_u128);
    // SAFETY: the caller's, and two places here. The register is as it was.
    unsafe {
        asm!("vmovups [{kept}], ymm0", "vmovdqa xmm0, [{at}]", "vmovups [{value}], xmm0", "vmovups ymm0, [{kept}]",
            kept = in(reg) &raw mut kept, value = in(reg) &raw mut value, at = in(reg) at,
            options(nostack, preserves_flags))
    };
    value
}

/// Writes 16 bytes in the same way.
///
/// # Safety
/// They can be written, `at` is a multiple of 16, they are no reference's, and the CPU has AVX.
pub(crate) unsafe fn store_16(at: *mut u8, value: u128) {
    let mut kept = [0_u128; 2];
    // SAFETY: as in `load_16`.
    unsafe {
        asm!("vmovups [{kept}], ymm0", "vmovups xmm0, [{value}]", "vmovdqa [{at}], xmm0", "vmovups ymm0, [{kept}]",
            kept = in(reg) &raw mut kept, value = in(reg) &raw const value, at = in(reg) at,
            options(nostack, preserves_flags))
    };
}

/// Copies aligned words that may change meanwhile: each is whole, as it is at some moment.
///
/// # Safety
/// All of `from` can be read, all of `to` written, they are apart, and both are aligned to 4 bytes. Nobody else uses `to`.
pub(crate) unsafe fn copy_words(from: *const u32, to: *mut u32, words: usize) {
    // SAFETY: the caller's. The direction flag is always clear.
    unsafe {
        asm!("rep movsd", inout("rcx") words => _, inout("rsi") from => _, inout("rdi") to => _,
            options(nostack, preserves_flags))
    };
}

/// Forgets what the TLB has for one address.
pub(crate) fn invlpg(va: u64) {
    // SAFETY: the page tables say the same as before, and the CPU asks them again.
    unsafe { asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags)) };
}

/// Forgets all that the TLB has, global pages too, on any CPU.
pub(crate) fn empty_tlb() {
    let now = read_cr4();
    // SAFETY: only whether entries outlive a change of tables. Any change of it empties the TLB.
    unsafe { write_cr4(now & !CR4_PGE) };
    // SAFETY: as before.
    unsafe { write_cr4(now) };
}

/// Forgets all that the TLB has, global pages and pointers to lower tables too, under every tag. By both makers'
/// manuals that is what kind 2 is.
///
/// # Safety
/// The CPU has `invpcid`.
pub(crate) unsafe fn invpcid_all() {
    let nothing = [0u64; 2];
    // SAFETY: the caller's. The page tables say the same as before, and the CPU asks them again.
    unsafe {
        asm!("invpcid {}, [{}]", in(reg) 2u64, in(reg) &raw const nothing,
            options(nostack, preserves_flags))
    };
}

/// The address of the last page fault.
pub(crate) fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: ring 0 may read it, and reading changes nothing.
    unsafe { asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Turns on the register sets that `mask` names.
///
/// # Safety
/// CR4.OSXSAVE is set and the CPU has these sets.
pub(crate) unsafe fn write_xcr0(mask: u64) {
    // SAFETY: the caller's.
    unsafe {
        asm!("xsetbv", in("ecx") 0, in("eax") mask as u32, in("edx") (mask >> 32) as u32,
            options(nomem, nostack, preserves_flags));
    }
}

pub(crate) fn cpuid(leaf: u32, sub: u32) -> core::arch::x86_64::CpuidResult {
    core::arch::x86_64::__cpuid_count(leaf, sub)
}

/// Whether the CPU keeps programs from reading ahead what only the kernel may.
pub(crate) fn keeps_kernel_apart() -> bool {
    let (maker, more) = (cpuid(0, 0), cpuid(7, 0));
    // SAFETY: the CPU has this register if that bit is set.
    let capabilities = (more.edx & 1 << 29 != 0).then(|| unsafe { rdmsr(MSR_ARCH_CAPABILITIES) });
    crate::meltdown::is_ruled_out([maker.ebx, maker.edx, maker.ecx], capabilities)
}

/// What KVM has for its guests, by the bits of its documentation; 0 under any other hypervisor.
pub(crate) fn kvm_features() -> u32 {
    const KVM: u32 = 0x4000_0000;
    let leaf = cpuid(KVM, 0);
    let name = [*b"KVMK", *b"VMKV", *b"M\0\0\0"].map(u32::from_le_bytes);
    if [leaf.ebx, leaf.ecx, leaf.edx] == name {
        cpuid(KVM + 1, 0).eax
    } else {
        0
    }
}

/// Whether a call to KVM is Intel's instruction, and not AMD's.
pub(crate) fn calls_as_intel() -> bool {
    cpuid(0, 0).ebx == u32::from_le_bytes(*b"Genu")
}

/// Asks the host to run vCPU `cpu` in place of this one, if that has something to do but no CPU: a call that KVM's documentation has, and only
/// where [`kvm_features`] says so. `as_intel` is [`calls_as_intel`]'s, which itself is a way out of the machine.
pub(crate) fn yield_to(cpu: u32, as_intel: bool) {
    const YIELD: u64 = 11;
    // SAFETY: the call changes RAX alone and reads no memory. RBX is the compiler's, so it is put back.
    unsafe {
        asm!("xchg rbx, rdx", "test ecx, ecx", "jz 2f", "vmcall", "jmp 3f", "2:", "vmmcall", "3:", "xchg rbx, rdx",
            inout("rdx") u64::from(cpu) => _, in("ecx") u32::from(as_intel), inout("rax") YIELD => _, options(nostack));
    }
}

pub(crate) fn rdtsc() -> u64 {
    // SAFETY: every x86-64 CPU has it, and it reads no memory.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Hands `call` to the VMM and comes back when it lets this vCPU go on.
pub(crate) fn call_vmm(call: abi::Call) {
    call_vmm_with(call as u32);
}

/// The same with what else belongs to the call.
pub(crate) fn call_vmm_with(value: u32) {
    // SAFETY: the port is the VMM's alone. It may read the shared page meanwhile, so memory counts
    // as used.
    unsafe {
        asm!("out dx, eax", in("dx") abi::PORT, in("eax") value,
            options(nostack, preserves_flags));
    }
}

/// Sleeps until an interrupt has been handled. Interrupts are off before and after; one that came
/// before the call ends the sleep at once, as `sti` takes effect only after `hlt` has begun.
pub(crate) fn sleep() {
    // Were they on, the one that is to end the sleep might be taken right before it, and nothing would end it.
    #[cfg(feature = "selftest")]
    assert!(!lets_interrupts_in(), "a sleep that nothing may end");
    // SAFETY: the interrupts' vectors have stacks of their own and keep every register.
    unsafe { asm!("sti", "hlt", "cli") };
}

/// Takes the interrupts that are waiting, and goes on. Interrupts are off before and after.
pub(crate) fn interrupts_for_a_moment() {
    // SAFETY: as in `sleep`. The first instruction behind `sti` still runs before any of them.
    unsafe { asm!("sti", "nop", "nop", "cli") };
}

/// Whether interrupts are on.
pub(crate) fn lets_interrupts_in() -> bool {
    const IF: u64 = 1 << 9;
    let flags: u64;
    // SAFETY: it reads the flags, by way of a word below the stack's end, where nobody has anything.
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(preserves_flags)) };
    flags & IF != 0
}

/// `rsp`.
pub(crate) fn stack() -> u64 {
    let here: u64;
    // SAFETY: reads a register.
    unsafe { asm!("mov {}, rsp", out(reg) here, options(nomem, nostack, preserves_flags)) };
    here
}

/// Runs this with interrupts off. Behind it they are as they were.
pub(crate) fn without_interrupts(run: impl FnOnce()) {
    let were_on = lets_interrupts_in();
    interrupts_off();
    run();
    if were_on {
        interrupts_on();
    }
}

/// Lets interrupts in from the instruction behind the next one on.
pub(crate) fn interrupts_on() {
    // SAFETY: as in `sleep`.
    unsafe { asm!("sti") };
}

/// Keeps them out again.
pub(crate) fn interrupts_off() {
    // SAFETY: with interrupts off everything runs as before.
    unsafe { asm!("cli") };
}

/// This vCPU does nothing any more.
pub(crate) fn halt() -> ! {
    loop {
        // SAFETY: with interrupts off, no code runs after it.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}
