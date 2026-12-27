//! A program that writes code as it runs, as the engines of web pages do: small functions, one behind the other in a page that it
//! may write to and run, which it goes on to run others of, and branches that it turns to another place in functions that have
//! run. It tells the CPU by `ic ivau` for each line, and `dsb`s, as macOS's libraries do; no `dc`, as CTR_EL0.IDC says that none is needed. The kernel
//! has no part in it.
//!
//! What the first call of a function costs alone is a part of its own, with nothing written since long before: the rest is what the
//! writing costs. And the older functions of the page are called behind each new one, as nothing may happen to them.
use core::arch::global_asm;
use core::ops::Range;

use crate::cases::common::{DATA, Line, PAGE, Program, frame_of, together, write};
use crate::cases::{Samples, now};
use crate::cpu::{DONE as ENDS, SVC, enter, user};
use crate::mmu::{Granule, climb, fresh, reach, use_low};
use crate::psci::cpu_off;

const CPUS: u64 = 4;
/// Words of a function, and its bytes.
const WORDS: usize = 24;
const LEN: u64 = 4 * WORDS as u64;
/// Functions at the begin of each page, which are run all the time.
const OLD: u64 = 16;
/// Those behind them, which are new, and how many of them make a sample.
const NEW: u64 = 128;
const AT_ONCE: u64 = 16;
/// Pages in a part.
const PAGES: u64 = 24;
/// Patches in a sample.
const PATCHES: u64 = 64;

/// The code that writes, where all may run it, and what it writes.
const WRITER: u64 = 0x10_0000_0000;
const WRITTEN: u64 = 0x10_4000_0000;

static ROOT: Line = Line::new();
static READY: Line = Line::new();
static DONE: Line = Line::new();
/// Where the code is that the others run.
static READER: Line = Line::new();

global_asm!(
    // x0: where the first new function goes. x1: how many. x2: the words of one. x3: its number, which goes into the
    // code. x4: how many old ones to call behind each. x5: not 0 if the functions are there already. x7: the first old one. Gives the
    // sum of what the new ones give, in x6.
    ".globl jit_writer",
    "jit_writer:",
    "mov x6, #0",
    "1:",
    "cbnz x5, 4f",
    "mov x9, #0",
    "2:",
    "ldr x10, [x2, x9]",
    "str x10, [x0, x9]",
    "add x9, x9, #8",
    "cmp x9, #{len}",
    "b.ne 2b",
    // movz w9, #low; movk w9, #high, lsl #16
    "mov w10, #0x52800000",
    "mov w11, #9",
    "orr w10, w10, w11",
    "bfi w10, w3, #5, #16",
    "str w10, [x0]",
    "mov w10, #0x72a00000",
    "orr w10, w10, w11",
    "lsr w12, w3, #16",
    "bfi w10, w12, #5, #16",
    "str w10, [x0, #4]",
    "dsb ish",
    "and x9, x0, #~63",
    "add x10, x0, #{len}",
    "3:",
    "ic ivau, x9",
    "add x9, x9, #64",
    "cmp x9, x10",
    "b.lo 3b",
    "dsb ish",
    "isb",
    "4:",
    "blr x0",
    "mov x13, x4",
    "mov x14, x7",
    "mov x15, x6",
    "cbz x13, 6f",
    "5:",
    "blr x14",
    "add x14, x14, #{len}",
    "subs x13, x13, #1",
    "b.ne 5b",
    "6:",
    "mov x6, x15",
    "add x0, x0, #{len}",
    "add x3, x3, #1",
    "subs x1, x1, #1",
    "b.ne 1b",
    "svc #0xfff",
    ".globl jit_writer_end",
    "jit_writer_end:",
    // x0: a branch in a function that begins at x7. x1: how often to turn it. x3: how many words behind it the first
    // place is where it goes, and of how many words each is. x2: how many places, a power of two.
    ".globl jit_patcher",
    "jit_patcher:",
    "mov x6, #0",
    "mov x8, #0",
    "1:",
    "add x8, x8, #1",
    "sub x9, x2, #1",
    "and x9, x9, x8",
    "madd w9, w9, w3, w3",
    "mov w10, #0x14000000",
    "orr w10, w10, w9",
    "str w10, [x0]",
    "dsb ish",
    "ic ivau, x0",
    "dsb ish",
    "isb",
    "blr x7",
    "subs x1, x1, #1",
    "b.ne 1b",
    "svc #0xfff",
    ".globl jit_patcher_end",
    "jit_patcher_end:",
    // The other vCPUs: calls the 16 functions from the address on that x1 has, until there is none, and counts in x2's word.
    ".globl jit_reader",
    "jit_reader:",
    "mov x12, x1",
    "mov x8, x2",
    "1:",
    "ldr x14, [x12]",
    "cbz x14, 3f",
    "mov x13, #{old}",
    "2:",
    "blr x14",
    "add x14, x14, #{len}",
    "subs x13, x13, #1",
    "b.ne 2b",
    "ldr x10, [x8]",
    "add x10, x10, #1",
    "str x10, [x8]",
    "b 1b",
    "3:",
    "svc #0xfff",
    ".globl jit_reader_end",
    "jit_reader_end:",
    // One of those that are written. The first two words are its own.
    ".globl jit_function",
    "jit_function:",
    "mov w9, #0",
    "movk w9, #0, lsl #16",
    "add x6, x6, x9",
    "eor x10, x9, x9, lsl #7",
    "add x11, x10, #33",
    "lsr x16, x11, #3",
    "add x16, x16, x10",
    "and x17, x16, #0xff",
    "cmp x17, x9",
    "csel x17, x17, x16, lo",
    "madd x10, x11, x16, x17",
    "tbz x10, #63, 1f",
    "neg x10, x10",
    "1:",
    "eor x11, x10, x11, lsr #5",
    "add x16, x11, x17, lsl #2",
    "sub x17, x16, #12",
    "orr x10, x17, #1",
    "cbz x10, 2f",
    "lsl x11, x10, #2",
    "eor x16, x11, x17",
    "add x17, x16, x10",
    "2:",
    "and x10, x17, #0xffff",
    "nop",
    "ret",
    ".globl jit_function_end",
    "jit_function_end:",
    len = const LEN,
    old = const OLD,
);
unsafe extern "C" {
    static jit_writer: [u32; 0];
    static jit_writer_end: [u32; 0];
    static jit_patcher: [u32; 0];
    static jit_patcher_end: [u32; 0];
    static jit_reader: [u32; 0];
    static jit_reader_end: [u32; 0];
    static jit_function: [u32; 0];
    static jit_function_end: [u32; 0];
}

