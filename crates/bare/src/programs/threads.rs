//! Threads that are stopped at any instruction and go on wherever a vCPU takes them up, as under any operating system.
//!
//! **A thread's own state**: every general and vector register, SP, the flags, FPCR, FPSR and the thread registers change
//! in each turn of its loop, each by itself, so one that is lost, set back or changed twice stays wrong to the end.
//! Each thread runs once without any interrupt, and must end in the same state each time that it runs again.
//!
//! **What they share**: numbers that each turn adds one to, by CAS, LDADD, exclusives and CASP, and a list of free blocks in
//! the shape of an allocator's. Its word has the first block, how many there are, and a number that goes up with each block
//! that is given back. Each turn takes a block, finds the link of a free one there, writes its own mark, and gives back the
//! one it took a turn before, with the mark still in it. So an exchange that is done twice, or that is told of and not
//! done, is seen: a number doesn't add up, or a block has two owners.
//!
//! In the second part the pages go too: one is taken away or closed to stores, and copied into another frame before it
//! comes back. No store by the old entry may be missing in the copy.
use core::arch::{asm, global_asm};
use core::array::from_fn;
use core::hint::spin_loop;
use core::sync::atomic::{
    AtomicU64,
    Ordering::{Relaxed, SeqCst},
};

use super::regions::{Lock, Random};
use crate::cpu::{Frame, SVC, enter};
use crate::gic::{self, VIRTUAL, acknowledge, end};
use crate::mmu::{
    Granule, MEMORY, NOT_GLOBAL, READ_ONLY, TABLE, Tables, USER, UXN, climb, fresh, reach, settle,
    use_low,
};
use crate::programs::{EFFORT, each_took, now};
use crate::psci::cpu_off;

const CPUS: usize = bare::RACERS;
const COUNT: usize = 12;
/// How often threads run in each part, all together, and the turns of a run.
const RUNS: u64 = 20_000;
const TURNS: u64 = 200;

const PAGE: u64 = 1 << 14;
const LOW: u64 = 0x10_0000_0000;
/// The pages from there on: code, the shared numbers, the blocks, and one for each thread.
const NUMBERS: usize = 1;
const BLOCKS: usize = 2;
const OWN: usize = 3;
const PAGES: usize = OWN + COUNT;

/// Where in the page of numbers each is.
const BY_CAS: u64 = 0;
const BY_ADD: u64 = 128;
const BY_EXCLUSIVES: u64 = 256;
const BY_PAIR: u64 = 384;
const LIST: u64 = 512;
/// The list's word: the first block's place in 16 bytes, how many there are, and how often one was given back.
const FIRST: u64 = 0x7ff;
const ONE: u64 = 1 << 11;
const GIVEN: u64 = 1 << 44;
const FREE: u64 = 64;
const BLOCK: u64 = 224;
/// What a free block's first word is, but for its address.
const COOKIE: u64 = 0x5065_c321_4d95_b73f;
/// Where a thread's page has the block that it holds.
const HELD: u64 = 64;

const DONE: u64 = 1;
const IRQ: u64 = 0x480;
const FETCH_EL0: u64 = 0x20;
const DATA_EL0: u64 = 0x24;
/// SPSR_EL1.I and F.
const MASKED: u64 = 3 << 6;

