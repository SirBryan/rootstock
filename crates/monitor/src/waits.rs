//! Waiting for a store without running, and without leaving the virtual machine.
//!
//! `monitorx` and `mwaitx` on AMD's CPUs, `umonitor` and `umwait` on Intel's. Both also end at a time, and by an
//! interrupt. One that comes before the CPU waits must end it too, so its vector goes on [behind](interrupted) the wait.
//! Where there is neither, a loop looks at the word, and KVM may take the CPU from it. So does it where KVM has `mwaitx`
//! leave the machine: it goes on behind it at once then, after 1.6 us in which the CPU did not rest. Whether it does
//! is for the VMM to say.
use core::arch::naked_asm;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};

use crate::start;
use crate::traps::Frame;
use crate::x86::{self, cpuid, rdtsc};

const LOOP: u8 = 0;
const AMD: u8 = 1;
const INTEL: u8 = 2;
/// Which of them this CPU has, the same for all.
static KIND: AtomicU8 = AtomicU8::new(LOOP);

/// Looks which there are, once the vCPU takes exceptions.
pub(crate) fn init() {
    // KVM has the CPU do AMD's for its guests, but its CPUID keeps silent about them. Every one of AMD's from family 17h
    // on has them. Where they are refused all the same, the try below finds out.
    let (vendor, version) = (cpuid(0, 0), cpuid(1, 0).eax);
    let amd = [vendor.ebx, vendor.edx, vendor.ecx]
        == [*b"Auth", *b"enti", *b"cAMD"].map(u32::from_le_bytes);
    let kind = if amd && (version >> 8 & 0xf) + (version >> 20 & 0xff) >= 0x17 {
        AMD
    } else if cpuid(7, 0).ecx & 1 << 5 != 0 {
        INTEL
    } else {
        LOOP
    };
    KIND.store(kind, Relaxed);
    if kind == AMD
        && (0..TRIES).filter(|_| waits()).count() < TRIES / 2
        && IN_VAIN.fetch_add(1, Relaxed) + 1 == start::boot().cpus
    {
        KIND.store(LOOP, Relaxed);
    }
}

/// How many vCPUs have seen the CPU wait too seldom. It takes all of them, as one can be out of luck.
static IN_VAIN: AtomicU32 = AtomicU32::new(0);

/// How often [`init`] looks on each vCPU whether the CPU waits. Half of them decide: an interrupt of the host's may end some, and
/// a vCPU that the host takes off its CPU meanwhile seems to have waited.
///
/// Only for AMD's. No hypervisor can pass over `umwait`: it works, or it is refused.
const TRIES: usize = 8;

/// Whether the CPU waits for about as long as it is told to.
fn waits() -> bool {
    let time = start::boot().tsc_hz / 50_000;
    let from = rdtsc();
    until(&AtomicU32::new(0), 0, from + time);
    rdtsc() - from >= time / 2
}

/// How the CPU waits, for the log, and whether it does nothing meanwhile.
pub(crate) fn name() -> (&'static str, bool) {
    match KIND.load(Relaxed) {
        AMD => ("mwaitx", true),
        INTEL => ("umwait", true),
        _ => ("a loop", false),
    }
}

/// Waits while `word` holds `value`, until the time-stamp counter reaches `end` or an interrupt has been handled. It may
/// end earlier. Interrupts are off before and after.
pub(crate) fn until(word: &AtomicU32, value: u32, end: u64) {
    let now = rdtsc();
    match KIND.load(Relaxed) {
        AMD => {
            let cycles = end.saturating_sub(now).clamp(1, u32::MAX.into());
            // SAFETY: the instructions read the word, and are passed over if the CPU refuses them. The vectors that may
            // come have stacks of their own.
            unsafe { amd(word.as_ptr(), value, cycles) };
        }
        // SAFETY: as above.
        INTEL => unsafe { intel(word.as_ptr(), value, end) },
        _ => {
            x86::interrupts_for_a_moment();
            for _ in 0..16 {
                if word.load(Relaxed) != value {
                    break;
                }
                core::hint::spin_loop();
            }
        }
    }
}

/// Whether the CPU refused one of the instructions. Nobody uses them again.
pub(crate) fn refused(f: &mut Frame) -> bool {
    const UNDEFINED: u64 = 6;
    let refused = f.vector == UNDEFINED && interrupted(f);
    if refused {
        KIND.store(LOOP, Relaxed);
    }
    refused
}

/// An interrupt that arrived in one of these waits has ended it. Whether it did.
pub(crate) fn interrupted(f: &mut Frame) -> bool {
    let ways = [
        (&raw const AMD_ON, &raw const AMD_OFF),
        (&raw const INTEL_ON, &raw const INTEL_OFF),
    ];
    for (on, off) in ways {
        if (on as u64..off as u64).contains(&f.rip) {
            f.rip = off as u64;
            return true;
        }
    }
    false
}

unsafe extern "C" {
    #[link_name = "wait_amd_on"]
    static AMD_ON: u8;
    #[link_name = "wait_amd_off"]
    static AMD_OFF: u8;
    #[link_name = "wait_intel_on"]
    static INTEL_ON: u8;
    #[link_name = "wait_intel_off"]
    static INTEL_OFF: u8;
}

/// `mwaitx` with the hint for the shortest way back, and a time in EBX.
#[unsafe(naked)]
unsafe extern "sysv64" fn amd(word: *const u32, value: u32, cycles: u64) {
    naked_asm!(
        "push rbx",
        "mov rbx, rdx",
        "mov rax, rdi",
        "xor ecx, ecx",
        "xor edx, edx",
        "sti",
        "wait_amd_on:",
        "monitorx",
        "cmp [rdi], esi",
        "jne wait_amd_off",
        "mov eax, 0xf0",
        "mov ecx, 2",
        "mwaitx",
        "wait_amd_off:",
        "cli",
        "pop rbx",
        "ret",
    );
}

/// `umwait` in C0.2. On an i9-13900H C0.1 has the shorter way back, but mostly ends after some microseconds without a reason
/// to: of 999 waits of 20 us each, half took less than 1.4 to 6 us there, and in C0.2 all but a few the 20.
#[unsafe(naked)]
unsafe extern "sysv64" fn intel(word: *const u32, value: u32, end: u64) {
    naked_asm!(
        "mov rax, rdx",
        "shr rdx, 32",
        "xor ecx, ecx",
        "sti",
        "wait_intel_on:",
        "umonitor rdi",
        "cmp [rdi], esi",
        "jne wait_intel_off",
        "umwait ecx",
        "wait_intel_off:",
        "cli",
        "ret",
    );
}
