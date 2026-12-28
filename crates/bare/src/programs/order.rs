//! The order of memory between vCPUs: the litmus tests of [`litmus`], in several ways each.
//!
//! **Choices.** What ARM allows is only remarked. Each test runs at both levels, and there with some or all
//! vCPUs at other addresses of the same memory. To the architecture they are all alike, but a machine may
//! do accesses to a page of the low half that EL0 may not touch, or by an address with a tag, in another way.
//!
//! **Over a page's end.** The memory for EL0 is two pages that lie the other way round than their addresses, so what goes over the end
//! of the first is in two places. EL1 has them in a row.
//!
//! **Eight programs**, one for each level and choice of addresses. As one it took longer than any test beside it.
//!
//! A test has up to 4 vCPUs. On 8, two sets of them run it at the same time, each in memory of its own.
use core::arch::{asm, global_asm};
use core::array;
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};

use litmus::{BEFORE_END, Reach, Registers, Round, SHAPES, Shape, VCPUS, WORDS};

use crate::cpu::{enter, user};
use crate::mmu::{Granule, MEMORY, READ_ONLY, Tables, USER, climb, fresh, reach, use_low};
use crate::programs::{EFFORT, RUNNING};
use crate::psci::cpu_off;

/// How many sets of vCPUs run the same test side by side.
const SETS: usize = bare::ORDERED / VCPUS;
const CPUS: usize = SETS * VCPUS;
const VARIANTS: usize = 12;
const ROUNDS: usize = 1500;

/// The memory for EL1 alone, and for EL0; the code and the answers for EL0.
const LOW: u64 = 0x10_0000_0000;
const USERS: u64 = 0x10_1000_0000;
const USERS_CODE: u64 = 0x10_2000_0000;
const USERS_ROUNDS: u64 = 0x10_3000_0000;
const PAGE: u64 = 1 << 14;
/// Where a run's memory begins in two pages.
const FIRST: u64 = PAGE - BEFORE_END as u64;
/// Of an address, which is as good without it.
const TAG: u64 = 0x5a << 56;

struct Mode {
    program: &'static str,
    name: &'static str,
    /// At EL0.
    user: bool,
    /// Which of the vCPUs use the other addresses, as bits.
    elsewhere: u64,
    rounds: usize,
}

const fn mode(program: &'static str, name: &'static str, user: bool, elsewhere: u64) -> Mode {
    let rounds = if elsewhere == 0 { ROUNDS } else { ROUNDS / 5 };
    Mode {
        program,
        name,
        user,
        elsewhere,
        rounds,
    }
}

const MODES: [Mode; 8] = [
    mode("order", "", false, 0),
    mode("order-first", ", the first elsewhere", false, 0b0001),
    mode("order-last", ", the last elsewhere", false, 0b1110),
    mode("order-all", ", all elsewhere", false, 0b1111),
    mode("order-el0", " at el0", true, 0),
    mode("order-el0-first", " at el0, the first tagged", true, 0b0001),
    mode("order-el0-last", " at el0, the last tagged", true, 0b1110),
    mode("order-el0-all", " at el0, all tagged", true, 0b1111),
];

/// How each vCPU starts. Written by the first, while the others wait for `STEP`.
struct Starts(UnsafeCell<[Registers; CPUS]>);
// SAFETY: `STEP` and `DONE` say whose turn it is.
unsafe impl Sync for Starts {}
static STARTS: Starts = Starts(UnsafeCell::new([[0; 28]; CPUS]));

/// How many runs have begun, how many vCPUs of a set take part in this one, at which level, and how many are done
/// with it.
static STEP: AtomicUsize = AtomicUsize::new(0);
static PART: AtomicUsize = AtomicUsize::new(0);
static AT_EL0: AtomicBool = AtomicBool::new(false);
static DONE: AtomicUsize = AtomicUsize::new(0);
static CODE: AtomicU64 = AtomicU64::new(0);
static ROOT: AtomicU64 = AtomicU64::new(0);
const END: usize = usize::MAX;
/// `svc #0`.
const SVC: u32 = 0xd400_0001;

