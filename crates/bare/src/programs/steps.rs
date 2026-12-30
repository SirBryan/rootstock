//! Steps, as a debugger has a program do one instruction and then hear of it: MDSCR_EL1.SS and SPSR_EL1.SS. First with the MMU off, then
//! exclusives and faults with it on.
//!
//! Each line is one exception. Where it is a step's, the program goes on from there with SPSR_EL1.SS set, so that the next instruction is done.
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::cpu::{FLAGS, Frame, Told, enter, hook, step_over, user};
use crate::mmu::{
    Granule, MEMORY, PXN, READ_ONLY, Tables, USER, UXN, climb, fresh, reach, use_low,
};

/// MDSCR_EL1's: steps, and EL1's own.
const STEPS: u64 = 1 << 0;
const KERNEL: u64 = 1 << 13;
/// SPSR_EL1's: an instruction is to be done before the exception.
const SS: u64 = 1 << 21;
/// The class of the exception that ends a step at EL0.
const STEP: u64 = 0x32;
/// SPSR_EL1 for EL1 with its own stack pointer, and all masked but exceptions for debuggers.
const UNMASKED: u64 = 0b0101 | 7 << 6;

/// Some memory that nobody uses.
const LINE: u64 = 0x4100_0000;

const PAGE: u64 = 1 << 14;
/// With the MMU on: the code, a page to write, and one that isn't there at first.
const CODE: u64 = 0x10_0000_0000;
const OPEN: u64 = CODE + PAGE;
const LATE: u64 = OPEN + PAGE;
/// The instructions that are copied for each part at most.
const MOST: u64 = 16;

pub(crate) fn run() -> ! {
    // The recordings are a hypervisor's guest's, which keeps the lock to itself. So nothing is told of what it does.
    set!("oslar_el1", 0);
    set!("mdscr_el1", STEPS);
    plain();
    not_done();
    calls();
    switched();
    el1();
    climb(Granule::K16, main)
}

/// Copies EL0's code to where EL0 finds it, and gives that address.
fn placed(at: u64, page: u64, part: u64) -> u64 {
    let to = part * MOST * 4;
    for n in (0..MOST * 4).step_by(4) {
        // SAFETY: of this program's code, or right behind the piece that is meant.
        let word =
            unsafe { core::ptr::with_exposed_provenance::<u32>((at + n) as usize).read_volatile() };
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(page + to + n).write_volatile(word) };
        maintain!("dc cvau", reach::<u8>(page + to + n) as u64);
    }
    maintain!("ic ialluis");
    CODE + to
}

extern "C" fn main() {
    let low = Tables::new(Granule::K16);
    let (code, open, late) = (fresh(1), fresh(1), fresh(1));
    let data = MEMORY | USER | PXN | UXN;
    low.map(CODE, 3, code, MEMORY | READ_ONLY | USER);
    low.map(OPEN, 3, open, data);
    use_low(low.root);
    exclusives(code);
    let at = el0_code!("ldr x0, [x1]", "add x0, x0, #1");
    let at = placed(at, code, 1);
    let mut frame = started(at, 0, LATE);
    walk("a load of nothing", at, &mut frame, 2);
    low.map(LATE, 3, late, data);
    walk("the same, mended", at, &mut frame, 9);
    let at = el0_code!("ldaxr x0, [x1]");
    let at = placed(at, code, 2);
    let mut frame = started(at, 0, OPEN + PAGE / 2 - 1);
    walk("a load that isn't aligned", at, &mut frame, 2);
    let at = el0_code!("br x1");
    let at = placed(at, code, 3);
    walk(
        "a branch to nothing",
        at,
        &mut started(at, 0, LATE + PAGE),
        2,
    );
    set!("mdscr_el1", 0);
}

/// Goes on until an exception that is no step's, or for `most` of them.
fn walk(what: &str, at: u64, frame: &mut Frame, most: u32) {
    for _ in 0..most {
        enter(frame);
        let told = Told { frame: *frame, at };
        say!("{what}: {told}, x0 {:#x}", frame.x[0]);
        if frame.class() != STEP {
            break;
        }
        frame.spsr |= SS;
    }
}

fn started(at: u64, x0: u64, x1: u64) -> Frame {
    let mut frame = user(at, x0, x1);
    frame.spsr |= SS;
    frame
}