/// The words between two places.
fn words(from: *const [u32; 0], to: *const [u32; 0]) -> &'static [u32] {
    let len = (to as usize - from as usize) / 4;
    // SAFETY: both are ends of one piece of code above, which nobody writes to.
    unsafe { core::slice::from_raw_parts(from.cast(), len) }
}

/// Where the program has the word that says which page the others run, and one for each of them that it counts in.
const PLACE: u64 = DATA;
const COUNTS: u64 = DATA + 1024;
/// The words of a function, to copy.
const TEMPLATE: u64 = DATA + 2048;

struct Case {
    program: Program,
    data: u64,
    /// The memory for all pages of code, and the next one.
    memory: u64,
    page: u64,
    patcher: u64,
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    // EL0's own `ic`.
    set!("sctlr_el1", read!("sctlr_el1") | 1 << 26);
    let writer = words(&raw const jit_writer, &raw const jit_writer_end);
    let patcher = words(&raw const jit_patcher, &raw const jit_patcher_end);
    let reader = words(&raw const jit_reader, &raw const jit_reader_end);
    let function = words(&raw const jit_function, &raw const jit_function_end);
    assert!(function.len() == WORDS, "a function of {}", function.len());
    let program = Program::new(1);
    let (patcher_at, reader_at) = (1024, 2048);
    let code = frame_of(0, writer);
    write(code + patcher_at, patcher);
    write(code + reader_at, reader);
    program.code(WRITER, code);
    let data = fresh(1);
    write(data + TEMPLATE - DATA, function);
    program.data(DATA, data);
    let mut case = Case {
        program,
        data,
        memory: fresh(256),
        page: 0,
        patcher: WRITER + patcher_at,
    };
    program.go_first();
    case.all(
        [
            "17 old functions of a page called",
            "a function's first call, nothing written",
            "a function written and called",
            "a function written and called, and 16 old ones",
            "a branch turned and called",
        ],
        None,
    );
    ROOT.set(program.root());
    READER.set(WRITER + reader_at);
    together(CPUS);
    READY.wait_for(|ready| ready == CPUS - 1);
    case.all(
        [
            "17 old functions of a page called, others at it",
            "a function's first call, nothing written, others at it",
            "a function written and called, others at it",
            "a function written and called, and 16 old ones, others at it",
            "a branch turned and called, others at it",
        ],
        Some("what the others need for 16 old ones meanwhile"),
    );
    case.others_run(None);
    DONE.wait_for(|done| done == CPUS - 1);
}