global_asm!(
    ".arch_extension fp",
    ".arch_extension simd",
    ".arch_extension lse",
    ".macro grow n",
    "add v\\n\\().2d, v\\n\\().2d, v30.2d",
    ".endm",
    // One thread's loop. The eight registers are those that it does the shared part with: a and b, and g and h, are pairs.
    // x24: the thread's mark, x25: the cookie, x26: the turns left, x27: its own page, x28: the numbers.
    ".macro turns a, b, c, d, e, f, g, h",
    ".balign 64",
    "10:",
    ".irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 29, 30",
    "add x\\n, x\\n, #\\n + 1",
    ".endr",
    "add sp, sp, #16",
    // The flags stay in between.
    "adds x0, x0, x1",
    ".irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14",
    "grow \\n",
    ".endr",
    "adcs x2, x2, x3",
    "adcs x4, x4, x5",
    ".irp n, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29",
    "grow \\n",
    ".endr",
    "adcs x6, x6, x7",
    "adcs x18, x18, x19",
    "adc x20, x20, x21",
    "stp x\\a, x\\b, [x27]",
    "stp x\\c, x\\d, [x27, #16]",
    "stp x\\e, x\\f, [x27, #32]",
    "stp x\\g, x\\h, [x27, #48]",
    // As FPCR rounds.
    "ucvtf d31, x5",
    "fmov x\\a, d31",
    "eor x23, x23, x\\a",
    "mrs x\\a, tpidrro_el0",
    "eor x22, x22, x\\a",
    "mrs x\\a, tpidr_el0",
    "add x\\a, x\\a, #1",
    "msr tpidr_el0, x\\a",
    // The numbers.
    "ldr x\\c, [x28]",
    "11:",
    "add x\\h, x\\c, #1",
    "mov x\\g, x\\c",
    "cas x\\g, x\\h, [x28]",
    "cmp x\\g, x\\c",
    "mov x\\c, x\\g",
    "b.ne 11b",
    "add x\\f, x28, #{add}",
    "mov x\\d, #1",
    "ldadd x\\d, x\\e, [x\\f]",
    "add x\\f, x28, #{exclusives}",
    "12:",
    "ldxr x\\g, [x\\f]",
    "add x\\g, x\\g, #1",
    "stxr w\\h, x\\g, [x\\f]",
    "cbnz w\\h, 12b",
    "add x\\f, x28, #{pair}",
    "ldp x\\a, x\\b, [x\\f]",
    "13:",
    "mov x\\c, x\\a",
    "mov x\\d, x\\b",
    "add x\\g, x\\a, #1",
    "sub x\\h, x\\b, #1",
    "casp x\\a, x\\b, x\\g, x\\h, [x\\f]",
    "cmp x\\a, x\\c",
    "ccmp x\\b, x\\d, #0, eq",
    "b.ne 13b",
    // Takes a block.
    "add x\\h, x28, #{list}",
    "ldr x\\c, [x\\h]",
    "14:",
    "and x\\f, x\\c, #{first}",
    "add x\\a, x28, #4, lsl #12",
    "add x\\a, x\\a, x\\f, lsl #4",
    "ldp x\\b, x\\d, [x\\a]",
    "sub x\\e, x\\c, #{one}",
    "bfxil x\\e, x\\d, #0, #11",
    "mov x\\g, x\\c",
    "cas x\\g, x\\e, [x\\h]",
    "cmp x\\g, x\\c",
    "b.eq 15f",
    "mov x\\c, x\\g",
    "b 14b",
    "15:",
    "eor x\\f, x25, x\\a",
    "cmp x\\f, x\\b",
    "b.ne 19f",
    "stp xzr, xzr, [x\\a]",
    "str x24, [x\\a]",
    "str x24, [x\\a, #208]",
    "ldr x\\b, [x27, #{held}]",
    "str x\\a, [x27, #{held}]",
    "cbz x\\b, 17f",
    // Gives back the last one.
    "ldr x\\d, [x\\b]",
    "cmp x\\d, x24",
    "b.ne 19f",
    "ldp x\\d, x\\a, [x\\b, #200]",
    "cmp x\\a, x24",
    "b.ne 19f",
    "eor x\\d, x25, x\\b",
    "str x\\d, [x\\b]",
    "sub x\\f, x\\b, x28",
    "sub x\\f, x\\f, #4, lsl #12",
    "lsr x\\f, x\\f, #4",
    "mov x\\a, #{given}",
    "ldr x\\c, [x\\h]",
    "16:",
    "and x\\d, x\\c, #{first}",
    "str x\\d, [x\\b, #8]",
    "add x\\e, x\\c, x\\a",
    "add x\\e, x\\e, #{one}",
    "bfxil x\\e, x\\f, #0, #11",
    "mov x\\g, x\\c",
    "casl x\\g, x\\e, [x\\h]",
    "cmp x\\g, x\\c",
    "mov x\\c, x\\g",
    "b.ne 16b",
    "17:",
    "ldp x\\a, x\\b, [x27]",
    "ldp x\\c, x\\d, [x27, #16]",
    "ldp x\\e, x\\f, [x27, #32]",
    "ldp x\\g, x\\h, [x27, #48]",
    "subs x26, x26, #1",
    "b.ne 10b",
    "svc #{done}",
    "19:",
    "svc #{done} + 1",
    ".endm",
    ".text",
    ".global threads_code",
    ".global threads_code_end",
    ".balign 64",
    "threads_code:",
    "turns 10, 11, 12, 13, 14, 15, 16, 17",
    ".global threads_others",
    ".balign 64",
    "threads_others:",
    // Registers that a translator may well keep in the CPU, and the link register.
    "turns 0, 1, 19, 30, 2, 20, 8, 9",
    "threads_code_end:",
    add = const BY_ADD,
    exclusives = const BY_EXCLUSIVES,
    pair = const BY_PAIR,
    list = const LIST,
    first = const FIRST,
    one = const ONE,
    given = const GIVEN,
    held = const HELD,
    done = const DONE,
);

