//! Accesses that fault, are mended by the kernel and tried again, as most of a kernel's exceptions are: what the way
//! back does to everything that is not the access. Each case is done many times over, as a machine may do the first
//! times by other means than the later ones.
//!
//! **Choices.** Where nothing comes between, a store-exclusive may fail as well, so one success is enough. SPSR_EL1.SS
//! is left out: what it does without a debugger is up to nobody. BTYPE is masked, as in `exceptions`.
use core::arch::{asm, global_asm};
use core::fmt::Display;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::{each_took, now};
use crate::cpu::{Frame, enter, hook, step_over, user};
use crate::gic::{self, ENABLE, VIRTUAL, acknowledge, end, mark, send, set_priority, waiting};
use crate::mmu::{
    Granule, MEMORY, NOT_GLOBAL, READ_ONLY, Tables, USER, climb, fresh, reach, use_low,
};

const CODE: u64 = 0x20_0000_0000;
const DATA: u64 = 0x10_0000_0000;
/// What is mapped all the time.
const STAYS: u64 = 0x18_0000_0000;
const ROUNDS: usize = 32;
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
}

/// Where a piece is for EL0.
macro_rules! piece {
    ($name:ident) => {
        CODE + (&raw const $name as u64 - &raw const again_code as u64)
    };
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Two address spaces: the first has nothing at [`DATA`] when a case begins.
struct Bench {
    tables: [Tables; 2],
    /// What is mapped at `DATA`, by turns, with 0x1000 and 0x2000 in the first words and one more in each that follows.
    frames: [u64; 2],
}

const BITS: u64 = MEMORY | USER | NOT_GLOBAL;

extern "C" fn main() {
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
    // In the second space the first piece is `movz x2, #77`.
    // SAFETY: as above.
    unsafe { reach::<u32>(other_code).write_volatile(0xd280_09a2) };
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
    gic::start();
    gic::join();
    mark(ENABLE, SENT);
    set_priority(SENT, 0x40);
    mark(ENABLE, VIRTUAL);
    set_priority(VIRTUAL, 0x40);
    let bench = Bench {
        tables: spaces,
        frames,
    };
    bench.mended();
    bench.interrupted();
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
