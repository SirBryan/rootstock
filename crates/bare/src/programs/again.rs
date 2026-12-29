//! Accesses that fault, are mended by the kernel and tried again, as most of a kernel's exceptions are: what the way
//! back does to everything that is not the access. Each case is done many times over, as a machine may do the first
//! times by other means than the later ones.
//!
//! **Choices.** Where nothing comes between, a store-exclusive may fail as well, so one success is enough. SPSR_EL1.SS
//! is left out: what it does without a debugger is up to nobody. BTYPE is masked, as in `exceptions`.
use core::arch::{asm, global_asm};
use core::cell::Cell;
use core::fmt::Display;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::{each_took, now};
use crate::cpu::{Frame, enter, hook, step_over, user};
use crate::gic::{self, ENABLE, VIRTUAL, acknowledge, end, mark, send, set_priority, waiting};
use crate::mmu::{
    Granule, MEMORY, NOT_GLOBAL, READ_ONLY, Tables, USER, climb, fresh, reach, use_low,
};
use crate::psci::{cpu_off, start};

const CODE: u64 = 0x20_0000_0000;
const DATA: u64 = 0x10_0000_0000;
/// What is mapped all the time.
const STAYS: u64 = 0x18_0000_0000;
const ROUNDS: usize = 32;
/// How often a timer is set for one round, until it comes in the middle of a run.
const TRIES: usize = 20;
/// `movz x2, #77`
const MOVZ: u32 = 0xd280_09a2;
/// `mov x2, #2`
const TWO: u32 = 0xd280_0042;
/// The same for what is timed.
const TIMES: u64 = 20_000;
/// An SGI.
const SENT: u64 = 5;
const NZCV: u64 = 0xf << 28;
/// SPSR_EL1 without BTYPE.
const SAVED: u64 = !(3 << 10);

// EL0's code. Each piece ends with a call to EL1.
global_asm!(
    ".balign 64",
    "again_code:",
    ".macro piece name",
    ".global \\name",
    "\\name:",
    ".endm",
    "piece again_load",
    "ldr x2, [x0]",
    "svc #0xfff",
    "piece again_store",
    "str x2, [x0]",
    "svc #0xfff",
    ".macro compared name, op",
    "piece \\name",
    "\\op x9, x9, x10",
    "ldr x2, [x0]",
    "cset x3, mi",
    "cset x4, eq",
    "cset x5, hs",
    "cset x6, vs",
    "svc #0xfff",
    ".endm",
    "compared again_subs, subs",
    "compared again_adds, adds",
    "compared again_ands, ands",
    "piece again_pair",
    "ldxr x5, [x1]",
    "ldr x2, [x0]",
    "add x5, x5, #1",
    "stxr w6, x5, [x1]",
    "svc #0xfff",
    "piece again_run",
    "1:",
    ".rept 64",
    "adds x2, x2, x3",
    "adc x3, x3, x2",
    "eor x2, x2, x3, ror #7",
    "subs x3, x3, x2, lsl #1",
    "cinc x2, x2, hi",
    ".endr",
    "sub x9, x9, #1",
    "cbnz x9, 1b",
    "svc #0xfff",
    // The same with what is in vector registers, some of it for a moment only, and the bits that floating point leaves.
    ".arch_extension fp",
    ".arch_extension simd",
    "piece again_floats",
    "1:",
    ".rept 32",
    "fadd v0.2d, v0.2d, v1.2d",
    "fmul v2.2d, v2.2d, v3.2d",
    "add v4.4s, v4.4s, v5.4s",
    "eor v6.16b, v6.16b, v4.16b",
    "zip1 v7.2d, v0.2d, v2.2d",
    "umov x10, v7.d[1]",
    "eor x2, x2, x10, ror #5",
    "cmeq v20.16b, v6.16b, v4.16b",
    "uminv b21, v20.16b",
    "umov w10, v21.b[0]",
    "add x3, x3, x10",
    "fcmp d0, d2",
    "cinc x3, x3, gt",
    "ext v8.16b, v8.16b, v6.16b, #3",
    "fcvtzs x10, d0",
    "add x2, x2, x10",
    ".endr",
    "sub x9, x9, #1",
    "cbnz x9, 1b",
    "svc #0xfff",
    // With those that a translator may have in memory, but for a loop that needs them.
    "piece again_rare",
    "1:",
    ".rept 32",
    "add v13.4s, v13.4s, v14.4s",
    "eor v15.16b, v15.16b, v13.16b",
    "add v14.4s, v14.4s, v15.4s",
    "add v13.2d, v13.2d, v15.2d",
    ".endr",
    "umov x10, v14.d[1]",
    "eor x2, x2, x10, ror #5",
    "sub x9, x9, #1",
    "cbnz x9, 1b",
    "svc #0xfff",
    "piece again_ones",
    "1:",
    ".rept 64",
    "fadd d2, d0, d1",
    ".endr",
    "sub x9, x9, #1",
    "cbnz x9, 1b",
    "svc #0xfff",
    ".arch_extension nosimd",
    ".arch_extension nofp",
    "piece again_apart",
    "ldxr x5, [x1]",
    "1:",
    ".rept 64",
    "add x2, x2, x3",
    ".endr",
    "sub x9, x9, #1",
    "cbnz x9, 1b",
    "stxr w6, x5, [x1]",
    "svc #0xfff",
    ".arch_extension lse",
    "piece again_atomics",
    "str xzr, [x1]",
    "mov x10, #1",
    "1:",
    ".rept 64",
    "ldadd x10, x2, [x1]",
    "add x3, x3, x2",
    ".endr",
    "sub x9, x9, #1",
    "cbnz x9, 1b",
    "svc #0xfff",
    // The other space has another number here.
    "piece again_number",
    "1:",
    ".rept 64",
    "mov x2, #1",
    ".endr",
    "sub x9, x9, #1",
    "cbnz x9, 1b",
    "svc #0xfff",
    "again_end:",
);
// Vectors for a fault of EL1's: they load from the program's page in x1 first of all, and go on at x4. x5 counts the
// faults: PAN makes one of that load, too.
global_asm!(
    ".balign 2048",
    "again_vectors:",
    ".space 0x200",
    "add x5, x5, #1",
    "cmp x5, #1",
    "b.ne 1f",
    "ldr x6, [x1]",
    "1:",
    "msr elr_el1, x4",
    "mov x6, #0x3c5",
    "msr spsr_el1, x6",
    "eret",
    ".space 0x600 - 0x20",
);
unsafe extern "C" {
    static again_code: u32;
    static again_end: u32;
    static again_load: u32;
    static again_store: u32;
    static again_subs: u32;
    static again_adds: u32;
    static again_ands: u32;
    static again_pair: u32;
    static again_run: u32;
    static again_floats: u32;
    static again_rare: u32;
    static again_ones: u32;
    static again_apart: u32;
    static again_atomics: u32;
    static again_number: u32;
}