global_asm!(
    // x0: the registers; x1: the code, which may change any but the stack pointer.
    ".global run_litmus",
    "run_litmus:",
    "stp x19, x20, [sp, #-96]!",
    "stp x21, x22, [sp, #16]",
    "stp x23, x24, [sp, #32]",
    "stp x25, x26, [sp, #48]",
    "stp x27, x28, [sp, #64]",
    "stp x29, x30, [sp, #80]",
    "mov x28, x1",
    "ldp x2, x3, [x0, #16]",
    "ldp x4, x5, [x0, #32]",
    "ldp x6, x7, [x0, #48]",
    "ldp x19, x20, [x0, #152]",
    "ldp x21, x22, [x0, #168]",
    "ldp x23, x24, [x0, #184]",
    "ldp x25, x26, [x0, #200]",
    "ldr x27, [x0, #216]",
    "ldp x0, x1, [x0]",
    "blr x28",
    "ldp x21, x22, [sp, #16]",
    "ldp x23, x24, [sp, #32]",
    "ldp x25, x26, [sp, #48]",
    "ldp x27, x28, [sp, #64]",
    "ldp x29, x30, [sp, #80]",
    "ldp x19, x20, [sp], #96",
    "ret",
);
unsafe extern "C" {
    fn run_litmus(registers: *const Registers, code: u64);
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let low = Tables::new(Granule::K16);
    let pages = (ROUNDS * size_of::<Round>()).div_ceil(1 << 14) as u64;
    let code = fresh(1);
    low.map(USERS_CODE, 3, code, MEMORY | USER | READ_ONLY);
    let sets: [Memory; SETS] = array::from_fn(|set| {
        let (shared, rounds) = (fresh(2), fresh(pages));
        let at = (set as u64) << 21;
        for (page, other) in [(0, PAGE), (PAGE, 0)] {
            low.map(LOW + at + page, 3, shared + page, MEMORY);
            low.map(USERS + at + page, 3, shared + other, MEMORY | USER);
        }
        for page in (0..pages).map(|n| n << 14) {
            low.map(USERS_ROUNDS + at + page, 3, rounds + page, MEMORY | USER);
        }
        Memory {
            shared: reach(shared),
            rounds: reach(rounds),
            at,
        }
    });
    ROOT.store(low.root, SeqCst);
    CODE.store(reach::<u8>(code) as u64, SeqCst);
    set_up();
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    let its = bare::PROGRAMS[RUNNING.load(SeqCst)].name;
    let modes = MODES.iter().enumerate();
    for (n, mode) in modes.filter(|(_, mode)| mode.program == its) {
        for shape in SHAPES {
            let (mut ways, mut wrong, mut seen) = (0, 0, 0);
            for choice in shape.some(VARIANTS * EFFORT.load(SeqCst) as usize, n) {
                let found = race(&sets, shape, choice, mode);
                ways += 1;
                seen += found;
                if found != 0 && !shape.allowed {
                    wrong += 1;
                    let (names, offset) = shape.describe(choice);
                    say!("# {names:?} at {offset}: {found} of {}", SETS * mode.rounds);
                }
            }
            say!("{}{}: {wrong} wrong", shape.name, mode.name);
            if shape.allowed {
                say!("# {ways} ways, {seen} times");
            }
        }
    }
    STEP.store(END, SeqCst);
}

/// What one set of vCPUs has for itself.
struct Memory {
    /// Two pages. A run's memory begins at `FIRST` in them.
    shared: *mut [u8; 2 * PAGE as usize],
    rounds: *mut Round,
    /// Where it is behind `LOW`, `USERS` and `USERS_ROUNDS`.
    at: u64,
}

