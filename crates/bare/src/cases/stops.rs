//! Interrupts at a place of their own each time, as nearly all of a real system come: the timer's, somewhere in a long run of
//! arithmetic in the kernel. The time is that of the run, and without an interrupt that of the same run, so what one takes is
//! what lies between the two.
use core::arch::{asm, global_asm};
use core::hint::black_box;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::{Samples, now};
use crate::gic::{self, VIRTUAL};
use crate::mmu::{Granule, climb, fresh, reach};

/// Ticks to a deadline that never comes, as the handler has it too.
const FAR: u64 = 0x4000_0000;
/// More than the second cache of any CPU that this is for.
const CACHES: u64 = 4 << 20;
/// How often a run goes through its instructions, of which there are 2,048.
const ROUNDS: u64 = 32;

static TAKEN: AtomicU64 = AtomicU64::new(0);

global_asm!(
    ".balign 2048",
    ".globl stop_vectors",
    "stop_vectors:",
    ".skip 0x280",
    "stp x0, x1, [sp, #-16]!",
    "mrs x0, s3_0_c12_c12_0",
    "mov x1, #0x40000000",
    "msr cntv_tval_el0, x1",
    "msr s3_0_c12_c12_1, x0",
    "mrs x0, tpidr_el1",
    "ldr x1, [x0]",
    // Other flags than the code has.
    "adds x1, x1, #1",
    "str x1, [x0]",
    "ldp x0, x1, [sp], #16",
    "eret",
    ".balign 2048",
);

unsafe extern "C" {
    static stop_vectors: [u32; 0];
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    gic::start();
    gic::join();
    // The run has vector instructions.
    set!("cpacr_el1", 3 << 20);
    set!("vbar_el1", &raw const stop_vectors as u64);
    set!("tpidr_el1", ptr::from_ref(&TAKEN) as u64);
    gic::mark(gic::ENABLE, VIRTUAL);
    set!("cntv_tval_el0", FAR);
    set!("cntv_ctl_el0", 1);
    // SAFETY: the handler keeps all registers.
    unsafe { asm!("msr daifclr, #3") };
    // A few microseconds of the counter's ticks, and a run takes more.
    let most = read!("cntfrq_el0") / 250_000;
    let memory = fresh(CACHES >> 14);
    let right = code(ROUNDS);
    for (name, interrupts, is_cold) in [
        ("a run of code", 0, false),
        ("the same, interrupted somewhere", 1, false),
        ("the run, cold", 0, true),
        ("the same, interrupted somewhere, cold", 1, true),
    ] {
        let mut step = 0;
        let mut each = || {
            if is_cold {
                sweep(memory);
            }
            // The run has its own code at hand in either case.
            _ = code(1);
            step += 1;
            let before = TAKEN.load(SeqCst);
            let ticks = if interrupts == 0 {
                FAR
            } else {
                1 + step * 37 % most
            };
            let since = now();
            set!("cntv_tval_el0", ticks);
            let result = code(ROUNDS);
            let took = now() - since;
            assert!(result == right, "interrupted where it went on elsewhere");
            // It may have come too late, on a busy machine.
            let taken = TAKEN.load(SeqCst) - before;
            set!("cntv_tval_el0", FAR);
            assert!(taken <= interrupts, "one too many");
            (taken == interrupts).then_some(took)
        };
        (0..64).for_each(|_| _ = each());
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            if let Some(took) = each() {
                samples.add(took, 1);
            }
        }
        samples.tell();
    }
}

/// Puts all else out of the caches.
fn sweep(memory: u64) {
    for at in (memory..memory + CACHES).step_by(64) {
        // SAFETY: memory of ours.
        black_box(unsafe { reach::<u64>(at).read_volatile() });
    }
}

/// Instructions that wait for one another, `times` times 2,048, in general and vector registers and by the flags. What comes out.
fn code(times: u64) -> [u64; 3] {
    let (one, two, three): (u64, u64, u64);
    // SAFETY: it changes these registers alone.
    unsafe {
        asm!(".arch_extension fp", ".arch_extension simd", "dup v0.2d, {one}", "dup v1.2d, {two}", "1:", ".rept 256", "adds {one}, {one}, {two}", "adc {two}, {two}, {one}", "eor {one}, {one}, {two}, ror #7",
            "add v0.2d, v0.2d, v0.2d", "subs {two}, {two}, {one}, lsl #1", "cinc {one}, {one}, hi", "add d0, d0, d1", "eor {two}, {two}, {one}", ".endr",
            "subs {times}, {times}, #1", "b.ne 1b", "umov {three}, v0.d[0]", ".arch_extension nosimd", ".arch_extension nofp", times = inout(reg) times => _,
            one = inout(reg) 1u64 => one, two = inout(reg) 2u64 => two, three = out(reg) three, out("v0") _, out("v1") _)
    };
    [one, two, three]
}
