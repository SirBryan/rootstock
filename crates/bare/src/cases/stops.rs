//! Interrupts at a place of their own each time, as nearly all of a real system come: the timer's, somewhere in a long run of
//! arithmetic in the kernel. The time is that of the run, and without an interrupt that of the same run, so what one takes is
//! what lies between the two.
//!
//! Then a loop that runs for long, with a tick each millisecond as a system has it. After each the vCPU comes back to the middle of the
//! loop, and stays there. So this takes longer if it goes on in worse code than it came from.
use core::arch::{asm, global_asm};
use core::hint::black_box;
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

/// How many were taken, and the ticks to the next.
static TAKEN: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(FAR)];

global_asm!(
    ".balign 2048",
    ".globl stop_vectors",
    "stop_vectors:",
    ".skip 0x280",
    "stp x0, x1, [sp, #-16]!",
    "mrs x0, s3_0_c12_c12_0",
    "mrs x1, tpidr_el1",
    "ldr x1, [x1, #8]",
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
    set!("tpidr_el1", TAKEN.as_ptr() as u64);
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
            let before = TAKEN[0].load(SeqCst);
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
            let taken = TAKEN[0].load(SeqCst) - before;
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
    let numbers = fresh((3 * NUMBERS) >> 14);
    for at in (numbers..numbers + 2 * NUMBERS).step_by(8) {
        // SAFETY: memory of ours, two tables of numbers.
        unsafe { reach::<f64>(at).write_volatile((at / 8 % 7) as f64) };
    }
    let numbers = reach::<u8>(numbers) as u64;
    let second = read!("cntfrq_el0");
    for (name, tick) in [
        ("a loop over numbers, each 1,000 turns", FAR),
        ("the same with a tick each millisecond", second / 1_000),
    ] {
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            TAKEN[1].store(tick, SeqCst);
            set!("cntv_tval_el0", tick);
            let since = now();
            products(numbers);
            samples.add(now() - since, TIMES * SIDE.pow(3) / 1_000);
            TAKEN[1].store(FAR, SeqCst);
            set!("cntv_tval_el0", FAR);
        }
        samples.tell();
    }
}

/// The rows and columns of a table, its bytes with some room, and how often one call goes over them: some 10 ms.
const SIDE: u64 = 96;
const NUMBERS: u64 = 5 << 14;
const TIMES: u64 = 6;

/// Each row of a table by each column of the next one, into a third, with the checks that engines of web pages put into such a loop.
/// All of it is within one page, whatever else the program has: where one ends, so does a unit, which the loop would pay for in each turn.
fn products(numbers: u64) {
    // SAFETY: it reads two tables, writes the third, and changes these registers alone.
    unsafe {
        asm!(".arch_extension fp", ".arch_extension simd", ".balign 256",
            "1:", "mov {row}, #0",
            "2:", "mov {column}, #0", "mul {first:w}, {row:w}, {side:w}",
            "3:", "movi d1, #0", "mov {at}, #0",
            "4:", "adds {left:w}, {at:w}, {first:w}", "b.vs 5f", "cmp {left:w}, {all:w}", "b.hs 5f", "ldr d2, [{a}, {left:w}, uxtw #3]",
            "mul {right:w}, {at:w}, {side:w}", "adds {right:w}, {right:w}, {column:w}", "b.vs 5f", "cmp {right:w}, {all:w}", "b.hs 5f", "ldr d3, [{b}, {right:w}, uxtw #3]",
            "fmul d2, d2, d3", "fadd d1, d1, d2", "add {at:w}, {at:w}, #1", "cmp {at:w}, {side:w}", "b.lt 4b",
            "adds {left:w}, {column:w}, {first:w}", "b.vs 5f", "cmp {left:w}, {all:w}", "b.hs 5f", "str d1, [{to}, {left:w}, uxtw #3]",
            "add {column:w}, {column:w}, #1", "cmp {column:w}, {side:w}", "b.lt 3b", "add {row:w}, {row:w}, #1", "cmp {row:w}, {side:w}", "b.lt 2b",
            "subs {times:w}, {times:w}, #1", "b.ne 1b", "b 6f", "5:", "udf #0", "6:", ".arch_extension nosimd", ".arch_extension nofp",
            a = in(reg) numbers, b = in(reg) numbers + NUMBERS, to = in(reg) numbers + 2 * NUMBERS, side = in(reg) SIDE, all = in(reg) SIDE * SIDE, times = inout(reg) TIMES => _,
            row = out(reg) _, column = out(reg) _, at = out(reg) _, first = out(reg) _, left = out(reg) _, right = out(reg) _, out("v1") _, out("v2") _, out("v3") _)
    };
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
        asm!(".arch_extension fp", ".arch_extension simd", "dup v0.2d, {one}", "dup v1.2d, {two}", ".balign 64", "1:", ".rept 256", "adds {one}, {one}, {two}", "adc {two}, {two}, {one}", "eor {one}, {one}, {two}, ror #7",
            "add v0.2d, v0.2d, v0.2d", "subs {two}, {two}, {one}, lsl #1", "cinc {one}, {one}, hi", "add d0, d0, d1", "eor {two}, {two}, {one}", ".endr",
            "subs {times}, {times}, #1", "b.ne 1b", "umov {three}, v0.d[0]", ".arch_extension nosimd", ".arch_extension nofp", times = inout(reg) times => _,
            one = inout(reg) 1u64 => one, two = inout(reg) 2u64 => two, three = out(reg) three, out("v0") _, out("v1") _)
    };
    [one, two, three]
}