unsafe extern "C" {
    static threads_code: u32;
    static threads_others: u32;
    static threads_code_end: u32;
}

/// All that EL0 can see of the CPU but for the general registers.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Rest {
    v: [u64; 64],
    fpcr: u64,
    fpsr: u64,
    tpidr: u64,
    tpidrro: u64,
}

impl Rest {
    const ZERO: Rest = Rest {
        v: [0; 64],
        fpcr: 0,
        fpsr: 0,
        tpidr: 0,
        tpidrro: 0,
    };

    fn load(&self) {
        let v = self.v.as_ptr();
        // SAFETY: compiled code uses no vector register.
        unsafe {
            asm!(".arch_extension fp", ".arch_extension simd",
                "ldp q0, q1, [{x}]", "ldp q2, q3, [{x}, #32]", "ldp q4, q5, [{x}, #64]", "ldp q6, q7, [{x}, #96]",
                "ldp q8, q9, [{x}, #128]", "ldp q10, q11, [{x}, #160]", "ldp q12, q13, [{x}, #192]",
                "ldp q14, q15, [{x}, #224]", "ldp q16, q17, [{x}, #256]", "ldp q18, q19, [{x}, #288]",
                "ldp q20, q21, [{x}, #320]", "ldp q22, q23, [{x}, #352]", "ldp q24, q25, [{x}, #384]",
                "ldp q26, q27, [{x}, #416]", "ldp q28, q29, [{x}, #448]", "ldp q30, q31, [{x}, #480]",
                "msr fpcr, {c}", "msr fpsr, {s}", x = in(reg) v, c = in(reg) self.fpcr, s = in(reg) self.fpsr)
        };
        set!("tpidr_el0", self.tpidr);
        set!("tpidrro_el0", self.tpidrro);
    }

    fn store(&mut self) {
        let v = self.v.as_mut_ptr();
        // SAFETY: writes the 512 bytes that are there.
        unsafe {
            asm!(".arch_extension fp", ".arch_extension simd",
                "stp q0, q1, [{x}]", "stp q2, q3, [{x}, #32]", "stp q4, q5, [{x}, #64]", "stp q6, q7, [{x}, #96]",
                "stp q8, q9, [{x}, #128]", "stp q10, q11, [{x}, #160]", "stp q12, q13, [{x}, #192]",
                "stp q14, q15, [{x}, #224]", "stp q16, q17, [{x}, #256]", "stp q18, q19, [{x}, #288]",
                "stp q20, q21, [{x}, #320]", "stp q22, q23, [{x}, #352]", "stp q24, q25, [{x}, #384]",
                "stp q26, q27, [{x}, #416]", "stp q28, q29, [{x}, #448]", "stp q30, q31, [{x}, #480]",
                x = in(reg) v)
        };
        // FPCR and FPSR.
        self.fpcr = read!("s3_3_c4_c4_0");
        self.fpsr = read!("s3_3_c4_c4_1");
        self.tpidr = read!("tpidr_el0");
        self.tpidrro = read!("tpidrro_el0");
    }
}

