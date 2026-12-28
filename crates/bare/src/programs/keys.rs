//! A kernel that signs with keys of its own and runs programs that have a key of each kind each, on several vCPUs.
//!
//! EL1 changes all keys on the way to a program and on the way back. Its function that does so returns by a signed address, is
//! called by a signed pointer, and seals the registers that it saves of a program with a generic signature. Programs sign
//! returns, pointers to functions and to data, and their own state. A timer interrupts them anywhere, and any vCPU may go on
//! with one.
//!
//! On a CPU that checks signatures, a key that was not changed ends a program, or the kernel. Where nothing is ever checked this
//! shows that right code runs right, and not that wrong code is caught.
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};

use super::regions::Random;
use super::{EFFORT, now};
use crate::cpu::{DONE, Frame, SVC, user};
use crate::gic::{self, ENABLE, VIRTUAL, acknowledge, end, mark, set_priority};
use crate::mmu::{
    Granule, MEMORY, PXN, READ_ONLY, Tables, USER, UXN, climb, fresh, physical, reach, use_low,
};

/// SCTLR_EL1.EnIA, EnIB, EnDA and EnDB.
const KEYS_ON: u64 = 1 << 31 | 1 << 30 | 1 << 27 | 1 << 13;
const CPUS: u64 = bare::RACERS as u64;
const COUNT: usize = 7;
/// How often each program goes through its work, and how many programs there are one after the other in each place.
const TURNS: u64 = 100_000;
const PAGE: u64 = 1 << 14;
const LOW: u64 = 0x10_0000_0000;
/// Each has a page behind the code's: its pointers and state, and its stack.
const fn data_of(program: usize) -> u64 {
    LOW + (1 + program as u64) * PAGE
}

/// The two halves of five keys: IA, IB, DA, DB and GA.
type Keys = [u64; 10];

