//! Code as compilers make it for arm64e: signed returns and pointers, checked where they are used, among instructions that
//! came after ARMv8.0. No key is on, so signing gives the pointer itself, on any CPU.
//!
//! It runs often enough to be done in every way that a host has: first words one by one, then whole pages.
//!
//! Then the same with constants among the code, as compilers have tables of jumps there: loads of all kinds from the page that
//! runs, some of whose constants are the same bits as signed instructions, and two loops that read little else.
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::Ordering::SeqCst;

use crate::cpu::{DONE, SVC, enter, tell_el0, user};
use crate::mmu::{
    Granule, HIGH, MEMORY, NOT_GLOBAL, READ_ONLY, Tables, USER, climb, fresh, reach, use_low,
};
use crate::programs::{EFFORT, each_took, now};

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

/// All registers that hold results go into x11, in their order.
macro_rules! mix {
    ($($register:literal)*) => {
        concat!($("eor x11, x11, ", $register, "\nror x11, x11, #13\nadd x11, x11, #1\n"),*)
    };
}

global_asm!(
    ".arch_extension pauth",
    ".arch_extension rcpc",
    // It is copied to a page of its own. Each entry is for EL0; EL1 calls the word after next.
    ".balign 8",
    "constants_begin:",
    // Reads constants in all ways, and gives a sum of them.
    "bl 1f",
    "svc #{DONE}",
    "1: pacibsp",
    "adr x10, 9f",
    "mov x11, #0",
    // At a distance from the code itself.
    "ldr x1, 9f + 8",
    "ldr w2, 9f + 4",
    "ldrsw x3, 9f + 12",
    mix!("x1" "x2" "x3"),
    // At a register, with a constant, before and behind.
    "ldr x1, [x10, #16]",
    "mov x2, x10",
    "ldr x3, [x2], #8",
    "ldrsh w4, [x2, #22]!",
    "sub x2, x2, x10",
    "ldrb w5, [x10, #5]",
    "ldursb x6, [x10, #11]",
    mix!("x1" "x2" "x3" "x4" "x5" "x6"),
    // Two at once.
    "ldp x1, x2, [x10, #32]",
    "ldpsw x3, x4, [x10, #48]",
    "mov x5, x10",
    "ldp x5, x6, [x5, #8]",
    "mov x7, x10",
    "ldp w8, w9, [x7], #-8",
    "sub x7, x7, x10",
    mix!("x1" "x2" "x3" "x4" "x5" "x6" "x7" "x8" "x9"),
    // At the sum of two registers: a number and an address, in both orders, and a negative number.
    "mov x3, #7",
    "ldr x1, [x10, x3, lsl #3]",
    "ldr w2, [x10, w3, uxtw #2]",
    "ldr x4, [x3, x10]",
    "add x5, x10, #64",
    "mov w6, #-3",
    "ldr x7, [x5, w6, sxtw #3]",
    // As a table of jumps is read.
    "ldrsw x3, [x10, x3, lsl #2]",
    "mov x8, x10",
    "mov x9, #6",
    "ldr x8, [x8, x9, lsl #3]",
    mix!("x1" "x2" "x3" "x4" "x7" "x8"),
    // With a signature to check, and in order.
    "ldraa x1, [x10, #24]",
    "add x2, x10, #40",
    "ldapr x3, [x2]",
    "ldar w4, [x2]",
    "sub x2, x2, x10",
    mix!("x1" "x2" "x3" "x4"),
    // The compiler has no vector registers here: ldr q0, [x10, #16]; mov x3, #24; ldr q1, [x10, x3]; add x2, x10, #8;
    // ld1 {{v2.16b-v5.16b}}, [x2], #64; ld1 {{v2.s}}[1], [x2], #4; ld1r {{v3.8h}}, [x2]; ldp q4, q5, [x10, #32];
    // ldp d6, d7, [x2], #-16; then eor v0.16b and add v0.2d with v1 to v7; mov x1, v0.d[0]; mov x3, v0.d[1]
    ".inst 0x3dc00540, 0xd2800303, 0x3ce36941, 0x91002142, 0x4cdf2042, 0x0ddf9042, 0x4d40c443, 0xad411544",
    ".inst 0x6cff1c46, 0x6e211c00, 0x4ee28400, 0x6e231c00, 0x4ee48400, 0x6e251c00, 0x4ee68400, 0x6e271c00",
    ".inst 0x4e083c01, 0x4e183c03",
    "sub x2, x2, x10",
    mix!("x1" "x2" "x3"),
    "mov x0, x11",
    "retab",
    "constants_table:",
    // A checksum by a table, of x1 bytes, each with a number that is far down the table.
    "bl 2f",
    "svc #{DONE}",
    "2: pacibsp",
    "adr x10, 9f",
    "mov w0, #-1",
    "3: eor w2, w0, w1",
    "and w2, w2, #31",
    "ldr w3, [x10, w2, uxtw #2]",
    "eor w0, w3, w0, lsr #5",
    "subs x1, x1, #1",
    "b.ne 3b",
    "retab",
    "constants_rounds:",
    // Goes through the constants x1 times, as a hash does through those of its rounds.
    "bl 4f",
    "svc #{DONE}",
    "4: pacibsp",
    "mov x0, #0",
    "5: adr x10, 9f",
    "mov w5, #16",
    "6: ldr x2, [x10], #8",
    "eor x3, x0, x0, ror #14",
    "add x3, x3, x2",
    "eor x3, x3, x0, ror #41",
    "add x0, x3, x0, lsl #1",
    "subs w5, w5, #1",
    "b.ne 6b",
    "subs x1, x1, #1",
    "b.ne 5b",
    "retab",
    "constants_at:",
    // Reads what x1 leads to.
    "ldr x0, [x1, #16]",
    "svc #{DONE}",
    ".balign 16",
    // retab; braaz x10; mrs x1, tpidr_el0; ldadd x0, x1, [x2]; then others.
    "constants_values:",
    "9: .inst 0xd65f0fff, 0xd61f095f, 0xd53bd041, 0xf8200041",
    ".quad 0x9e3779b97f4a7c15, 0xf39cc0605cedc834, 0x1082276bf3a27251, 0xf86c6a11d0c18e95",
    ".quad 0x2767f0b153d27b7f, 0x0347045b5bf1827f, 0x01886f0928403002, 0xc1d64ba40f335e36",
    ".quad 0xf06ad7ae9717877e, 0x85839d6effbd7dc6, 0x64d325d1c5371682, 0xcadd0cccfdffbbe1",
    ".quad 0x626e33b8d04b4331, 0xbbf73c790d94f79d",
    "constants_end:",
    DONE = const DONE,
);