#[derive(Clone, Copy)]
struct Thread {
    frame: Frame,
    rest: Rest,
    is_running: bool,
}

struct System {
    threads: [Thread; COUNT],
    /// What each begins with, and the state that it is to end in.
    first: [Thread; COUNT],
    last: [Thread; COUNT],
    /// Where the pages are, and a frame that nobody has.
    frames: [u64; PAGES],
    spare: u64,
    /// Runs that have not begun.
    left: u64,
}

const NONE: Thread = Thread {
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
    rest: Rest::ZERO,
    is_running: false,
};
static SYSTEM: Lock<System> = Lock::new(System {
    threads: [NONE; COUNT],
    first: [NONE; COUNT],
    last: [NONE; COUNT],
    frames: [0; PAGES],
    spare: 0,
    left: 0,
});
static ROOT: AtomicU64 = AtomicU64::new(0);
static SEED: AtomicU64 = AtomicU64::new(0);
static STEP: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
/// Threads that ended in another state, blocks that weren't as they had been left, and exceptions that nobody asked for.
static OTHERWISE: AtomicU64 = AtomicU64::new(0);
static SPOILT: AtomicU64 = AtomicU64::new(0);
static ASTRAY: AtomicU64 = AtomicU64::new(0);
static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static MOVED: AtomicU64 = AtomicU64::new(0);
/// How long after its time the timer's interrupt was taken, all together.
static LATE: AtomicU64 = AtomicU64::new(0);

fn tables() -> Tables {
    Tables {
        granule: Granule::K16,
        root: ROOT.load(SeqCst),
    }
}

/// The entry for a page in this frame.
fn entry(page: usize, frame: u64) -> u64 {
    let rights = if page == 0 { READ_ONLY } else { UXN };
    frame | MEMORY | USER | TABLE | NOT_GLOBAL | rights
}

fn va(page: usize) -> u64 {
    LOW + PAGE * page as u64
}

fn put(page: usize, entry: u64) {
    // SAFETY: a page's entry. Only threads use what it leads to, and they get what the kernel gives them.
    unsafe { tables().place(va(page), 3).write_volatile(entry) };
}

/// The word at a physical address of our frames.
fn word_at(at: u64) -> &'static AtomicU64 {
    // SAFETY: frames are there for good, and whoever uses them does it by atomics or by code of EL0.
    unsafe { &*reach::<AtomicU64>(at) }
}

impl System {
    fn word(&self, page: usize, at: u64) -> &AtomicU64 {
        word_at(self.frames[page] + at)
    }

    /// Fills the list of free blocks.
    fn make_blocks(&self) {
        for n in 0..FREE {
            let at = va(BLOCKS) + n * BLOCK;
            let next = if n + 1 == FREE {
                FIRST
            } else {
                (n + 1) * BLOCK / 16
            };
            self.word(BLOCKS, n * BLOCK).store(COOKIE ^ at, SeqCst);
            self.word(BLOCKS, n * BLOCK + 8).store(next, SeqCst);
        }
        self.word(NUMBERS, LIST).store(FREE * ONE, SeqCst);
    }

    /// How many blocks the list leads to, if each of them is one and a free one.
    fn blocks(&self) -> u64 {
        let (mut next, mut seen) = (self.word(NUMBERS, LIST).load(SeqCst) & FIRST, 0u64);
        while next != FIRST {
            let at = next * 16;
            let is_one = at.is_multiple_of(BLOCK) && at / BLOCK < FREE;
            if !is_one
                || seen >> (at / BLOCK) & 1 != 0
                || self.word(BLOCKS, at).load(SeqCst) != COOKIE ^ (va(BLOCKS) + at)
            {
                return 0;
            }
            seen |= 1 << (at / BLOCK);
            next = self.word(BLOCKS, at + 8).load(SeqCst);
        }
        seen.count_ones().into()
    }