/// What goes on behind itself, and what goes elsewhere.
fn plain() {
    let at = el0_code!(
        "nop",
        "add x0, x0, #1",
        "adds x0, x0, #1",
        "b 4f",
        "nop",
        "4: nop"
    );
    walk("one by one", at, &mut started(at, 1, 0), 9);
    let at = el0_code!("cbz x0, 4f", "cbnz x0, 4f", "nop", "4: tbz x0, #0, 4b");
    walk("conditions", at, &mut started(at, 2, 0), 4);
    let at = el0_code!("b .");
    walk("a branch to itself", at, &mut started(at, 0, 0), 3);
    let at = el0_code!("bl 4f", "mov x0, #7", "b 5f", "4: ret", "5: nop");
    walk("a call", at, &mut started(at, 0, 0), 9);
    let at = el0_code!("adr x1, 4f", "br x1", "nop", "4: nop");
    walk("a pointer", at, &mut started(at, 0, 0), 9);
    let at = el0_code!("ldr x0, [x1]", "str x0, [x1, #8]", "ldp x0, x2, [x1]");
    walk("memory", at, &mut started(at, 0, LINE), 9);
    let at = el0_code!(
        "mrs x0, tpidr_el0",
        "msr nzcv, xzr",
        "isb",
        "dmb ish",
        "yield"
    );
    walk("registers", at, &mut started(at, 1, 0), 9);
}

/// An exception between the two ends what the first one began, so the second one fails.
fn exclusives(code: u64) {
    let at = el0_code!(
        "ldxr x0, [x1]",
        "add x0, x0, #1",
        "stxr w2, x0, [x1]",
        "mov x0, x2",
        "ldaxp x2, x3, [x1]",
        "clrex"
    );
    let at = placed(at, code, 0);
    walk("exclusives", at, &mut started(at, 1, OPEN), 9);
}

/// What has another exception is still to be done behind it.
fn not_done() {
    let at = el0_code!("brk #1");
    walk("a breakpoint", at, &mut started(at, 0, 0), 2);
    let at = el0_code!("udf #1");
    walk("undefined", at, &mut started(at, 0, 0), 2);
    let at = el0_code!("mrs x0, vbar_el1");
    walk("a register of the kernel", at, &mut started(at, 0, 0), 2);
}

/// A call is done as its exception comes, so the step's is the next one, before any instruction.
fn calls() {
    let at = el0_code!("svc #1", "nop");
    let mut frame = started(at, 0, 0);
    walk("a system call", at, &mut frame, 1);
    walk("behind it", at, &mut frame, 9);
}

fn switched() {
    let at = el0_code!("nop", "nop");
    let mut frame = user(at, 0, 0);
    walk("nothing is to be done", at, &mut frame, 2);
    set!("mdscr_el1", 0);
    walk("switched off", at, &mut started(at, 0, 0), 2);
    set!("mdscr_el1", STEPS);
}

/// Where the code of EL1 begins that is told of.
static AT: AtomicU64 = AtomicU64::new(0);

fn stepped(frame: &mut Frame) {
    let at = AT.load(Relaxed);
    let told = Told { frame: *frame, at };
    say!("at el1: {told}, x0 {:#x}", frame.x[0]);
    if frame.class() == STEP + 1 {
        frame.spsr |= SS;
    } else {
        step_over(frame);
    }
}

fn el1() {
    hook(Some(stepped));
    for control in [STEPS, STEPS | KERNEL] {
        say!("at el1, {control:#x}");
        set!("mdscr_el1", control);
        let at: u64;
        // SAFETY: only takes an address.
        unsafe { asm!("adr {at}, 7f", at = out(reg) at) };
        AT.store(at, Relaxed);
        // SAFETY: it goes on in the next line, with all masks as they were at the end, and the handler keeps all registers but the two.
        unsafe {
            asm!("msr elr_el1, {at}", "msr spsr_el1, {spsr}", "eret",
                "7: nop", "add x0, x0, #1", "svc #1", "mrs x1, currentel", "msr daifset, #8", "add x0, x0, #1", "nop",
                at = in(reg) at, spsr = in(reg) UNMASKED | FLAGS | SS, inout("x0") 0_u64 => _, out("x1") _)
        };
    }
    hook(None);
}