unsafe extern "C" {
    static constants_begin: [u32; 0];
    static constants_table: [u32; 0];
    static constants_rounds: [u32; 0];
    static constants_at: [u32; 0];
    static constants_values: [u32; 0];
    static constants_end: [u32; 0];
}

const PAGE: u64 = 1 << 14;
/// The page for EL1, behind the memory, where the high half has nothing, and for EL0.
const KERNELS: u64 = HIGH + 0x10_0000_0000;
const USERS: u64 = 0x10_0000_0000;
/// The two loops alone, with other constants, so that no host needs other words in their page.
const PLAIN: u64 = USERS + PAGE;
const NOTHING: u64 = PLAIN + PAGE;

extern "C" fn constants() {
    const NOP: u32 = 0xd503_201f;
    const PACIBSP: u32 = 0xd503_237f;
    const RET: u32 = 0xd65f_03c0;
    const RETAB: u32 = 0xd65f_0fff;
    set!("cpacr_el1", FPEN);
    let begin = &raw const constants_begin;
    let offset = |of: *const [u32; 0]| of as u64 - begin as u64;
    let table = offset(&raw const constants_table);
    let rounds = offset(&raw const constants_rounds);
    let at = offset(&raw const constants_at);
    let values = offset(&raw const constants_values);
    let count = offset(&raw const constants_end) as usize / 4;
    // SAFETY: the words of this file between the two names.
    let code = unsafe { core::slice::from_raw_parts(begin.cast::<u32>(), count) };
    let low = Tables::new(Granule::K16);
    let high = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_f000,
    };
    let (signed, plain) = (fresh(1), fresh(1));
    for (&word, n) in code.iter().zip((0..).step_by(4)) {
        let other = match word {
            _ if n < table => NOP,
            PACIBSP => NOP,
            RETAB if n < values => RET,
            _ if n >= values => n as u32,
            _ => word,
        };
        for (frame, word) in [(signed, word), (plain, other)] {
            // SAFETY: a page of ours, and the code is less than one.
            unsafe { reach::<u32>(frame + n).write_volatile(word) };
        }
    }
    for line in (0..PAGE).step_by(64) {
        maintain!("dc cvau", reach::<u8>(signed + line) as u64);
        maintain!("dc cvau", reach::<u8>(plain + line) as u64);
    }
    maintain!("ic ialluis");
    high.map(KERNELS, 3, signed, MEMORY | READ_ONLY);
    let users = MEMORY | READ_ONLY | NOT_GLOBAL | USER;
    low.map(USERS, 3, signed, users);
    low.map(PLAIN, 3, plain, users);
    use_low(low.root);

    let call = |at: u64, x1: u64| {
        // Behind the entry for EL0.
        let function = ptr::with_exposed_provenance::<()>(at as usize + 8);
        // SAFETY: the code above, which keeps to the calling convention.
        let function =
            unsafe { core::mem::transmute::<*const (), extern "C" fn(u64, u64) -> u64>(function) };
        function(0, x1)
    };
    let call_el0 = |at: u64, x1: u64| {
        let mut frame = user(at, 0, x1);
        enter(&mut frame);
        frame
    };
    for (name, at, x1) in [
        ("all kinds of loads", 0, 0),
        ("a table", table, 1000),
        ("rounds", rounds, 100),
    ] {
        let wanted = call(KERNELS + at, x1);
        let mut others = 0;
        for _ in 0..TIMES {
            others += u64::from(call(KERNELS + at, x1) != wanted);
            let frame = call_el0(USERS + at, x1);
            others += u64::from(frame.class() != SVC || frame.x[0] != wanted);
        }
        say!("constants, {name}: {wanted:#x}, {others} times something else");
    }
    // One load that finds something first, and then nothing.
    let read = |x1| call_el0(USERS + at, x1);
    let wanted = read(USERS + values).x[0];
    let others = (0..TIMES).filter(|_| read(USERS + values).x[0] != wanted);
    say!(
        "one load: {wanted:#x}, {} times something else",
        others.count()
    );
    for (name, x1) in [
        ("of nothing", NOTHING),
        ("of EL1's page", KERNELS + values),
        ("across the end", NOTHING - 20),
        ("beyond all addresses", 1 << 52),
    ] {
        tell_el0(name, USERS + at, &read(x1));
    }
    for (name, at) in [("a table", table), ("rounds", rounds)] {
        for (among, page) in [
            ("signed code", USERS),
            ("other code", PLAIN),
            ("signed code at EL1", KERNELS),
        ] {
            let times = 100 * EFFORT.load(SeqCst);
            let start = now();
            if page == KERNELS {
                call(page + at, 1000 * times);
            } else {
                call_el0(page + at, 1000 * times);
            }
            say!(
                "# {name} among {among}: {} ns for 1000",
                each_took(start, times)
            );
        }
    }
    set!("cpacr_el1", 0);
}

pub(crate) fn run() -> ! {
    without_paging();
    climb(Granule::K16, constants)
}

fn without_paging() {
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