/// Where a piece is for EL0.
macro_rules! piece {
    ($name:ident) => {
        CODE + (&raw const $name as u64 - &raw const again_code as u64)
    };
}

/// The first word of the code in this frame.
fn first_word(frame: u64) -> u32 {
    // SAFETY: a page of ours.
    unsafe { reach::<u32>(frame).read_volatile() }
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

pub(crate) fn run_with_another() -> ! {
    climb(Granule::K16, both)
}

/// What the other vCPU is to do, and with what. It is [`Task::Nothing`] again when that is done.
static TASK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[derive(Clone, Copy)]
enum Task {
    Nothing,
    /// Writes a word of code, and tells everybody.
    Word,
    /// Writes the entry of [`CODE`], and tells everybody.
    Entry,
    End,
}

/// The other vCPU, which only does what [`ask`] has it do.
pub(crate) fn other() -> ! {
    let [task, at, value] = &TASK;
    loop {
        let (now, at, value) = (task.load(SeqCst), at.load(SeqCst), value.load(SeqCst));
        if now == Task::Word as u64 {
            write_word(at as *mut u32, value as u32);
        } else if now == Task::Entry as u64 {
            write_entry(at as *mut u64, value);
        } else if now == Task::End as u64 {
            cpu_off();
        }
        if now == Task::Nothing as u64 {
            spin_loop();
        } else {
            task.store(Task::Nothing as u64, SeqCst);
        }
    }
}

/// Has the other vCPU do that, and waits until it is done, but not for its end.
fn ask(what: Task, at: u64, value: u64) {
    let [task, its_at, its_value] = &TASK;
    its_at.store(at, SeqCst);
    its_value.store(value, SeqCst);
    task.store(what as u64, SeqCst);
    while !matches!(what, Task::End) && task.load(SeqCst) != Task::Nothing as u64 {
        spin_loop();
    }
}

fn write_word(at: *mut u32, word: u32) {
    // SAFETY: a page of ours, that no program runs in now.
    unsafe { at.write_volatile(word) };
    // SAFETY: the line of that word, by either address.
    unsafe { asm!("dc cvau, {}", "dsb ish", "ic ialluis", "dsb ish", "isb", in(reg) at) };
}

fn write_entry(at: *mut u64, entry: u64) {
    // SAFETY: the entry for `CODE`, which nobody but EL0 uses.
    unsafe { at.write_volatile(entry) };
    maintain!("tlbi vaae1is", CODE >> 12);
}

/// Two address spaces: the first has nothing at [`DATA`] when a case begins.
struct Bench {
    tables: [Tables; 2],
    /// What is mapped at `DATA`, by turns, with 0x1000 and 0x2000 in the first words and one more in each that follows.
    frames: [u64; 2],
    /// The first space's page of code, and the other's.
    codes: [u64; 2],
}

const BITS: u64 = MEMORY | USER | NOT_GLOBAL;

impl Bench {
    /// The first space is in use then.
    fn new() -> Bench {
        let spaces = [Tables::new(Granule::K16), Tables::new(Granule::K16)];
        let frames = [fresh(1), fresh(1)];
        let (code, other_code, stays) = (fresh(1), fresh(1), fresh(1));
        let words = (&raw const again_end as usize - &raw const again_code as usize) / 4;
        for word in 0..words {
            // SAFETY: inside the pieces above.
            let bits = unsafe { (&raw const again_code).wrapping_add(word).read() };
            for page in [code, other_code] {
                // SAFETY: a page of ours, which is larger than all of them.
                unsafe { reach::<u32>(page).wrapping_add(word).write_volatile(bits) };
            }
        }
        // In the second space the first piece is this.
        // SAFETY: as above.
        unsafe { reach::<u32>(other_code).write_volatile(MOVZ) };
        for word in 0..64 {
            let at = reach::<u32>(other_code + piece!(again_number) - CODE).wrapping_add(word);
            // SAFETY: inside that piece.
            unsafe { at.write_volatile(TWO) };
        }
        for (frame, value) in frames.into_iter().zip([0x1000, 0x2000]) {
            for word in 0..2048 {
                // SAFETY: a page of ours of 16 KiB.
                unsafe {
                    reach::<u64>(frame)
                        .wrapping_add(word)
                        .write_volatile(value + word as u64)
                };
            }
        }
        for (space, code) in spaces.iter().zip([code, other_code]) {
            space.map(CODE, 3, code, BITS | READ_ONLY);
            space.map(STAYS, 3, stays, BITS);
        }
        use_low(spaces[0].root);
        maintain!("ic ialluis");
        Bench {
            tables: spaces,
            frames,
            codes: [code, other_code],
        }
    }
}

/// Another vCPU changes the code while this one is at EL1.
extern "C" fn both() {
    let bench = Bench::new();
    start(1);
    bench.code_by_then(true);
    ask(Task::End, 0, 0);
}

extern "C" fn main() {
    let bench = Bench::new();
    gic::start();
    gic::join();
    mark(ENABLE, SENT);
    set_priority(SENT, 0x40);
    mark(ENABLE, VIRTUAL);
    set_priority(VIRTUAL, 0x40);
    bench.mended();
    bench.interrupted();
    bench.anywhere();
    bench.floats();
    bench.code_by_then(false);
    bench.el1_by_then();
    bench.states();
    bench.flags();
    bench.exclusive();
    bench.spaces();
    bench.by_el1();
    // As kernels have it: an exception sets PAN, and nothing of a program's is in reach while EL1 changes its tables.
    const SPAN: u64 = 1 << 23;
    say!("with PAN set at EL1:");
    set!("sctlr_el1", read!("sctlr_el1") & !SPAN);
    bench.spaces();
    bench.by_el1();
    bench.behind_a_switch();
    bench.rights_behind_a_switch();
    bench.times();
}

/// What a case came to, in each round.
fn rounds<const N: usize>(what: impl Display, mut case: impl FnMut(usize) -> [u64; N]) {
    let mut last: Option<([u64; N], usize)> = None;
    for round in 0..ROUNDS {
        let came = case(round);
        last = match last {
            Some((before, times)) if before == came => Some((before, times + 1)),
            before => {
                if let Some((before, times)) = before {
                    say!("{what}: {before:x?} {times} times, then");
                }
                Some((came, 1))
            }
        };
    }
    if let Some((came, times)) = last {
        say!("{what}: {came:x?} {times} times");
    }
}

type Vectors = [[u64; 2]; 32];

global_asm!(
    ".arch_extension fp",
    ".arch_extension simd",
    ".irp op, ldr, str",
    ".global again_vectors_\\op",
    "again_vectors_\\op:",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "\\op q\\n, [x0, #(\\n * 16)]",
    ".endr",
    "ret",
    ".endr",
    ".arch_extension nosimd",
    ".arch_extension nofp",
);
unsafe extern "C" {
    /// Loads this vCPU's vector registers, which no compiled code has anything in.
    fn again_vectors_ldr(from: *const Vectors);
    fn again_vectors_str(to: *mut Vectors);
}

fn load(from: &Vectors) {
    // SAFETY: it is as long as all of them.
    unsafe { again_vectors_ldr(from) };
}

fn store(to: &mut Vectors) {
    // SAFETY: as above.
    unsafe { again_vectors_str(to) };
}

/// Takes the timer's interrupt, and notes that.
fn timed(_: &mut Frame) {
    let interrupt = acknowledge();
    set!("cntv_ctl_el0", 2);
    end(interrupt);
    SEEN.store(interrupt, SeqCst);
}

/// Notes why an access was refused, and goes on behind it.
fn refused(frame: &mut Frame) {
    SEEN.store(frame.esr, SeqCst);
    step_over(frame);
}

/// Has the vCPU use a space, with this ASID.
fn go(tables: &Tables, asid: u64) {
    set!("ttbr0_el1", tables.root | asid << 48);
}

/// EL0 at a piece of code, with the address of what it loads or stores.
fn at(piece: u64) -> Frame {
    let mut frame = user(piece, DATA + 8, STAYS);
    frame.x[2] = 7;
    frame
}

impl Bench {
    /// Nothing is at [`DATA`] from now on.
    fn take_away(&self) {
        let [first, _] = &self.tables;
        first.set(DATA, 3, 0);
        maintain!("tlbi vaae1is", DATA >> 12);
    }

    fn put(&self, round: usize, bits: u64) {
        let [first, _] = &self.tables;
        first.map(DATA, 3, self.frames[round % 2], BITS | bits);
    }

    /// Runs a piece until its access finds nothing.
    fn faults(&self, piece: u64) -> Frame {
        self.take_away();
        let mut frame = at(piece);
        enter(&mut frame);
        frame
    }

    /// What is mapped is there at the second try, and what is not is refused again.
    fn mended(&self) {
        rounds("a load", |round| {
            let mut frame = self.faults(piece!(again_load));
            let (esr, elr) = (frame.esr, frame.elr - piece!(again_load));
            self.put(round, 0);
            enter(&mut frame);
            [esr, elr, frame.esr, self.value(round, &frame)]
        });
        rounds("a store", |round| {
            let mut frame = self.faults(piece!(again_store));
            let esr = frame.esr;
            self.put(round, 0);
            let value = frame.x[2];
            enter(&mut frame);
            // SAFETY: a page of ours.
            let word = unsafe { reach::<u64>(self.frames[round % 2]).add(1) };
            // SAFETY: as above.
            let stored = unsafe { word.read_volatile() } == value;
            // SAFETY: as above.
            unsafe { word.write_volatile([0x1001, 0x2001][round % 2]) };
            [esr, frame.esr, u64::from(stored)]
        });
        rounds("a store to what may only be read then", |round| {
            let mut frame = self.faults(piece!(again_store));
            let esr = frame.esr;
            self.put(round, READ_ONLY);
            enter(&mut frame);
            [esr, frame.esr, frame.elr - piece!(again_store), frame.far]
        });
        rounds("a load with nothing done about it", |_| {
            let mut frame = self.faults(piece!(again_load));
            let first = [frame.esr, frame.far];
            enter(&mut frame);
            [first[0], first[1], frame.esr, frame.far]
        });
        rounds("a load of another address then", |round| {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            frame.x[0] += 8;
            enter(&mut frame);
            [frame.esr, self.value(round, &frame)]
        });
    }

    /// How long the ways between EL0 and EL1 take, with those of this program's handler.
    fn times(&self) {
        self.put(0, 0);
        let took = |frame: &mut Frame| {
            let start = *frame;
            let since = now();
            for _ in 0..TIMES {
                *frame = start;
                enter(frame);
            }
            each_took(since, TIMES)
        };
        let call = took(&mut at(piece!(again_load) + 4));
        self.take_away();
        let fault = took(&mut at(piece!(again_load)));
        let since = now();
        for round in 0..TIMES as usize {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            enter(&mut frame);
        }
        let mended = each_took(since, TIMES);
        say!(
            "# to EL0 and back: {call} ns by svc, {fault} by a fault; {mended} for a page taken away, missed and mapped"
        );
    }

    fn value(&self, round: usize, frame: &Frame) -> u64 {
        frame.x[2].wrapping_sub([0x1000, 0x2000][round % 2])
    }

    /// An interrupt that came while EL1 was at work is taken before the access is tried again, if the state to go back
    /// to lets it in.
    fn interrupted(&self) {
        const MASKS: u64 = 3 << 6;
        let sent = || {
            send(SENT, 1);
            while waiting() == (0, 0) {
                spin_loop();
            }
        };
        rounds("an interrupt waits", |round| {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            sent();
            enter(&mut frame);
            let first = [frame.vector, frame.elr - piece!(again_load), frame.x[2]];
            end(acknowledge());
            enter(&mut frame);
            [first[0], first[1], first[2], self.value(round, &frame)]
        });
        rounds("an interrupt waits, and is kept out", |round| {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            sent();
            frame.spsr |= MASKS;
            enter(&mut frame);
            let interrupt = acknowledge();
            end(interrupt);
            [frame.vector, self.value(round, &frame), interrupt]
        });
        rounds("an interrupt waits that is not urgent", |round| {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            sent();
            set!("s3_0_c4_c6_0", 0x20);
            enter(&mut frame);
            let first = [frame.vector, self.value(round, &frame)];
            set!("s3_0_c4_c6_0", 0xff);
            let interrupt = acknowledge();
            end(interrupt);
            [first[0], first[1], interrupt]
        });
        rounds("the timer comes meanwhile", |round| {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            set!("cntv_cval_el0", read!("cntvct_el0") + 100);
            set!("cntv_ctl_el0", 1);
            while waiting() == (0, 0) {
                spin_loop();
            }
            enter(&mut frame);
            let first = [frame.vector, frame.elr - piece!(again_load), frame.x[2]];
            let interrupt = acknowledge();
            set!("cntv_ctl_el0", 2);
            end(interrupt);
            enter(&mut frame);
            [first[0], first[1], interrupt, self.value(round, &frame)]
        });
    }

    /// The timer comes somewhere in a long run, at another place each time, and the program goes on there: at once, or after
    /// the same place in another program, or with registers that EL1 has changed.
    fn anywhere(&self) {
        const RUN: u64 = 200;
        let [first, second] = &self.tables;
        let run = |x: [u64; 2]| {
            let mut frame = at(piece!(again_run));
            [frame.x[2], frame.x[3]] = x;
            frame.x[9] = RUN;
            frame
        };
        // The vector of a call from EL0.
        let ends = |frame: &mut Frame| {
            enter(frame);
            [frame.x[2], frame.x[3]]
        };
        let calls = {
            let mut frame = run([1, 2]);
            enter(&mut frame);
            frame.vector
        };
        let mut came = 0;
        for (what, elsewhere, other) in [
            ("the timer in a program", false, false),
            ("and another at the same place", true, false),
            ("and other registers", false, true),
        ] {
            rounds(what, |round| {
                let mut tries = 0;
                let mut frame = loop {
                    let mut frame = run([1, 2]);
                    set!("cntv_tval_el0", 1 + (round + tries) as u64 * 37 % 200);
                    set!("cntv_ctl_el0", 1);
                    enter(&mut frame);
                    while waiting() == (0, 0) && frame.vector != calls {
                        spin_loop();
                    }
                    set!("cntv_ctl_el0", 2);
                    if frame.vector != calls {
                        break frame;
                    }
                    // It was late, and there is nothing to go back to. On a busy host or under another hypervisor it may be as late as a run
                    // is long. Then the next one may come in time.
                    if waiting() != (0, 0) {
                        end(acknowledge());
                    }
                    tries += 1;
                    if tries == TRIES {
                        return [frame.x[2], frame.x[3], 1];
                    }
                };
                came += 1;
                end(acknowledge());
                let mut same = true;
                if elsewhere || other {
                    let mut there = frame;
                    [there.x[2], there.x[3]] = [3, 4 + round as u64];
                    there.spsr ^= NZCV;
                    let mut twice = there;
                    if elsewhere {
                        go(second, 2);
                    }
                    let one = ends(&mut there);
                    go(first, 1);
                    // All registers are others here, and so is the way there.
                    same = one == ends(&mut twice);
                }
                let [a, b] = ends(&mut frame);
                [a, b, same.into()]
            });
        }
        say!("the timer came in the middle: {}", came > ROUNDS);
        hook(Some(timed));
        rounds("the timer in a run of el1's", |round| {
            SEEN.store(0, SeqCst);
            set!("cntv_tval_el0", 1 + round as u64 * 37 % 200);
            set!("cntv_ctl_el0", 1);
            let [mut a, mut b] = [1_u64, 2];
            // SAFETY: the handler keeps all registers, and the code changes these alone.
            unsafe {
                asm!("msr daifclr, #3", "1:", ".rept 64", "adds {a}, {a}, {b}", "adc {b}, {b}, {a}", "eor {a}, {a}, {b}, ror #7",
                    "subs {b}, {b}, {a}, lsl #1", "cinc {a}, {a}, hi", ".endr", "sub {n}, {n}, #1", "cbnz {n}, 1b",
                    a = inout(reg) a, b = inout(reg) b, n = inout(reg) RUN => _)
            };
            while SEEN.load(SeqCst) == 0 {
                spin_loop();
            }
            // SAFETY: as it was before.
            unsafe { asm!("msr daifset, #3") };
            [a, b]
        });
        hook(None);
    }

    /// What the program goes back to is other code by then: the words have changed, or the address leads to another page, or to
    /// none for a while.
    fn code_by_then(&self, by_other: bool) {
        let [code, other] = self.codes;
        let [first, _] = &self.tables;
        let load = reach::<u32>(code);
        let before = first_word(code);
        let write = |word: u32| {
            if by_other {
                ask(Task::Word, load as u64, word.into())
            } else {
                write_word(load, word)
            }
        };
        rounds("other words by then", |round| {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            write(MOVZ);
            enter(&mut frame);
            let changed = [frame.esr, frame.x[2]];
            write(before);
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            // There and back is no change.
            write(MOVZ);
            write(before);
            enter(&mut frame);
            [changed[0], changed[1], frame.esr, self.value(round, &frame)]
        });
        let map = |frame: u64| {
            let place = first.place(CODE, 3);
            for entry in [0, frame | BITS | READ_ONLY | 2] {
                if by_other {
                    ask(Task::Entry, place as u64, entry)
                } else {
                    write_entry(place, entry)
                }
            }
        };
        rounds("another page by then", |round| {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            map(other);
            enter(&mut frame);
            let changed = [frame.esr, frame.x[2]];
            map(code);
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            map(other);
            map(code);
            enter(&mut frame);
            [changed[0], changed[1], frame.esr, self.value(round, &frame)]
        });
        rounds("no page by then", |round| {
            let mut frame = self.faults(piece!(again_load));
            self.put(round, 0);
            first.set(CODE, 3, 0);
            maintain!("tlbi vaae1is", CODE >> 12);
            enter(&mut frame);
            let missed = [frame.esr, frame.far - CODE, frame.x[2]];
            first.map(CODE, 3, code, BITS | READ_ONLY);
            enter(&mut frame);
            [
                missed[0],
                missed[1],
                missed[2],
                frame.esr,
                self.value(round, &frame),
            ]
        });
    }

    /// EL1 has changed something else of what the program goes back to, at the very place where the timer came: whether it may
    /// use floating point, how that rounds, PSTATE.IL, or PAN for a run of EL1's own. And what an exclusive load began is over.
    fn el1_by_then(&self) {
        const IL: u64 = 1 << 20;
        const PAN: u64 = 1 << 22;
        const TIMES: u64 = 1000;
        /// A bit that no syndrome has here.
        const PANNED: u64 = 1 << 32;
        let calls = {
            let mut frame = at(piece!(again_apart));
            frame.x[9] = 1;
            enter(&mut frame);
            frame.vector
        };
        // A run that the timer has come in, with some of it left. Where it takes a machine long to set the timer, as one inside another
        // one, that is due before the run begins. So it is set by so many ticks later, which grow and fall by what the last runs saw.
        let later = Cell::new(0);
        let microsecond = read!("cntfrq_el0") / 1_000_000;
        let stopped = |piece: u64, float: [u64; 2]| {
            let (mut step, mut behind) = (0, 0);
            loop {
                step += 1;
                assert!(
                    step < 100_000,
                    "the timer came in no run, but behind {behind} and ahead of all others"
                );
                let mut vectors: Vectors = [[0; 2]; 32];
                [vectors[0][0], vectors[1][0]] = float;
                load(&vectors);
                let mut frame = at(piece);
                frame.x[9] = TIMES;
                set!("cntv_tval_el0", 1 + step * 37 % 200 + later.get());
                set!("cntv_ctl_el0", 1);
                enter(&mut frame);
                while waiting() == (0, 0) && frame.vector != calls {
                    spin_loop();
                }
                set!("cntv_ctl_el0", 2);
                if waiting() != (0, 0) {
                    end(acknowledge());
                }
                // Neither ahead of its first instruction nor in the last time through its loop.
                if frame.vector != calls && frame.elr > piece && frame.x[9] > 1 {
                    return frame;
                }
                // By unlike steps, or it might go over the run each time.
                if frame.vector == calls {
                    behind += 1;
                    later.set(later.get().saturating_sub(microsecond));
                } else {
                    later.set(later.get() + microsecond * 3 / 8);
                }
            }
        };
        // Another run as it is by then, and only then the one that was stopped: a machine is used to the change by that time.
        let first_another = |round: usize| {
            if round % 2 != 0 {
                let mut frame = at(piece!(again_apart));
                frame.x[9] = 1;
                enter(&mut frame);
            }
        };
        let sum = || {
            let mut vectors: Vectors = [[0; 2]; 32];
            store(&mut vectors);
            vectors[2][0]
        };
        set!("cpacr_el1", 3 << 20);
        rounds("floating point taken away by then", |round| {
            let mut frame = stopped(piece!(again_ones), [2.0_f64.to_bits(), 1.0_f64.to_bits()]);
            let place = frame.elr;
            set!("cpacr_el1", 0);
            first_another(round);
            enter(&mut frame);
            // The place may be one of the two between the additions.
            let refused = [
                frame.esr,
                u64::from(frame.elr - place <= 8 || frame.elr == piece!(again_ones)),
            ];
            set!("cpacr_el1", 3 << 20);
            enter(&mut frame);
            [refused[0], refused[1], frame.esr, sum()]
        });
        const FLUSH: u64 = 1 << 24;
        const ONE_NAN: u64 = 1 << 25;
        const UP: u64 = 1 << 22;
        let small = [5, 0];
        let nan = [0x7ff8_0000_0000_1234, 0];
        let bit = [1.0_f64.to_bits(), 1];
        for (what, float, before, then) in [
            ("small numbers are zero by then", small, 0, FLUSH),
            ("small numbers are something by then", small, FLUSH, 0),
            ("there is one nan by then", nan, 0, ONE_NAN),
            ("there are many nans by then", nan, ONE_NAN, 0),
            ("numbers are rounded up by then", bit, 0, UP),
            ("numbers are rounded to the nearest by then", bit, UP, 0),
        ] {
            rounds(what, |round| {
                set!("s3_3_c4_c4_0", before);
                // FPSR has told of a denormal operand and of an inexact result before: a machine may be slower until then.
                set!("s3_3_c4_c4_1", 0x90);
                let mut frame = stopped(piece!(again_ones), float);
                set!("s3_3_c4_c4_0", then);
                first_another(round);
                enter(&mut frame);
                set!("s3_3_c4_c4_0", 0);
                [frame.esr, sum()]
            });
        }
        rounds("an illegal state by then", |_| {
            let mut frame = stopped(piece!(again_apart), [0; 2]);
            let place = frame.elr;
            frame.spsr |= IL;
            enter(&mut frame);
            let refused = [frame.esr, frame.elr - place, frame.spsr & IL];
            frame.spsr &= !IL;
            enter(&mut frame);
            [refused[0], refused[1], refused[2], frame.esr]
        });
        rounds("the timer between ldxr and stxr", |_| {
            let mut frame = stopped(piece!(again_apart), [0; 2]);
            enter(&mut frame);
            [frame.esr, frame.x[6]]
        });
        rounds("the timer among atomic additions", |_| {
            let mut frame = stopped(piece!(again_atomics), [0; 2]);
            enter(&mut frame);
            [frame.esr, frame.x[2], frame.x[3]]
        });
        let [first, second] = &self.tables;
        rounds("another program by then, with other code", |_| {
            let mut frame = stopped(piece!(again_number), [0; 2]);
            let mut there = frame;
            go(second, 2);
            enter(&mut there);
            let two = there.x[2];
            // Now it stops there, and the first goes on.
            let mut there = stopped(piece!(again_number), [0; 2]);
            go(first, 1);
            enter(&mut frame);
            let mut here = there;
            enter(&mut here);
            go(second, 2);
            enter(&mut there);
            go(first, 1);
            [two, frame.x[2], here.x[2], there.x[2]]
        });
        set!("cpacr_el1", 0);
        self.put(0, 0);
        hook(Some(shut));
        rounds("pan by then", |_| {
            SEEN.store(0, SeqCst);
            set!("cntv_tval_el0", 100);
            set!("cntv_ctl_el0", 1);
            // SAFETY: a page of ours is there, and the handler keeps all registers.
            unsafe {
                asm!(
                    "msr daifclr, #3",
                    "1:",
                    ".rept 16",
                    "ldr {value}, [{at}]",
                    ".endr",
                    "ldr {value}, [{seen}]",
                    "tbz {value}, #32, 1b",
                    "msr daifset, #3",
                    value = out(reg) _, at = in(reg) DATA + 8, seen = in(reg) SEEN.as_ptr(),
                )
            };
            [SEEN.load(SeqCst) & !PANNED]
        });
        hook(None);

        /// Has the timer's interrupt end with PAN, and the fault that comes of that without.
        fn shut(frame: &mut Frame) {
            if frame.vector & 0x80 == 0 {
                SEEN.store(frame.esr | PANNED, SeqCst);
                frame.spsr &= !PAN;
            } else {
                let interrupt = acknowledge();
                set!("cntv_ctl_el0", 2);
                end(interrupt);
                frame.spsr |= PAN;
            }
        }
    }

    /// The same for vector registers, each of which has something that nobody else has: a handler uses them all, or another
    /// program does at the same place, and they are what they were when the program goes on.
    fn floats(&self) {
        const TIMES: usize = 256;
        let [first, second] = &self.tables;
        for (which, piece, times) in [
            ("vector registers", piece!(again_floats), 400),
            (
                "vector registers that are seldom in use",
                piece!(again_rare),
                2000,
            ),
        ] {
            // FPSR has a name only where the assembler knows floating point.
            set!("cpacr_el1", 3 << 20);
            let start = |seed: u64| {
                let mut vectors: Vectors = core::array::from_fn(|n| {
                    [0, 1].map(|half| (n as u64 * 2 + half + seed) * 0x0123_4567_89ab_cdef)
                });
                let numbers = [1.5, 2.25, 3.0, 1.000_000_1].map(|number: f64| number.to_bits());
                for (vector, number) in vectors.iter_mut().zip(numbers) {
                    *vector = [number + seed, number + (seed << 3)];
                }
                let mut frame = at(piece);
                [frame.x[2], frame.x[3], frame.x[9]] = [seed, 0, times];
                (frame, vectors)
            };
            // All that a program has at its end, or where an interrupt stops it.
            let runs = |frame: &mut Frame, vectors: &mut Vectors| {
                load(vectors);
                enter(frame);
                store(vectors);
            };
            let digest = |frame: &Frame, vectors: &Vectors| {
                let all = vectors.as_flattened().iter().chain(&frame.x[2..4]);
                all.fold(0_u64, |sum, value| {
                    (sum.rotate_left(7) ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15)
                })
            };
            let (mut frame, mut vectors) = start(0);
            set!("s3_3_c4_c4_1", 0);
            runs(&mut frame, &mut vectors);
            let (calls, alone) = (frame.vector, digest(&frame, &vectors));
            let noted = read!("s3_3_c4_c4_1");
            say!("{which}, a run alone: {alone:#x}, fpsr {noted:#x}");
            let (mut came, mut right) = (0, [0; 2]);
            for round in 0..TIMES {
                let mut tries = 0;
                // The timer may be late, as in `anywhere`.
                let (mut frame, mut vectors, fpsr) = loop {
                    let (mut frame, mut vectors) = start(0);
                    set!("s3_3_c4_c4_1", 0);
                    set!("cntv_tval_el0", 1 + (round + tries) as u64 * 37 % 200);
                    set!("cntv_ctl_el0", 1);
                    runs(&mut frame, &mut vectors);
                    let fpsr = read!("s3_3_c4_c4_1");
                    while waiting() == (0, 0) && frame.vector != calls {
                        spin_loop();
                    }
                    set!("cntv_ctl_el0", 2);
                    if waiting() != (0, 0) {
                        end(acknowledge());
                    }
                    tries += 1;
                    if frame.vector != calls || tries == TRIES {
                        break (frame, vectors, fpsr);
                    }
                };
                if frame.vector != calls {
                    came += 1;
                    let other = round % 2;
                    let (_, mut others) = start(5);
                    let mut there = Frame {
                        x: core::array::from_fn(|n| n as u64),
                        ..frame
                    };
                    [there.x[2], there.x[3], there.x[9]] = [77, 78, 1 + frame.x[9] / 2];
                    if other == 1 {
                        let (mut twice, mut again) = (there, others);
                        go(second, 2);
                        runs(&mut there, &mut others);
                        go(first, 1);
                        runs(&mut twice, &mut again);
                        assert!(
                            digest(&there, &others) == digest(&twice, &again),
                            "two programs differ"
                        );
                    }
                    // Nothing of the program's is in the CPU now.
                    load(&others);
                    set!("s3_3_c4_c4_1", fpsr);
                    runs(&mut frame, &mut vectors);
                }
                right[round % 2] +=
                    u32::from(digest(&frame, &vectors) == alone && read!("s3_3_c4_c4_1") == noted);
            }
            say!(
                "and interrupted: {right:?} times the same, in the middle: {}",
                came > TIMES / 2
            );
            set!("cpacr_el1", 0);
        }
    }

    /// PSTATE goes into SPSR_EL1 and comes back from it, also when EL1 has changed it there.
    fn states(&self) {
        const PAN: u64 = 1 << 22;
        const DIT: u64 = 1 << 24;
        const SSBS: u64 = 1 << 12;
        const DEBUG: u64 = 1 << 9;
        const ABORTS: u64 = 1 << 8;
        const FIQ: u64 = 1 << 6;
        for (before, then) in [
            (0, NZCV),
            (NZCV, 0),
            (0x5 << 28, 0xa << 28),
            (DEBUG, DEBUG),
            (0, DEBUG | ABORTS | FIQ),
            (DEBUG | ABORTS | FIQ, 0),
            (PAN | DIT, PAN | DIT),
            (0, PAN | DIT | SSBS),
            (PAN | DIT | SSBS, 0),
        ] {
            let mut came = [0; 3];
            let mut same = 0;
            for round in 0..ROUNDS {
                self.take_away();
                let mut frame = at(piece!(again_load));
                frame.spsr = before;
                enter(&mut frame);
                let saved = frame.spsr & SAVED;
                self.put(round, 0);
                frame.spsr = then;
                enter(&mut frame);
                let now = [saved, frame.spsr & SAVED, self.value(round, &frame)];
                same += u32::from(round == 0 || now == came);
                came = now;
            }
            say!("{before:08x}, then {then:08x}: {came:08x?} {same} times");
        }
    }

    /// The flags of a comparison before the access are in SPSR_EL1, and those of SPSR_EL1 are read behind it.
    fn flags(&self) {
        const MIN: u64 = 1 << 63;
        let values = [(0, 0), (1, 2), (2, 1), (MIN, 1), (MIN, MIN), (!0, 1)];
        for (name, piece) in [
            ("subs", piece!(again_subs)),
            ("adds", piece!(again_adds)),
            ("ands", piece!(again_ands)),
        ] {
            for (a, b) in values {
                rounds(name, |round| {
                    self.take_away();
                    let mut frame = at(piece);
                    (frame.x[9], frame.x[10]) = (a, b);
                    enter(&mut frame);
                    let saved = frame.spsr & NZCV;
                    self.put(round, 0);
                    // Every other time EL1 has others for it.
                    if round % 4 > 1 {
                        frame.spsr ^= NZCV;
                    }
                    enter(&mut frame);
                    let [n, z, c, v] = [3, 4, 5, 6].map(|at| frame.x[at]);
                    let read = n << 31 | z << 30 | c << 29 | v << 28;
                    let other = if round % 4 > 1 { NZCV } else { 0 };
                    [frame.x[9], saved, read ^ other, (frame.spsr & NZCV) ^ other]
                });
            }
        }
    }

    /// An `ERET` ends what an exclusive load began.
    fn exclusive(&self) {
        rounds("a fault between ldxr and stxr", |round| {
            let mut frame = self.faults(piece!(again_pair));
            self.put(round, 0);
            enter(&mut frame);
            [frame.x[6], self.value(round, &frame)]
        });
        let mut done = false;
        for round in 0..ROUNDS {
            self.put(round, 0);
            let mut frame = at(piece!(again_pair));
            enter(&mut frame);
            done |= frame.x[6] == 0;
        }
        say!("without a fault a stxr went through: {done}");
    }

    /// The access is tried in the address space that EL1 leaves.
    fn spaces(&self) {
        let [first, second] = &self.tables;
        maintain!("tlbi vmalle1is");
        second.map(DATA, 3, self.frames[1], BITS);
        let back = || {
            go(first, 1);
            let mut frame = at(piece!(again_load));
            enter(&mut frame);
            frame.esr
        };
        go(first, 1);
        rounds("another space, and other code", |_| {
            let mut frame = self.faults(piece!(again_load));
            let esr = frame.esr;
            go(second, 2);
            enter(&mut frame);
            [esr, frame.x[2], frame.esr, back()]
        });
        rounds("another space, and the same code", |_| {
            let mut frame = self.faults(piece!(again_subs));
            let esr = frame.esr;
            go(second, 2);
            enter(&mut frame);
            [esr, frame.x[2], frame.esr, back()]
        });
        rounds("another space that has nothing there either", |_| {
            second.set(DATA, 3, 0);
            maintain!("tlbi vaae1is", DATA >> 12);
            let mut frame = self.faults(piece!(again_subs));
            let esr = frame.esr;
            go(second, 2);
            enter(&mut frame);
            let again = frame.esr;
            second.map(DATA, 3, self.frames[1], BITS);
            enter(&mut frame);
            [esr, again, frame.x[2], back()]
        });
        // An ASID that has seen the page before with another frame under it, and one that has not.
        rounds("another ASID for the same tables", |round| {
            let asids = [3 + round as u64 * 2, 4 + round as u64 * 2];
            for asid in asids {
                maintain!("tlbi aside1is", asid << 48);
            }
            go(first, asids[0]);
            self.put(0, 0);
            let mut before = at(piece!(again_load));
            enter(&mut before);
            first.set(DATA, 3, 0);
            go(first, asids[1]);
            let mut frame = at(piece!(again_load));
            enter(&mut frame);
            let esr = frame.esr;
            self.put(1, 0);
            enter(&mut frame);
            go(first, 1);
            [before.x[2], esr, frame.esr, frame.x[2]]
        });
        // Pages of EL1 alone, which a program's space may have, too.
        let own = BITS & !USER;
        let load = || {
            let value: u64;
            // SAFETY: a page of ours is there, or the handler maps one.
            unsafe { asm!("ldr {v}, [{at}]", v = out(reg) value, at = inout(reg) DATA + 8 => _) };
            value
        };
        PLACE.store(first.place(DATA, 3) as u64, SeqCst);
        ENTRY.store(self.frames[0] | own | 2, SeqCst);
        SENDS.store(0, SeqCst);
        for (name, there) in [
            ("a page of el1's in one space and another", true),
            ("the same, mapped by the handler", false),
        ] {
            rounds(name, |round| {
                let asids = [40 + round as u64 * 2, 41 + round as u64 * 2];
                for asid in asids {
                    maintain!("tlbi aside1is", asid << 48);
                }
                first.map(DATA, 3, self.frames[0], own);
                second.map(DATA, 3, self.frames[1], own);
                if !there {
                    first.set(DATA, 3, 0);
                }
                hook(Some(mend));
                go(first, asids[0]);
                let one = load();
                go(second, asids[1]);
                let other = load();
                hook(None);
                go(first, 1);
                [one, other]
            });
        }
        second.map(DATA, 3, self.frames[1], BITS);
        go(first, 0);
        maintain!("tlbi vmalle1is");
    }

    /// EL1 goes to another program, and the first thing of that one's that it touches is its memory: with that one's rights,
    /// or its own.
    fn behind_a_switch(&self) {
        const N: u64 = 1 << 31;
        const LEFT: [u64; 5] = [0x11, 0x22, 0x33, 0x44, 0x55];
        let bases = [0x1000, 0x2000];
        for (space, frame) in self.tables.iter().zip(self.frames) {
            space.map(DATA, 3, frame, BITS);
        }
        maintain!("tlbi vmalle1is");
        macro_rules! accesses {
            ($name:literal, $($line:literal)*) => {
                rounds($name, |round| {
                    let to = round % 2;
                    let root = self.tables[to].root | (1 + to as u64) << 48;
                    let (mut value, second, flags): (u64, u64, u64);
                    value = bases[to] + 0xabc;
                    let [mut a, mut b, mut c, mut d, mut e] = LEFT;
                    // SAFETY: a page of ours is there in both spaces, and nothing else of the low half is in use.
                    unsafe {
                        asm!(
                            ".arch_extension pan",
                            "msr pan, #1",
                            "mov {flags}, #1",
                            "cmp {flags}, #2",
                            "msr ttbr0_el1, {root}",
                            "isb",
                            $($line,)*
                            "mrs {flags}, nzcv",
                            "msr pan, #0",
                            root = in(reg) root, flags = out(reg) flags, at = inout(reg) DATA + 8 => _,
                            value = inout(reg) value, second = out(reg) second,
                            inout("x0") a, inout("x1") b, inout("x2") c, inout("x20") d, inout("x21") e,
                        )
                    };
                    // SAFETY: a page of ours.
                    let word = unsafe { reach::<u64>(self.frames[to]).add(2) };
                    // SAFETY: as above.
                    let stored = unsafe { word.read_volatile() } - bases[to];
                    // SAFETY: as above.
                    unsafe { word.write_volatile(bases[to] + 2) };
                    [value.wrapping_sub(bases[to]), second.wrapping_sub(bases[to]), stored, flags ^ N, u64::from([a, b, c, d, e] == LEFT)]
                });
            };
        }
        accesses!("ldtr behind a switch", "ldtr {value}, [{at}]" "ldtr {second}, [{at}, #16]");
        accesses!("sttr behind a switch", "sttr {value}, [{at}, #8]" "ldtr {second}, [{at}]" "ldtr {value}, [{at}, #8]");
        accesses!("with pan off behind a switch", "msr pan, #0" "ldr {value}, [{at}], #8" "ldr {second}, [{at}]");
        // An interrupt still ends a loop behind it.
        hook(Some(timed));
        rounds("ldtr behind a switch, and the timer then", |round| {
            let to = round % 2;
            SEEN.store(0, SeqCst);
            set!("cntv_cval_el0", read!("cntvct_el0") + 1000);
            set!("cntv_ctl_el0", 1);
            let value: u64;
            // SAFETY: as above; the handler keeps all registers.
            unsafe {
                asm!(
                    ".arch_extension pan",
                    "msr pan, #1",
                    "msr daifclr, #3",
                    "msr ttbr0_el1, {root}",
                    "isb",
                    "ldtr {value}, [{at}]",
                    "1:",
                    "ldr {seen}, [{flag}]",
                    "cbz {seen}, 1b",
                    "msr daifset, #3",
                    "msr pan, #0",
                    root = in(reg) self.tables[to].root | (1 + to as u64) << 48, at = in(reg) DATA + 8,
                    value = out(reg) value, seen = out(reg) _, flag = in(reg) SEEN.as_ptr(),
                )
            };
            [value - bases[to], SEEN.load(SeqCst)]
        });
        hook(None);
        let roots = [0, 1].map(|to| self.tables[to].root | (1 + to as u64) << 48);
        let since = now();
        for round in 0..TIMES {
            // SAFETY: as above.
            unsafe {
                asm!(".arch_extension pan", "msr pan, #1", "msr ttbr0_el1, {root}", "isb", "sttr xzr, [{at}]",
                    "msr pan, #0", root = in(reg) roots[round as usize % 2], at = in(reg) DATA + 4096)
            };
        }
        let took = each_took(since, TIMES);
        say!("# {took} ns for a switch and a store with the rights of that program");
        go(&self.tables[0], 0);
    }

    /// The same where the page may be read alone, or is EL1's own, and with PAN on and off. The page has got these rights
    /// before the switch, or gets them between that and the access.
    fn rights_behind_a_switch(&self) {
        let own = BITS & !USER;
        hook(Some(refused));
        macro_rules! access {
            ($what:literal, $($line:literal)*) => {
                for (page, before, bits) in [
                    ("a program's", BITS | READ_ONLY, BITS),
                    ("a program's to read", BITS, BITS | READ_ONLY),
                    ("el1's", BITS, own),
                    ("el1's to read", BITS, own | READ_ONLY),
                ] {
                    for (when, between) in [("before", 0_u64), ("behind", 1)] {
                        rounds(format_args!("{}, a page {page} since {when} the switch", $what), |round| {
                            let to = round % 2;
                            let (space, frame) = (&self.tables[to], self.frames[to]);
                            go(&self.tables[1 - to], 2 - to as u64);
                            let last = frame | bits | 2;
                            space.set(DATA, 3, if between == 1 { frame | before | 2 } else { last });
                            maintain!("tlbi vaae1is", DATA >> 12);
                            SEEN.store(0, SeqCst);
                            let base = [0x1000, 0x2000][to];
                            let mut value = base + 0xabc;
                            // SAFETY: the page is there in both spaces, and the handler steps over what is refused.
                            unsafe {
                                asm!(
                                    ".arch_extension pan",
                                    "msr pan, #1",
                                    "msr ttbr0_el1, {root}",
                                    "isb",
                                    "cbz {between}, 1f",
                                    "str {last}, [{place}]",
                                    "dsb ishst",
                                    "tlbi vaae1is, {page}",
                                    "dsb ish",
                                    "isb",
                                    "1:",
                                    $($line,)*
                                    "msr pan, #0",
                                    root = in(reg) space.root | (1 + to as u64) << 48, between = in(reg) between,
                                    last = in(reg) last, place = in(reg) space.place(DATA, 3), page = in(reg) DATA >> 12,
                                    at = in(reg) DATA + 8, value = inout(reg) value,
                                )
                            };
                            // SAFETY: a page of ours.
                            let word = unsafe { reach::<u64>(frame).add(1) };
                            // SAFETY: as above.
                            let stored = unsafe { word.read_volatile() } - base;
                            // SAFETY: as above.
                            unsafe { word.write_volatile(base + 1) };
                            [value - base, stored, SEEN.load(SeqCst)]
                        });
                    }
                }
            };
        }
        access!("ldtr", "ldtr {value}, [{at}]");
        access!("sttr", "sttr {value}, [{at}]");
        access!("ldr with pan", "ldr {value}, [{at}]");
        access!("str with pan", "str {value}, [{at}]");
        access!("ldr without pan", "msr pan, #0" "ldr {value}, [{at}]");
        access!("str without pan", "msr pan, #0" "str {value}, [{at}]");
        hook(None);
        for (space, frame) in self.tables.iter().zip(self.frames) {
            space.map(DATA, 3, frame, BITS);
        }
        maintain!("tlbi vmalle1is");
        go(&self.tables[0], 0);
    }

    /// EL1's own accesses to a program's memory, on either stack pointer. The handler maps the page.
    fn by_el1(&self) {
        PLACE.store(self.tables[0].place(DATA, 3) as u64, SeqCst);
        for own in [true, false] {
            for interrupt in [false, true] {
                let name = match (own, interrupt) {
                    (true, false) => "at el1",
                    (true, true) => "at el1 with an interrupt",
                    (false, false) => "at el1 with sp_el0",
                    (false, true) => "at el1 with sp_el0 and an interrupt",
                };
                rounds(name, |round| {
                    self.take_away();
                    ENTRY.store(self.frames[round % 2] | BITS | 2, SeqCst);
                    SENDS.store(interrupt.into(), SeqCst);
                    SEEN.store(0, SeqCst);
                    hook(Some(mend));
                    let mut value = 7_u64;
                    // SAFETY: the handler has mapped a page of ours there before the load is done, and keeps all
                    // registers. SP_EL0 is nobody's.
                    unsafe {
                        asm!("mov x9, sp", "msr sp_el0, x9", "cbnz {own}, 1f", "msr spsel, #0", "1:",
                            "msr daifclr, #3", "ldtr {v}, [{at}]", "msr daifset, #3", "msr spsel, #1",
                            v = inout(reg) value, at = inout(reg) DATA + 8 => _, own = in(reg) u64::from(own), out("x9") _)
                    };
                    hook(None);
                    [value - [0x1000, 0x2000][round % 2], SEEN.load(SeqCst)]
                });
            }
        }
        rounds("a program's page, by the vector's first load", |_| {
            self.take_away();
            let faults: u64;
            // The page is one that EL1 has just reached with EL0's rights.
            // SAFETY: the vectors above go on behind the load, and only the registers named here change. Interrupts are masked.
            unsafe {
                asm!("mrs {old}, vbar_el1", "adr {new}, again_vectors", "msr vbar_el1, {new}", "isb",
                    "adr x4, 1f", "mov x5, #0", "ldtr x6, [x1]", "ldtr x6, [x0]", "1:", "msr vbar_el1, {old}", "isb",
                    old = out(reg) _, new = out(reg) _, in("x0") DATA, in("x1") STAYS,
                    out("x4") _, out("x5") faults, out("x6") _)
            };
            [faults]
        });
    }
}

/// For [`mend`]: where the entry is, what it is to be, whether an interrupt comes then, and the vectors so far, the last
/// one lowest.
static PLACE: AtomicU64 = AtomicU64::new(0);
static ENTRY: AtomicU64 = AtomicU64::new(0);
static SENDS: AtomicU64 = AtomicU64::new(0);
static SEEN: AtomicU64 = AtomicU64::new(0);

fn mend(frame: &mut Frame) {
    SEEN.store(SEEN.load(SeqCst) << 12 | frame.vector, SeqCst);
    if frame.vector & 0x80 != 0 {
        end(acknowledge());
        return;
    }
    let place = PLACE.load(SeqCst) as *mut u64;
    // SAFETY: the entry for `DATA`.
    unsafe { place.write_volatile(ENTRY.load(SeqCst)) };
    crate::mmu::settle();
    if SENDS.load(SeqCst) != 0 {
        send(SENT, 1);
        while waiting() == (0, 0) {
            spin_loop();
        }
    }
}
