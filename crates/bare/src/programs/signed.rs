//! Code as compilers make it for arm64e: signed returns and pointers, checked where they are used, among instructions that
//! came after ARMv8.0. No key is on, so signing gives the pointer itself, on any CPU.
//!
//! It runs often enough to be done in every way that a host has: first words one by one, then whole pages.
use core::arch::global_asm;
use core::cell::UnsafeCell;

use crate::cpu::{DONE, SVC, enter, user};

const FPEN: u64 = 3 << 20;
/// SCTLR_EL1.EnIA, EnIB, EnDA and EnDB.
const KEYS: u64 = 1 << 31 | 1 << 30 | 1 << 27 | 1 << 13;
const TIMES: usize = 100;

global_asm!(
    ".arch_extension pauth",
    ".arch_extension sb",
    ".balign 4",
    // For EL0.
    "signed_el0: bl signed_code",
    "svc #{DONE}",
    // Writes 8 results to x0.
    "signed_code: pacibsp",
    "mov x15, sp",
    "mov x14, x30",
    "mov x9, #0x1234",
    "pacia x9, x0",
    "autia x9, x0",
    "paciza x9",
    "xpaci x9",
    "pacdzb x9",
    "autdzb x9",
    "xpacd x9",
    "str x9, [x0]",
    // A call and a branch through signed pointers, and signed returns.
    "adr x10, 2f",
    "paciza x10",
    "mov x11, #1",
    "blraaz x10",
    "str x11, [x0, #8]",
    "adr x10, 3f",
    "pacib x10, x0",
    "braaz x10",
    "2: pacibsp",
    "add x11, x11, #6",
    "retab",
    "3: add x11, x11, #1",
    "str x11, [x0, #16]",
    // The check that compilers write behind an authentication.
    "mov x16, x0",
    "autda x16, x9",
    "mov x17, x16",
    "xpacd x17",
    "cmp x16, x17",
    "cset x12, eq",
    "str x12, [x0, #24]",
    // Loads through a signed pointer.
    "str x0, [x0, #56]",
    "add x13, x0, #64",
    "ldraa x12, [x13, #-8]!",
    "sub x12, x12, x0",
    "sub x13, x13, x0",
    "add x12, x12, x13",
    "str x12, [x0, #32]",
    "sb",
    // The compiler has no vector registers here: movi v0.16b, #3; movi v1.16b, #0xfe; movi v2.4s, #1;
    // sdot v2.4s, v0.16b, v1.16b; eor3 v3.16b, v0.16b, v1.16b, v2.16b; mov x12, v2.d[0]; mov x13, v3.d[1]
    ".inst 0x4f00e460, 0x4f07e7c1, 0x4f000422, 0x4e819402, 0xce010803, 0x4e083c4c, 0x4e183c6d",
    "str x12, [x0, #40]",
    "str x13, [x0, #48]",
    "mov x30, x14",
    "retab",
    DONE = const DONE,
);

unsafe extern "C" {
    fn signed_code(results: *mut u64);
    fn signed_el0();
}

#[repr(align(64))]
struct Results(UnsafeCell<[u64; 8]>);
// SAFETY: one vCPU alone runs this program.
unsafe impl Sync for Results {}
static RESULTS: Results = Results(UnsafeCell::new([0; 8]));

pub(crate) fn run() {
    set!("cpacr_el1", FPEN);
    set!("sctlr_el1", read!("sctlr_el1") & !KEYS);
    let at = RESULTS.0.get().cast::<u64>();
    for el0 in [false, true] {
        let mut first = [0; 7];
        let mut others = 0;
        for time in 0..TIMES {
            if el0 {
                let mut frame = user(signed_el0 as *const () as u64, at as u64, 0);
                enter(&mut frame);
                if frame.class() != SVC {
                    say!("el0 ended with {:#x} at {:#x}", frame.esr, frame.elr);
                    return;
                }
            } else {
                // SAFETY: it keeps to the calling convention, and writes the results alone.
                unsafe { signed_code(at) };
            }
            let got = core::array::from_fn(|n| {
                // SAFETY: inside the results, which nobody has a reference to.
                unsafe { at.wrapping_add(n).read_volatile() }
            });
            if time == 0 {
                first = got;
            }
            others += u64::from(got != first);
        }
        say!(
            "el{}: {first:x?}, {others} times something else",
            u8::from(!el0)
        );
    }
    set!("cpacr_el1", 0);
}