global_asm!(
    ".arch_extension pauth",
    // Loads the keys at x\at, by way of x9 and x10.
    ".macro keys at",
    "ldp x9, x10, [\\at]",
    "msr s3_0_c2_c1_0, x9",
    "msr s3_0_c2_c1_1, x10",
    "ldp x9, x10, [\\at, #16]",
    "msr s3_0_c2_c1_2, x9",
    "msr s3_0_c2_c1_3, x10",
    "ldp x9, x10, [\\at, #32]",
    "msr s3_0_c2_c2_0, x9",
    "msr s3_0_c2_c2_1, x10",
    "ldp x9, x10, [\\at, #48]",
    "msr s3_0_c2_c2_2, x9",
    "msr s3_0_c2_c2_3, x10",
    "ldp x9, x10, [\\at, #64]",
    "msr s3_0_c2_c3_0, x9",
    "msr s3_0_c2_c3_1, x10",
    "isb",
    ".endm",
    // The kernel.
    ".balign 4",
    ".global keys_load, keys_sign, keys_call, keys_go, keys_seal",
    "keys_load: keys x0",
    "ret",
    // The function x0 as a pointer signed for x1; and calls the one at x0 with x1 to x4, which was signed for x5.
    "keys_sign: pacia x0, x1",
    "ret",
    "keys_call: pacibsp",
    "stp x29, x30, [sp, #-16]!",
    "mov x29, sp",
    "mov x8, x0",
    "mov x9, x5",
    "mov x0, x1",
    "mov x1, x2",
    "mov x2, x3",
    "blraa x8, x9",
    "ldp x29, x30, [sp], #16",
    "retab",
    // Runs the frame x0 with the keys at x1, until its next exception, and has those at x2 again.
    "keys_go: pacibsp",
    "stp x29, x30, [sp, #-32]!",
    "str x2, [sp, #16]",
    "keys x1",
    "bl {enter}",
    "ldr x2, [sp, #16]",
    "keys x2",
    "ldp x29, x30, [sp], #32",
    "retab",
    // A signature over the first x1 words at x0, each with the one before it.
    "keys_seal: pacibsp",
    "mov x9, x0",
    "mov x0, #0",
    "1: ldr x10, [x9], #8",
    "eor x10, x10, x0, ror #7",
    "pacga x11, x10, x1",
    "eor x0, x11, x0, ror #13",
    "subs x1, x1, #1",
    "b.ne 1b",
    "retab",
    // The programs: x0 is their data, x1 how often.
    ".balign 64",
    ".global keys_program, keys_program_end",
    "keys_program: mov x20, x0",
    "mov x21, x1",
    "mov x22, x1",
    "mov x23, #0",
    "adr x9, 5f",
    "adr x10, 6f",
    "adr x11, 7f",
    "adr x12, 8f",
    "add x13, x20, #8",
    "add x14, x20, #16",
    "add x15, x20, #24",
    "pacia x9, x20",
    "pacib x10, x13",
    "pacia x11, x14",
    "pacib x12, x15",
    "stp x9, x10, [x20]",
    "stp x11, x12, [x20, #16]",
    // A pointer that was signed for its place, by one of two keys.
    "2: and x9, x21, #3",
    "add x9, x20, x9, lsl #3",
    "ldr x8, [x9]",
    "mov x0, x22",
    "tbnz x21, #0, 3f",
    "blraa x8, x9",
    "b 4f",
    "3: blrab x8, x9",
    "4: eor x22, x0, x22, ror #17",
    // Its state, with a signature beside it.
    "pacga x9, x22, x21",
    "stp x22, x9, [x20, #32]",
    "mov x10, #4",
    "9: ldp x11, x12, [x20, #32]",
    "pacga x11, x11, x21",
    "cmp x11, x12",
    "cinc x23, x23, ne",
    "subs x10, x10, #1",
    "b.ne 9b",
    // Pointers to data.
    "pacda x20, x22",
    "eor x13, x20, x21",
    "eor x13, x13, x21",
    "autda x13, x22",
    "ldr x14, [x13, #48]",
    "autda x20, x22",
    "add x15, x20, #56",
    "pacdza x15",
    "ldraa x15, [x15]",
    "add x22, x22, x14",
    "eor x22, x22, x15",
    "subs x21, x21, #1",
    "b.ne 2b",
    "mov x0, x22",
    "mov x1, x23",
    "svc #{DONE}",
    // Calls inside of calls, whose returns are signed for where the stack is, by one key and by the other.
    "5: pacibsp",
    "stp x29, x30, [sp, #-16]!",
    "mov x1, #6",
    "bl 10f",
    "ldp x29, x30, [sp], #16",
    "retab",
    "6: paciasp",
    "stp x29, x30, [sp, #-16]!",
    "mov x1, #11",
    "bl 11f",
    "ldp x29, x30, [sp], #16",
    "autiasp",
    "ret",
    "7: pacibsp",
    "mul x0, x0, x0",
    "add x0, x0, #41",
    "retab",
    "8: add x0, x0, x0, lsl #5",
    "ret",
    "10: pacibsp",
    "stp x29, x30, [sp, #-16]!",
    "add x0, x0, x1, lsl #20",
    "cbz x1, 12f",
    "sub x1, x1, #1",
    "bl 11f",
    "12: ldp x29, x30, [sp], #16",
    "ror x0, x0, #9",
    "retab",
    "11: paciasp",
    "stp x29, x30, [sp, #-16]!",
    "eor x0, x0, x1",
    "cbz x1, 13f",
    "sub x1, x1, #1",
    "bl 10b",
    "13: ldp x29, x30, [sp], #16",
    "add x0, x0, x0, lsl #3",
    "retaa",
    "keys_program_end:",
    enter = sym crate::start::enter_el0,
    DONE = const DONE,
);

unsafe extern "C" {
    fn keys_load(keys: *const u64);
    fn keys_sign(function: u64, by: u64) -> u64;
    fn keys_call(signed: u64, a: u64, b: u64, c: u64, d: u64, by: u64) -> u64;
    static keys_go: [u32; 0];
    static keys_seal: [u32; 0];
    static keys_program: [u32; 0];
    static keys_program_end: [u32; 0];
}

/// A program, which the vCPU has that took it.
struct Held {
    keys: Keys,
    frame: Frame,
    seal: u64,
    /// The vCPU that ran it last.
    on: u64,
    left: u64,
}

struct Place {
    is_taken: AtomicBool,
    held: UnsafeCell<Held>,
}
// SAFETY: who has set `is_taken` has it alone.
unsafe impl Sync for Place {}