    /// A thread is over: the block that it still holds goes back, as the thread itself does it.
    fn give_held(&self, thread: usize) {
        let held = self.word(OWN + thread, HELD).swap(0, SeqCst);
        if held == 0 {
            return;
        }
        let at = held - va(BLOCKS);
        self.word(BLOCKS, at).store(COOKIE ^ held, SeqCst);
        let word = self.word(NUMBERS, LIST);
        let _ = word.try_update(SeqCst, SeqCst, |old| {
            self.word(BLOCKS, at + 8).store(old & FIRST, SeqCst);
            Some((old + GIVEN + ONE) & !FIRST | (at / 16))
        });
    }

    /// Has a page be in another frame, with what the last one has once nobody can store there any more.
    fn move_page(&mut self, page: usize, random: &mut Random) {
        let old = self.frames[page];
        let gone = match random.below(3) {
            0 => 0,
            _ => entry(page, old) | READ_ONLY,
        };
        put(page, gone);
        match random.below(3) {
            0 => maintain!("tlbi vmalle1is"),
            1 => maintain!("tlbi vaae1is", va(page) >> 12),
            _ => maintain!("tlbi vale1is", va(page) >> 12),
        }
        for at in (0..PAGE).step_by(8) {
            word_at(self.spare + at).store(word_at(old + at).load(Relaxed), Relaxed);
        }
        if page == 0 {
            maintain!("ic ialluis");
        }
        if gone != 0 {
            // An entry that is nobody's comes in between.
            put(page, 0);
            maintain!("tlbi vaae1is", va(page) >> 12);
        }
        self.frames[page] = self.spare;
        self.spare = old;
        if random.below(2) == 0 {
            put(page, entry(page, self.frames[page]));
            settle();
        }
    }
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    SEED.store(now() | 1, SeqCst);
    say!("# seed {:x}", SEED.load(SeqCst));
    let mut random = Random(SEED.load(SeqCst));
    ROOT.store(Tables::new(Granule::K16).root, SeqCst);
    gic::start();
    join();
    SYSTEM.with(|system| {
        system.spare = fresh(1);
        system.frames = from_fn(|_| fresh(1));
        let begin = &raw const threads_code;
        let words = &raw const threads_code_end as usize / 4 - begin as usize / 4;
        for n in 0..words {
            // SAFETY: the code there.
            let word = unsafe { begin.wrapping_add(n).read() };
            let to = reach::<u32>(system.frames[0] + 4 * n as u64);
            // SAFETY: a frame of ours, which nobody else has yet.
            unsafe { to.write_volatile(word) };
        }
        // Written once, before anybody runs it.
        maintain!("ic ialluis");
        for (page, &frame) in system.frames.iter().enumerate() {
            put(page, entry(page, frame));
        }
        settle();
        system.make_blocks();
        for n in 0..COUNT {
            system.first[n] = begin_of(n, &mut random);
            // Once with interrupts off.
            let mut alone = system.first[n];
            alone.frame.spsr |= MASKED;
            alone.rest.load();
            enter(&mut alone.frame);
            alone.rest.store();
            if alone.frame.class() != SVC || alone.frame.esr & 0xffff != DONE {
                tell("alone", n, &alone.frame);
            }
            system.last[n] = alone;
            system.give_held(n);
            system.threads[n] = system.first[n];
        }
    });
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    let mut runs = COUNT as u64;
    for (kind, what) in ["pages that stay", "pages that move"].iter().enumerate() {
        let counts = [
            &LEFT,
            &OTHERWISE,
            &SPOILT,
            &ASTRAY,
            &INTERRUPTS,
            &SWITCHES,
            &MOVED,
            &LATE,
        ];
        for count in counts {
            count.store(0, SeqCst);
        }
        let all = RUNS * EFFORT.load(SeqCst);
        SYSTEM.with(|system| system.left = all);
        let since = now();
        STEP.fetch_add(1, SeqCst);
        run_all(0, kind);
        while LEFT.load(SeqCst) != CPUS as u64 {
            spin_loop();
        }
        let took = each_took(since, all);
        runs += all;
        let [
            _,
            otherwise,
            spoilt,
            astray,
            interrupts,
            switches,
            moved,
            late,
        ] = counts.map(|count| count.load(SeqCst));
        say!(
            "{what}: {otherwise} threads ended otherwise than alone, {spoilt} blocks spoilt, {astray} exceptions too many"
        );
        let (numbers, blocks) = SYSTEM.with(|system| {
            let number = |at| system.word(NUMBERS, at).load(SeqCst);
            let pair = [number(BY_PAIR), number(BY_PAIR + 8).wrapping_neg()];
            let by = [number(BY_CAS), number(BY_ADD), number(BY_EXCLUSIVES)];
            let all = [by[0], by[1], by[2], pair[0], pair[1]];
            (all, system.blocks())
        });
        let [cas, add, exclusives, first, second] =
            numbers.map(|number| (runs * TURNS).wrapping_sub(number).cast_signed());
        say!(
            "missing: {cas} by cas, {add} by ldadd, {exclusives} by exclusives, {first} and {second} by casp; {blocks} of {FREE} blocks in the list"
        );
        say!(
            "# {all} runs, {interrupts} interrupts, {switches} switches, {moved} pages moved, {took} ns a run, interrupts {} ticks late",
            late / interrupts.max(1)
        );
    }
}