/// How often a variant's outcome came.
fn race(sets: &[Memory; SETS], shape: &Shape, choice: usize, mode: &Mode) -> usize {
    let code = CODE.load(SeqCst);
    for vcpu in 0..shape.vcpus() {
        let mut words = [0; WORDS];
        shape.code(choice, vcpu, &mut words);
        let at = (code as *mut [u32; WORDS]).wrapping_add(vcpu);
        // SAFETY: the page for it, which nobody runs now.
        unsafe { at.write_volatile(words) };
        let elsewhere = mode.elsewhere >> vcpu & 1 != 0;
        for (set, memory) in sets.iter().enumerate() {
            let (shared, rounds) = match mode.user {
                true => (USERS + memory.at + FIRST, USERS_ROUNDS + memory.at),
                false => (memory.shared as u64 + FIRST, memory.rounds as u64),
            };
            let tested = match (elsewhere, mode.user) {
                (false, _) => shared,
                (true, false) => LOW + memory.at + FIRST,
                (true, true) => shared | TAG,
            };
            let reach = Reach {
                shared,
                tested,
                rounds,
            };
            let start = shape.registers(choice, vcpu, mode.rounds as u64, reach);
            let to = STARTS.0.get().cast::<Registers>();
            // SAFETY: the others wait.
            unsafe { to.wrapping_add(set * VCPUS + vcpu).write(start) };
        }
    }
    // SAFETY: as above. `svc` behind the code, where it goes at the end at EL0.
    unsafe {
        (code as *mut u32)
            .wrapping_add(WORDS * VCPUS)
            .write_volatile(SVC)
    };
    for line in (0..=size_of::<[u32; WORDS]>() * VCPUS).step_by(64) {
        // SAFETY: cleans and drops cache lines, which changes no contents.
        unsafe { asm!("dc cvau, {a}", "dsb ish", "ic ivau, {a}", a = in(reg) code + line as u64) };
    }
    // SAFETY: waits for these.
    unsafe { asm!("dsb ish", "isb") };
    for memory in sets {
        // SAFETY: the two pages, and the others wait.
        unsafe { memory.shared.write_bytes(0, 1) };
    }
    DONE.store(0, SeqCst);
    PART.store(shape.vcpus(), SeqCst);
    AT_EL0.store(mode.user, SeqCst);
    STEP.fetch_add(1, SeqCst);
    part(0);
    while DONE.load(SeqCst) != CPUS {
        spin_loop();
    }
    let rounds = sets.iter().flat_map(|memory| {
        // SAFETY: rounds that all have written.
        (0..mode.rounds).map(|n| unsafe { memory.rounds.wrapping_add(n).read_volatile() })
    });
    rounds.filter(|round| (shape.is_it)(round)).count()
}

/// What each vCPU needs before the first run.
fn set_up() {
    // FPEN: vector registers for all.
    set!("cpacr_el1", 3 << 20);
    // EL0 may use DC ZVA, and the low half's addresses may have tags.
    set!("sctlr_el1", read!("sctlr_el1") | 1 << 14);
    set!("tcr_el1", read!("tcr_el1") | 1 << 37);
    use_low(ROOT.load(SeqCst));
    // From here on a machine may tell EL0's pages of the low half from the others.
    // SAFETY: a load of the runs' memory.
    unsafe { asm!("ldtr {}, [{}]", out(reg) _, in(reg) USERS) };
}

fn part(cpu: usize) {
    let vcpu = cpu % VCPUS;
    if vcpu < PART.load(SeqCst) {
        let start = STARTS.0.get().cast::<Registers>().wrapping_add(cpu);
        let code = (vcpu * size_of::<[u32; WORDS]>()) as u64;
        if AT_EL0.load(SeqCst) {
            let mut frame = user(USERS_CODE + code, 0, 0);
            // SAFETY: written before this run began.
            let start = unsafe { start.read() };
            frame.x[..start.len()].copy_from_slice(&start);
            frame.x[30] = USERS_CODE + size_of::<[[u32; WORDS]; VCPUS]>() as u64;
            enter(&mut frame);
            if frame.class() != crate::cpu::SVC {
                say!("vCPU {cpu} has esr {:08x} at {:x}", frame.esr, frame.elr);
            }
        } else {
            // SAFETY: the code reaches the memory of the run alone, and comes back.
            unsafe { run_litmus(start, CODE.load(SeqCst) + code) };
        }
    }
    DONE.fetch_add(1, SeqCst);
}

pub(crate) fn other(cpu: usize) -> ! {
    set_up();
    let mut done = 0;
    loop {
        let step = STEP.load(SeqCst);
        if step == END {
            cpu_off();
        }
        if step == done {
            spin_loop();
            continue;
        }
        done = step;
        // SAFETY: only waits, for the new code to count here.
        unsafe { asm!("isb") };
        part(cpu);
    }
}