impl Case {
    fn all(&mut self, names: [&'static str; 5], beside: Option<&'static str>) {
        let [old, first, new, both, turned] = names;
        let page = self.page();
        self.others_run(Some(page));
        self.old(page);
        let mut samples = Samples::begin(old);
        while !samples.is_full() {
            let since = now();
            (0..8).for_each(|_| self.old(page));
            samples.add(now() - since, 8 * AT_ONCE);
        }
        samples.tell();
        self.part(first, 0, true, None);
        self.part(new, 0, false, beside);
        self.part(both, OLD, false, None);
        self.turn(turned);
    }

    /// Fills pages with new functions, or calls those that were there before anybody ran any of the page.
    fn part(
        &mut self,
        name: &'static str,
        old: u64,
        are_there: bool,
        beside: Option<&'static str>,
    ) {
        let mut samples = None;
        let mut others = beside.map(Samples::beside);
        for n in 0..=PAGES {
            let page = self.page();
            if are_there {
                self.fill(page, OLD..OLD + NEW);
            }
            self.others_run(Some(page));
            // They run already.
            self.old(page);
            // One page before, for the code that does it.
            if n == 1 {
                samples = Some(Samples::begin(name));
            } else if let Some(samples) = &samples {
                samples.leave_out();
            }
            for first in (OLD..OLD + NEW).step_by(AT_ONCE as usize) {
                let (before, since) = (self.counted(), now());
                self.write(page, first, old, are_there);
                let took = now() - since;
                let rounds = self.counted() - before;
                if let Some(samples) = &mut samples {
                    samples.add(took, AT_ONCE);
                    if let Some(others) = others.as_mut().filter(|_| rounds != 0) {
                        others.add(took * (CPUS - 1), rounds);
                    }
                }
            }
        }
        if let Some(samples) = samples {
            samples.tell();
        }
        if let Some(others) = others {
            others.tell();
        }
    }

    /// Turns a branch between 16 functions of a page, again and again.
    fn turn(&mut self, name: &'static str) {
        let page = self.page();
        self.fill(page, OLD..OLD + NEW);
        self.others_run(Some(page));
        self.old(page);
        // It is the first word of the first new one, and goes to those behind that.
        let at = WRITTEN + page * PAGE + OLD * LEN;
        let turn = || {
            let mut frame = user(self.patcher, at, PATCHES);
            (frame.x[2], frame.x[3], frame.x[7]) = (16, WORDS as u64, at);
            let since = now();
            enter(&mut frame);
            let took = now() - since;
            let each = (1..=16).map(|slot| number(page, OLD + slot)).sum::<u64>();
            assert!(
                frame.class() == SVC
                    && frame.esr & 0xffff == ENDS
                    && frame.x[6] == PATCHES / 16 * each,
                "a branch went where it had led before"
            );
            took
        };
        turn();
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            samples.add(turn(), PATCHES);
        }
        samples.tell();
    }

    /// The next page, with old functions, which nobody has run.
    fn page(&mut self) -> u64 {
        let page = self.page;
        self.page += 1;
        self.program
            .both(WRITTEN + page * PAGE, self.memory + page * PAGE);
        self.fill(page, 0..OLD);
        page
    }

    /// Has EL1 write functions, before anybody runs any of the page.
    fn fill(&self, page: u64, which: Range<u64>) {
        let template = self.data + TEMPLATE - DATA;
        // SAFETY: the case's own memory, which nobody writes to.
        let words = unsafe { core::slice::from_raw_parts(reach::<u32>(template), WORDS) };
        for slot in which {
            let (at, number) = (self.memory + page * PAGE + slot * LEN, number(page, slot));
            write(at, words);
            let half = |shift: u32| (number >> shift & 0xffff) as u32;
            write(
                at,
                &[0x5280_0009 | half(0) << 5, 0x72a0_0009 | half(16) << 5],
            );
        }
        maintain!("ic ialluis");
    }

    /// Runs the old ones: each once as if it were new, and all behind each.
    fn old(&self, page: u64) {
        self.write(page, 0, OLD, true);
    }

    /// Has EL0 write 16 functions and call them, and as many `old` ones behind each.
    fn write(&self, page: u64, first: u64, old: u64, are_there: bool) {
        let start = WRITTEN + page * PAGE;
        let mut frame = user(WRITER, start + first * LEN, AT_ONCE);
        (frame.x[2], frame.x[3]) = (TEMPLATE, number(page, first));
        (frame.x[4], frame.x[5], frame.x[7]) = (old, u64::from(are_there), start);
        enter(&mut frame);
        let sum = (first..first + AT_ONCE)
            .map(|slot| number(page, slot))
            .sum::<u64>();
        assert!(
            frame.class() == SVC && frame.esr & 0xffff == ENDS && frame.x[6] == sum,
            "what was there before ran, or something else"
        );
    }

    /// Which page the others run from now on.
    fn others_run(&self, page: Option<u64>) {
        let at = page.map_or(0, |page| WRITTEN + page * PAGE);
        // SAFETY: the word that they read, which is no compiled code's.
        unsafe { reach::<u64>(self.data + PLACE - DATA).write_volatile(at) };
    }

    /// How often all of them together have run the old functions.
    fn counted(&self) -> u64 {
        let of = |cpu: u64| {
            let at = reach::<u64>(self.data + COUNTS - DATA + 128 * cpu);
            // SAFETY: a word that only EL0 writes.
            unsafe { at.read_volatile() }
        };
        (1..CPUS).map(of).sum()
    }
}

/// What the function in this place of a page gives, which no other one does.
fn number(page: u64, slot: u64) -> u64 {
    page * 1000 + slot + 1
}

pub(crate) fn other() -> ! {
    use_low(ROOT.get());
    let mut frame = user(READER.get(), 0, PLACE);
    frame.x[2] = COUNTS + 128 * crate::start::number() as u64;
    READY.add(1);
    enter(&mut frame);
    assert!(
        frame.class() == SVC && frame.esr & 0xffff == ENDS,
        "another one ended elsewhere"
    );
    DONE.add(1);
    cpu_off()
}