/// The state that a thread begins with.
fn begin_of(n: usize, random: &mut Random) -> Thread {
    let mut any = || {
        random.below(2);
        random.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)
    };
    let mut thread = NONE;
    thread.frame.x = from_fn(|_| any());
    thread.rest.v = from_fn(|_| any());
    // Each of the four ways to round.
    thread.rest.fpcr = (n as u64 % 4) << 22;
    thread.rest.tpidr = any();
    thread.rest.tpidrro = any();
    thread.frame.sp = any() & !15;
    // SAFETY: only takes addresses.
    let others = unsafe { (&raw const threads_others).offset_from(&raw const threads_code) };
    thread.frame.elr = LOW + if n % 2 == 0 { 0 } else { 4 * others as u64 };
    thread.frame.x[24] = any() | 1;
    thread.frame.x[25] = COOKIE;
    thread.frame.x[26] = TURNS;
    thread.frame.x[27] = va(OWN + n);
    thread.frame.x[28] = va(NUMBERS);
    thread
}

fn tell(what: &str, thread: usize, frame: &Frame) {
    let Frame {
        elr, esr, far, x, ..
    } = frame;
    say!(
        "thread {thread}: {what}: esr {esr:08x}, elr {elr:x}, far {far:x}, turns left {}",
        x[26]
    );
}

/// This vCPU's timer interrupts it, and EL0 may use the vector registers.
fn join() {
    gic::join();
    gic::mark(gic::ENABLE, VIRTUAL);
    set!("cpacr_el1", 3 << 20);
    use_low(ROOT.load(SeqCst));
}

pub(crate) fn other(cpu: usize) -> ! {
    join();
    for kind in 0..2 {
        while STEP.load(SeqCst) != 1 + kind as u64 {
            spin_loop();
        }
        run_all(cpu, kind);
    }
    cpu_off()
}

fn set_timer(ticks: usize) {
    set!("cntv_cval_el0", now() + ticks as u64);
    set!("cntv_ctl_el0", 1);
}