static PLACES: [Place; COUNT] = [const {
    Place {
        is_taken: AtomicBool::new(false),
        held: UnsafeCell::new(Held {
            keys: [0; 10],
            frame: Frame {
                x: [0; 31],
                sp: 0,
                elr: 0,
                spsr: 0,
                esr: 0,
                far: 0,
                vector: 0,
                state: 0,
            },
            seal: 0,
            on: 0,
            left: 0,
        }),
    }
}; COUNT];

/// The kernel's keys, and its pointers, each signed for where it is.
static KERNELS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
static GO: AtomicU64 = AtomicU64::new(0);
static SEAL: AtomicU64 = AtomicU64::new(0);

static ROOT: AtomicU64 = AtomicU64::new(0);
static WANTED: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
static LEFT: AtomicU64 = AtomicU64::new(0);
static STOPPED: AtomicU64 = AtomicU64::new(0);

/// Programs that ended otherwise than alone, that a check of their own failed in, that were ended by an exception; and seals that
/// were broken.
static OTHER: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static ENDED: AtomicU64 = AtomicU64::new(0);
static BROKEN: AtomicU64 = AtomicU64::new(0);
static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
static MOVES: AtomicU64 = AtomicU64::new(0);

fn call(pointer: &AtomicU64, arguments: [u64; 3]) -> u64 {
    let [a, b, c] = arguments;
    let by = pointer.as_ptr() as u64;
    // SAFETY: a function above, by the pointer that `main` signed.
    unsafe { keys_call(pointer.load(Acquire), a, b, c, 0, by) }
}

/// Runs a program until its next exception, with its keys.
fn go(held: &mut Held) {
    let kernels = KERNELS.as_ptr() as u64;
    call(
        &GO,
        [
            &raw mut held.frame as u64,
            held.keys.as_ptr() as u64,
            kernels,
        ],
    );
}

/// The signature over what goes on with a program.
fn seal(held: &Held) -> u64 {
    // The registers, SP, ELR and SPSR.
    call(&SEAL, [&raw const held.frame as u64, 34, 0])
}

fn start(program: usize) -> Frame {
    let mut frame = user(LOW, data_of(program), TURNS);
    frame.sp = data_of(program) + PAGE;
    frame
}

fn turn_on() {
    set!("sctlr_el1", read!("sctlr_el1") | KEYS_ON);
    // SAFETY: the kernel's, which nothing that runs has signed anything with yet.
    unsafe { keys_load(KERNELS.as_ptr().cast()) };
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let low = Tables::new(Granule::K16);
    let code = fresh(1);
    let from = physical(&raw const keys_program);
    let len = &raw const keys_program_end as u64 - &raw const keys_program as u64;
    for n in (0..len).step_by(4) {
        // SAFETY: one of the words above.
        let word = unsafe { reach::<u32>(from + n).read_volatile() };
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(code + n).write_volatile(word) };
        maintain!("dc cvau", reach::<u8>(code + n) as u64);
    }
    maintain!("ic ialluis");
    low.map(LOW, 3, code, MEMORY | READ_ONLY | USER);
    let mut random = Random(0x0123_4567_89ab_cdef);
    let mut key = || {
        random.below(2);
        random.0
    };
    for word in &KERNELS {
        word.store(key(), SeqCst);
    }
    for (program, place) in PLACES.iter().enumerate() {
        let page = fresh(1);
        for (at, value) in [(48, key()), (56, key())] {
            // SAFETY: as above.
            unsafe { reach::<u64>(page + at).write_volatile(value) };
        }
        low.map(data_of(program), 3, page, MEMORY | USER | PXN | UXN);
        // SAFETY: no other vCPU runs yet.
        let held = unsafe { &mut *place.held.get() };
        held.keys.fill_with(&mut key);
        held.left = EFFORT.load(SeqCst) * 4;
    }
    ROOT.store(low.root, SeqCst);
    use_low(low.root);
    turn_on();
    for (pointer, function) in [(&GO, &raw const keys_go), (&SEAL, &raw const keys_seal)] {
        // SAFETY: signs a number.
        let signed = unsafe { keys_sign(function as u64, pointer.as_ptr() as u64) };
        pointer.store(signed, SeqCst);
    }

    // Each alone first, and by nothing interrupted.
    let mut all = 0u64;
    for (program, place) in PLACES.iter().enumerate() {
        // SAFETY: as above.
        let held = unsafe { &mut *place.held.get() };
        held.frame = start(program);
        go(held);
        let is_done = held.frame.class() == SVC && held.frame.esr & 0xffff == DONE;
        if !is_done || held.frame.x[1] != 0 {
            say!(
                "alone, a program ended with esr {:08x} at +{:x}, {} checks failed",
                held.frame.esr,
                held.frame.elr.wrapping_sub(LOW),
                held.frame.x[1]
            );
        }
        WANTED[program].store(held.frame.x[0], SeqCst);
        all = all.rotate_left(9) ^ held.frame.x[0];
        held.frame = start(program);
        held.seal = seal(held);
    }
    say!("what the programs come to alone: {all:#x}");
    LEFT.store(COUNT as u64, SeqCst);
    gic::start();
    let since = now();
    for cpu in 1..CPUS {
        crate::psci::start(cpu);
    }
    work();
    while STOPPED.load(SeqCst) < CPUS {
        spin_loop();
    }
    let ms = (now() - since) * 1000 / read!("cntfrq_el0");
    let [other, failed, ended, broken, interrupts, moves] =
        [&OTHER, &FAILED, &ENDED, &BROKEN, &INTERRUPTS, &MOVES].map(|n| n.load(SeqCst));
    say!("programs that came to something else: {other}");
    say!("programs that found a signature wrong: {failed}");
    say!("programs that an exception ended: {ended}");
    say!("saved registers whose signature was wrong: {broken}");
    say!(
        "they were interrupted: {}, and moved to another vCPU: {}",
        interrupts > 0,
        moves > 0
    );
    say!("# {interrupts} interrupts, {moves} moves, {ms} ms");
}

pub(crate) fn other() -> ! {
    use_low(ROOT.load(SeqCst));
    turn_on();
    work();
    crate::psci::cpu_off()
}

/// Goes on with one program after the other, each until its next interrupt.
fn work() {
    let cpu = crate::start::number() as u64;
    gic::join();
    mark(ENABLE, VIRTUAL);
    set_priority(VIRTUAL, 0x40);
    let hz = read!("cntfrq_el0");
    let mut random = Random(0xdead_beef + cpu);
    set!("cntv_ctl_el0", 1);
    let mut next = cpu as usize;
    while LEFT.load(SeqCst) > 0 {
        next = (next + 1) % COUNT;
        let place = &PLACES[next];
        if place.is_taken.swap(true, AcqRel) {
            spin_loop();
            continue;
        }
        // SAFETY: this vCPU has taken it.
        let held = unsafe { &mut *place.held.get() };
        if held.left > 0 {
            MOVES.fetch_add(u64::from(held.on != cpu), Relaxed);
            held.on = cpu;
            BROKEN.fetch_add(u64::from(seal(held) != held.seal), Relaxed);
            let us = 5 + random.below(200) as u64;
            set!("cntv_tval_el0", hz * us / 1_000_000);
            go(held);
            after(next, held);
            held.seal = seal(held);
        }
        place.is_taken.store(false, Release);
    }
    set!("cntv_ctl_el0", 0);
    STOPPED.fetch_add(1, SeqCst);
}

/// What has stopped a program.
fn after(program: usize, held: &mut Held) {
    let frame = &held.frame;
    if frame.vector & 0x1ff == 0x80 {
        let interrupt = acknowledge();
        // Far away, until a program runs again.
        set!("cntv_tval_el0", read!("cntfrq_el0"));
        end(interrupt);
        INTERRUPTS.fetch_add(1, Relaxed);
        return;
    }
    if frame.class() == SVC && frame.esr & 0xffff == DONE {
        FAILED.fetch_add(u64::from(frame.x[1] != 0), Relaxed);
        let wanted = WANTED[program].load(Relaxed);
        OTHER.fetch_add(u64::from(frame.x[0] != wanted), Relaxed);
    } else {
        ENDED.fetch_add(1, Relaxed);
    }
    held.frame = start(program);
    held.left -= 1;
    if held.left == 0 {
        LEFT.fetch_sub(1, SeqCst);
    }
}