fn run_all(cpu: usize, kind: usize) {
    let mut random = Random(
        SEED.load(SeqCst)
            .rotate_left((7 * (cpu + CPUS * kind)) as u32)
            | 1,
    );
    // Up to 50 us.
    let slice = (read!("cntfrq_el0") / 20_000) as usize;
    loop {
        let next = SYSTEM.with(|system| {
            let first = random.below(COUNT);
            let mut all = (0..COUNT).map(|n| (first + n) % COUNT);
            let next = all.find(|&n| !system.threads[n].is_running && has_work(system, n))?;
            system.threads[next].is_running = true;
            Some((next, system.threads[next]))
        });
        let Some((number, mut its)) = next else {
            if SYSTEM.with(|system| system.left == 0 && (0..COUNT).all(|n| !has_work(system, n))) {
                break;
            }
            spin_loop();
            continue;
        };
        SWITCHES.fetch_add(1, SeqCst);
        its.rest.load();
        set_timer(1 + random.below(slice));
        let is_over = loop {
            enter(&mut its.frame);
            let frame = &its.frame;
            if frame.vector == IRQ {
                let interrupt = acknowledge();
                LATE.fetch_add(now() - read!("cntv_cval_el0"), SeqCst);
                set_timer(1 + random.below(slice));
                end(interrupt);
                INTERRUPTS.fetch_add(1, SeqCst);
                if kind == 1 && random.below(4) == 0 {
                    SYSTEM.with(|system| system.move_page(random.below(PAGES), &mut random));
                    MOVED.fetch_add(1, SeqCst);
                }
                if random.below(3) != 0 {
                    break false;
                }
            } else if !(kind == 1 && has_missed(frame)) {
                break true;
            }
        };
        its.rest.store();
        SYSTEM.with(|system| {
            if is_over {
                over(system, number, &its);
                its = system.first[number];
            }
            its.is_running = false;
            system.threads[number] = its;
        });
    }
    set!("cntv_ctl_el0", 2);
    LEFT.fetch_add(1, SeqCst);
}

/// Whether a thread is in the middle of a run, or may begin one.
fn has_work(system: &mut System, number: usize) -> bool {
    let is_new = system.threads[number].frame.vector == 0;
    if !is_new || system.threads[number].is_running {
        return true;
    }
    if system.left == 0 {
        return false;
    }
    system.left -= 1;
    // Any vector says that it has begun.
    system.threads[number].frame.vector = IRQ;
    true
}

/// A thread's run has ended: compares.
fn over(system: &System, number: usize, its: &Thread) {
    let (frame, last) = (&its.frame, &system.last[number]);
    match (frame.class(), frame.esr & 0xffff) {
        (SVC, DONE) => {
            let is_same = frame.x == last.frame.x
                && frame.sp == last.frame.sp
                && frame.elr == last.frame.elr
                && frame.spsr >> 28 == last.frame.spsr >> 28
                && its.rest == last.rest;
            if !is_same && OTHERWISE.fetch_add(1, SeqCst) < 4 {
                for n in (0..31).filter(|&n| frame.x[n] != last.frame.x[n]) {
                    say!(
                        "thread {number}: x{n} {:x} and not {:x}",
                        frame.x[n],
                        last.frame.x[n]
                    );
                }
                for n in (0..64).filter(|&n| its.rest.v[n] != last.rest.v[n]) {
                    let (v, half) = (n / 2, n % 2);
                    let (is, not) = (its.rest.v[n], last.rest.v[n]);
                    say!("thread {number}: v{v}.d[{half}] {is:x} and not {not:x}");
                }
                say!(
                    "thread {number}: sp {:x}, {:x}; spsr {:x}, {:x}; fpcr {:x}, fpsr {:x}, {:x}",
                    frame.sp,
                    last.frame.sp,
                    frame.spsr,
                    last.frame.spsr,
                    its.rest.fpcr,
                    its.rest.fpsr,
                    last.rest.fpsr
                );
            }
        }
        (SVC, _) => {
            if SPOILT.fetch_add(1, SeqCst) < 4 {
                tell("a block was not as it was left", number, frame);
            }
        }
        _ => {
            if ASTRAY.fetch_add(1, SeqCst) < 4 {
                tell("an exception too many", number, frame);
            }
        }
    }
    system.give_held(number);
}

/// A fault at a page that is about to move or has moved: it is there again.
fn has_missed(frame: &Frame) -> bool {
    let page = (frame.far.wrapping_sub(LOW) / PAGE) as usize;
    // A translation fault, or one of rights, at the last level.
    let is_missing = matches!(frame.class(), FETCH_EL0 | DATA_EL0)
        && matches!(frame.esr & 0x3f, 0x07 | 0x0f)
        && page < PAGES;
    if is_missing {
        SYSTEM.with(|system| {
            put(page, entry(page, system.frames[page]));
            settle();
        });
    }
    is_missing
}
