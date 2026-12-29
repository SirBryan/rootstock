//! Loads and stores over the end of a page, while pages go and come back somewhere else.
//!
//! Each vCPU runs blocks of code made up as it goes: a loop of up to 40 instructions, most of them accesses of every
//! form that programs copy and unpack with, to a few pages of its own, near their ends. A page may be missing, closed
//! to stores or without its access flag, and the first access finds out. The handler does what a kernel does: it opens
//! the page and goes back to the same instruction. It may take another page away at the same time, and on several vCPUs
//! the first one takes pages from the others whenever it likes. A page that was taken comes back in another frame, and
//! the old one is overwritten.
//!
//! A model in plain code does the same instructions one at a time. At every fault and at the end all registers, the
//! flags and all pages are to be what the model has. Only of the bytes that the faulting instruction stores some may be
//! there already, and some of the registers that it loads may have been loaded, if its address isn't made of them.
//!
//! **Choices.** Flags that are written before anybody reads them may be old at a fault here, as the monitor's are:
//! those are compared by what comes of them. Which of the bytes, and which of two missing pages is named first. What a
//! load of several vector registers has loaded when it faults, as ARM leaves those registers open. An Apple M3 shows
//! the first of a pair loaded now and then, and after LD4 half of what a register is to have, twice. So one may be as
//! before or loaded, and after LD2 to LD4 anything. Of a pair of general registers ARM leaves both open too. The M3 never
//! showed one that had changed, and here each may be as before or loaded. All others are to be as before.
//! No instruction here is one whose result ARM leaves open: none writes its base back and loads it or stores it.
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::fmt;
use core::hint::spin_loop;
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::regions::{Lock, Random};
use crate::cpu::{Frame, SVC, enter, hook};
use crate::mmu::{Granule, MEMORY, READ_ONLY, TABLE, Tables, USER, climb, fresh, reach, use_low};
use crate::programs::EFFORT;
use crate::psci::cpu_off;

const CPUS: usize = 4;
/// Of each vCPU and each kind of block, at each level.
const BLOCKS: u64 = 600;
const PAGES: usize = 4;
const SPARES: usize = 2;
/// Each vCPU has its pages this far behind those of the one before.
const APART: u64 = 1 << 32;
const DATA: u64 = 0x10_0000_0000;
const CODE: u64 = 0x18_0000_0000;
/// Where in its page a block begins; the page's first instruction is [`END_EL0`].
const BLOCK_AT: u64 = 256;
/// The longest body, and what is behind and before it.
const LONGEST: usize = 40;
const WORDS: usize = 4 * LONGEST;
/// More instructions than any block runs.
const STEPS: u32 = 4000;
/// How many pages the handler takes away in one block at most, so that it ends.
const THEFTS: u32 = 12;

const SVC_DONE: u32 = 0xd401_ffe1;
/// `svc #0xffe`, for an end that was already seen at EL1.
const END_EL0: u32 = 0xd401_ffc1;
/// SPSR_EL1.M for EL1 on SP_EL0.
const EL1T: u64 = 4;
const FLAGS: u64 = 0xf << 28;
const ABORT_EL0: u64 = 0x24;
const ABORT_EL1: u64 = 0x25;

const SP: u8 = 31;
/// The registers that have addresses, those that keep them over a turn, the one that counts turns, and the one that is a
/// small number.
const BASES: [u8; 6] = [0, 1, 2, 16, 29, SP];
const KEEPERS: [u8; 6] = [13, 21, 22, 23, 24, 25];
const TURNS: u8 = 19;
/// It counts those of a loop in the loop.
const INNER: u8 = 20;
/// Where a call says that it came from.
const LINK: u8 = 30;
const INDEX: u8 = 27;
/// All others, and at the end [`LINK`] and ZR.
const VALUES: [u8; 17] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 15, 17, 26, 28, LINK, 31,
];

/// Of the vector registers.
type Vectors = [u128; 32];

global_asm!(
    ".arch_extension fp",
    ".arch_extension simd",
    ".global straddle_load",
    "straddle_load:",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "ldr q\\n, [x0, #(\\n * 16)]",
    ".endr",
    "ret",
    ".global straddle_store",
    "straddle_store:",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "str q\\n, [x0, #(\\n * 16)]",
    ".endr",
    "ret",
    ".arch_extension nosimd",
    ".arch_extension nofp",
);
unsafe extern "C" {
    /// Loads this vCPU's vector registers, which no compiled code has anything in.
    fn straddle_load(from: *const Vectors);
    fn straddle_store(to: *mut Vectors);
}

// ---------------------------------------------------------------------------------------------- instructions

/// How the bytes of an access lie in its registers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// One register after the other: a register, or a pair.
    Plain,
    /// The same, by LD1 and ST1.
    Row,
    /// LD2 to LD4: elements of so many bytes in turn.
    Turns(usize),
    /// One element of each: its place in the register.
    Lane(usize),
}

#[derive(Clone, Copy)]
struct Access {
    load: bool,
    vector: bool,
    /// Bytes for each register.
    bytes: usize,
    layout: Layout,
    regs: [u8; 4],
    count: usize,
    /// The bits that a signed value is extended to, or 0.
    signed: u32,
    base: u8,
    /// Added to the base for the access.
    before: i64,
    /// [`INDEX`] is added too: shifted by so much, and as a signed or unsigned word or as it is.
    index: Option<(u32, Extended)>,
    /// Added to the base afterwards.
    behind: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Extended {
    No,
    Unsigned,
    Signed,
}

#[derive(Clone, Copy)]
enum Op {
    Access(Access),
    /// `rd = rn + value`, of SP where a number is 31.
    Move(u8, u8, i64),
    /// ADDS and SUBS of a small number.
    Count(u8, u8, u64, bool),
    Add(u8, u8, u8),
    Xor(u8, u8, u8),
    /// ADC, which reads a flag.
    Carry(u8, u8, u8),
    VectorXor(u8, u8, u8),
    /// Of two halves of 64 bits.
    VectorAdd(u8, u8, u8),
    /// `umov` of the lower one to a general register.
    Lower(u8, u8),
    /// `movz`.
    Set(u8, u64),
    /// `b.ne`, back by so many instructions.
    Back(usize),
    /// `cbnz`, the same way, which leaves the flags alone.
    Again(u8, usize),
    /// `tbnz` of a bit of [`TURNS`], on by so many.
    Skip(usize),
    /// `bl`, and `ret`.
    Call(usize),
    Return,
    End,
}

/// The registers, as the model has them.
#[derive(Clone, Copy)]
struct State {
    /// The last is SP.
    x: [u64; 32],
    v: Vectors,
    flags: u64,
    /// The next instruction, and the address of the first.
    at: usize,
    code: u64,
}

const NOTHING: State = State {
    x: [0; 32],
    v: [0; 32],
    flags: 0,
    at: 0,
    code: 0,
};

impl State {
    /// The value of a register, of which 31 is ZR.
    fn get(&self, register: u8) -> u64 {
        if register == SP {
            0
        } else {
            self.x[usize::from(register)]
        }
    }

    fn set(&mut self, register: u8, value: u64) {
        if register != SP {
            self.x[usize::from(register)] = value;
        }
    }
}

impl Access {
    fn element(&self) -> usize {
        match self.layout {
            Layout::Plain | Layout::Row => self.bytes,
            Layout::Turns(bytes) => bytes,
            Layout::Lane(_) => self.bytes,
        }
    }

    fn len(&self) -> usize {
        self.count * self.bytes
    }

    /// The register that a byte of the access is in, and where there.
    fn place(&self, byte: usize) -> (u8, usize) {
        let (element, count) = (self.element(), self.count);
        let (nth, within) = (byte / element, byte % element);
        match self.layout {
            Layout::Plain | Layout::Row => (self.regs[nth], within),
            Layout::Turns(_) => (self.regs[nth % count], nth / count * element + within),
            Layout::Lane(lane) => (self.regs[nth], lane * element + within),
        }
    }

    fn va(&self, state: &State) -> u64 {
        let index = self.index.map_or(0, |(shift, extended)| {
            let index = state.x[usize::from(INDEX)];
            let index = match extended {
                Extended::No => index,
                Extended::Unsigned => u64::from(index as u32),
                Extended::Signed => i64::from(index as i32) as u64,
            };
            index << shift
        });
        state.x[usize::from(self.base)]
            .wrapping_add_signed(self.before)
            .wrapping_add(index)
    }

    /// The bytes that it stores.
    fn stored(&self, state: &State) -> [u8; 64] {
        let mut bytes = [0; 64];
        for (n, byte) in bytes[..self.len()].iter_mut().enumerate() {
            let (register, at) = self.place(n);
            let value = if self.vector {
                state.v[usize::from(register)]
            } else {
                state.get(register).into()
            };
            *byte = (value >> (8 * at)) as u8;
        }
        bytes
    }

    fn load(&self, state: &mut State, bytes: &[u8; 64]) {
        let mut values = [0_u128; 4];
        let which = |register| self.regs.iter().position(|r| *r == register).unwrap_or(0);
        if let (true, Layout::Lane(_)) = (self.vector, self.layout) {
            for (value, register) in values.iter_mut().zip(self.regs) {
                *value = state.v[usize::from(register)];
            }
        }
        for (n, byte) in bytes[..self.len()].iter().enumerate() {
            let (register, at) = self.place(n);
            let value = &mut values[which(register)];
            *value = *value & !(0xff << (8 * at)) | u128::from(*byte) << (8 * at);
        }
        for (register, value) in self.regs.into_iter().zip(values).take(self.count) {
            if self.vector {
                state.v[usize::from(register)] = value;
                continue;
            }
            let unused = 64 - 8 * self.bytes as u32;
            let value = value as u64;
            let extended = ((value << unused) as i64 >> unused) as u64;
            state.set(
                register,
                match self.signed {
                    0 => value,
                    32 => extended & 0xffff_ffff,
                    _ => extended,
                },
            );
        }
    }
}

/// Does the instruction that is next.
fn step(state: &mut State, ops: &[Op], memory: &mut Memory) {
    let flags = |result: u64, carry: bool, over: bool| {
        (result >> 63) << 31
            | u64::from(result == 0) << 30
            | u64::from(carry) << 29
            | u64::from(over) << 28
    };
    let op = ops[state.at];
    state.at += 1;
    match op {
        Op::Access(access) => {
            let va = access.va(state);
            if access.load {
                let mut bytes = [0; 64];
                memory.read(va, &mut bytes[..access.len()]);
                access.load(state, &bytes);
            } else {
                let bytes = access.stored(state);
                memory.write(va, &bytes[..access.len()]);
            }
            if let Some(by) = access.behind {
                let base = &mut state.x[usize::from(access.base)];
                *base = base.wrapping_add_signed(by);
            }
        }
        Op::Move(d, n, by) => {
            state.x[usize::from(d)] = state.x[usize::from(n)].wrapping_add_signed(by);
        }
        Op::Count(d, n, by, down) => {
            let from = state.x[usize::from(n)];
            let ((result, borrows), (_, over)) = if down {
                (
                    from.overflowing_sub(by),
                    (from as i64).overflowing_sub(by as i64),
                )
            } else {
                (
                    from.overflowing_add(by),
                    (from as i64).overflowing_add(by as i64),
                )
            };
            state.set(d, result);
            state.flags = flags(result, borrows != down, over);
        }
        Op::Add(d, n, m) => state.set(d, state.get(n).wrapping_add(state.get(m))),
        Op::Xor(d, n, m) => state.set(d, state.get(n) ^ state.get(m)),
        Op::Carry(d, n, m) => {
            let sum = state.get(n).wrapping_add(state.get(m));
            state.set(d, sum.wrapping_add(state.flags >> 29 & 1));
        }
        Op::VectorXor(d, n, m) => {
            state.v[usize::from(d)] = state.v[usize::from(n)] ^ state.v[usize::from(m)];
        }
        Op::VectorAdd(d, n, m) => {
            const LOW: u128 = u64::MAX as u128;
            let [n, m] = [n, m].map(|n| state.v[usize::from(n)]);
            let low = n.wrapping_add(m) & LOW;
            state.v[usize::from(d)] = (n & !LOW).wrapping_add(m & !LOW) | low;
        }
        Op::Lower(d, n) => state.set(d, state.v[usize::from(n)] as u64),
        Op::Set(d, value) => state.set(d, value),
        Op::Again(register, by) => {
            if state.get(register) != 0 {
                state.at -= by + 1;
            }
        }
        Op::Skip(by) => {
            if state.x[usize::from(TURNS)] >> 1 & 1 != 0 {
                state.at += by - 1;
            }
        }
        Op::Call(by) => {
            state.set(LINK, state.code + 4 * state.at as u64);
            state.at += by - 1;
        }
        Op::Return => state.at = ((state.get(LINK) - state.code) / 4) as usize,
        Op::Back(by) => {
            if state.flags >> 30 & 1 == 0 {
                state.at -= by + 1;
            }
        }
        Op::End => state.at -= 1,
    }
}

/// The model's pages, one after the other.
struct Memory {
    from: u64,
    at: u64,
    len: u64,
}

impl Memory {
    fn has(&self, va: u64, len: usize) -> bool {
        va >= self.from && va + len as u64 <= self.from + self.len
    }

    fn byte(&self, va: u64) -> *mut u8 {
        assert!(self.has(va, 1), "{va:#x} is outside of the pages");
        reach(self.at + va - self.from)
    }

    fn read(&self, va: u64, to: &mut [u8]) {
        for (va, to) in (va..).zip(to) {
            // SAFETY: a byte of the model's own pages.
            *to = unsafe { self.byte(va).read() };
        }
    }

    fn write(&mut self, va: u64, from: &[u8]) {
        for (va, from) in (va..).zip(from) {
            // SAFETY: a byte of the model's own pages.
            unsafe { self.byte(va).write(*from) };
        }
    }
}

// ---------------------------------------------------------------------------------------------- words

fn encoded(op: &Op) -> u32 {
    let three = |word: u32, d: u8, n: u8, m: u8| {
        let [d, n, m] = [d, n, m].map(u32::from);
        word | m << 16 | n << 5 | d
    };
    match *op {
        Op::Access(access) => encoded_access(&access),
        Op::Move(d, n, by) => {
            let word = if by < 0 { 0xd100_0000 } else { 0x9100_0000 };
            three(word, d, n, 0) | (by.unsigned_abs() as u32) << 10
        }
        Op::Count(d, n, by, down) => {
            let word = if down { 0xf100_0000 } else { 0xb100_0000 };
            three(word, d, n, 0) | (by as u32) << 10
        }
        Op::Add(d, n, m) => three(0x8b00_0000, d, n, m),
        Op::Xor(d, n, m) => three(0xca00_0000, d, n, m),
        Op::Carry(d, n, m) => three(0x9a00_0000, d, n, m),
        Op::VectorXor(d, n, m) => three(0x6e20_1c00, d, n, m),
        Op::Back(by) => 0x5400_0001 | (by as u32).wrapping_neg() << 5 & 0xff_ffe0,
        Op::VectorAdd(d, n, m) => three(0x4ee0_8400, d, n, m),
        Op::Lower(d, n) => three(0x4e08_3c00, d, n, 0),
        Op::Set(d, value) => 0xd280_0000 | (value as u32) << 5 | u32::from(d),
        Op::Again(register, by) => {
            let back = (by as u32).wrapping_neg() << 5 & 0xff_ffe0;
            0xb500_0000 | back | u32::from(register)
        }
        Op::Skip(by) => 0x3708_0000 | (by as u32) << 5 | u32::from(TURNS),
        Op::Call(by) => 0x9400_0000 | by as u32,
        Op::Return => 0xd65f_03c0,
        Op::End => SVC_DONE,
    }
}

fn encoded_access(a: &Access) -> u32 {
    assert!(a.layout == Layout::Plain || a.before == 0 && a.index.is_none());
    let (load, vector) = (u32::from(a.load), u32::from(a.vector) << 26);
    let registers = u32::from(a.base) << 5 | u32::from(a.regs[0]);
    let size = a.element().ilog2();
    // 1: behind, 2: at an offset, 3: before.
    let mode = match (a.behind, a.before) {
        (None, _) => 2,
        (Some(_), 0) => 1,
        (Some(_), _) => 3,
    };
    let by = a.behind.unwrap_or(a.before);
    // Its own bytes, or what is in a register that this program has none for.
    let step = 0x1f << 16;
    if let (true, Layout::Lane(lane)) = (a.vector, a.layout) {
        let (index, lane) = (size, (lane << size) as u32);
        let (q, s, low) = (lane >> 3, lane >> 2 & 1, lane & 3);
        // Of D the size says 1, which no S has.
        let (opcode, low) = if index == 3 {
            (4, 1)
        } else {
            (index << 1, low)
        };
        let (r, more) = ((a.count as u32 - 1) & 1, u32::from(a.count > 2));
        let post = if a.behind.is_some() {
            1 << 23 | step
        } else {
            0
        };
        let word = 0x0d00_0000 | q << 30 | load << 22 | r << 21 | (opcode | more) << 13;
        return word | s << 12 | low << 10 | post | registers;
    }
    if a.layout != Layout::Plain {
        let (opcode, size) = match (a.layout, a.count) {
            (Layout::Turns(_), 2) => (8, size),
            (Layout::Turns(_), 3) => (4, size),
            (Layout::Turns(_), _) => (0, size),
            (_, 1) => (7, 0),
            (_, 2) => (10, 0),
            (_, 3) => (6, 0),
            _ => (2, 0),
        };
        let post = if a.behind.is_some() {
            1 << 23 | step
        } else {
            0
        };
        let q = u32::from(a.bytes == 16) << 30;
        return 0x0c00_0000 | q | load << 22 | opcode << 12 | size << 10 | post | registers;
    }
    if a.count == 2 {
        let opcode = match (a.vector, size, a.signed) {
            (true, size, _) => size - 2,
            (false, 2, 0) => 0,
            (false, 2, _) => 1,
            _ => 2,
        };
        let by = (by >> size) as u32 & 0x7f;
        let word = 0x2800_0000 | opcode << 30 | vector | mode << 23 | load << 22 | by << 15;
        return word | u32::from(a.regs[1]) << 10 | registers;
    }
    let opcode = match (a.vector, size, a.signed) {
        (true, 4, _) => 2 | load,
        (_, _, 0) => load,
        (_, _, 32) => 3,
        _ => 2,
    };
    let word = 0x3800_0000 | (size & 3) << 30 | vector | opcode << 22 | registers;
    if let Some((shift, extended)) = a.index {
        let option = match extended {
            Extended::No => 3,
            Extended::Unsigned => 2,
            Extended::Signed => 6,
        };
        let shifted = u32::from(shift != 0) << 12;
        return word | 0x20_0800 | u32::from(INDEX) << 16 | option << 13 | shifted;
    }
    let unscaled = (by as u32 & 0x1ff) << 12;
    match mode {
        1 => word | unscaled | 1 << 10,
        3 => word | unscaled | 3 << 10,
        _ if by >= 0 && by % (1 << size) == 0 => word | 1 << 24 | ((by >> size) as u32) << 10,
        _ => word | unscaled,
    }
}

// ---------------------------------------------------------------------------------------------- blocks

/// What a block is like.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Any instructions.
    Any,
    /// One access and no loop.
    Alone,
    /// Copies from a place to another near it, as code that unpacks does.
    Copy,
    /// A loop in a loop, with a call, each with registers that it uses more than others.
    Nested,
    /// The same, where the inner loop reads a register that only the function writes, and the outer one uses others so
    /// much that it may keep that one nowhere.
    Handed,
    /// Saves registers on the stack and loads them back, with stores in between.
    Stack,
}

struct Block {
    ops: [Op; WORDS],
    len: usize,
    start: State,
}

impl Block {
    fn add(&mut self, op: Op) {
        self.ops[self.len] = op;
        self.len += 1;
    }

    /// Makes one up. It is a good one if every address is in the pages, which the caller finds out.
    fn fill(&mut self, kind: Kind, code: u64, data: u64, page: u64, random: &mut Random) {
        let mut any = |state: &mut u64| {
            let [a, b] = [0, 32].map(|by| (random.below(1 << 32) as u64) << by);
            *state = a | b;
        };
        self.start = State { code, ..NOTHING };
        self.start.x.iter_mut().for_each(&mut any);
        for v in &mut self.start.v {
            let mut halves = [0; 2];
            halves.iter_mut().for_each(&mut any);
            *v = u128::from(halves[0]) << 64 | u128::from(halves[1]);
        }
        self.start.flags = (random.below(16) as u64) << 28;
        for base in BASES {
            // Around the end of a page, or now and then of 4 KiB in one.
            let edge = match random.below(5) {
                0 => 4096 * (1 + random.below(PAGES * page as usize / 4096 - 1) as u64),
                _ => page * (1 + random.below(PAGES - 1) as u64),
            };
            let off = random.below(160) as i64 - 100;
            let off = if base == SP { off & !15 } else { off };
            self.start.x[usize::from(base)] = (data + edge).wrapping_add_signed(off);
        }
        self.start.x[usize::from(INDEX)] = random.below(9) as u64;
        self.len = 0;
        let mut turns = 1 + random.below(6);
        match kind {
            Kind::Alone => {
                let access = access(&BASES, &VALUES, random);
                self.add(Op::Access(access));
                self.add(Op::End);
                return;
            }
            Kind::Any => self.any(random),
            Kind::Copy => {
                turns = 1 + random.below(24);
                self.copy(random);
            }
            Kind::Stack => self.stack(random),
            Kind::Nested | Kind::Handed => {
                if kind == Kind::Nested {
                    self.nested(random);
                } else {
                    self.handed(random);
                }
                self.start.x[usize::from(TURNS)] = turns as u64;
                return;
            }
        }
        self.start.x[usize::from(TURNS)] = turns as u64;
        self.add(Op::Count(TURNS, TURNS, 1, true));
        self.add(Op::Back(self.len));
        self.add(Op::End);
    }

    fn any(&mut self, random: &mut Random) {
        for (base, keeper) in BASES.into_iter().zip(KEEPERS) {
            self.start.x[usize::from(keeper)] = self.start.x[usize::from(base)];
        }
        // A load may overwrite a base: from then on it is none.
        let mut bases = BASES;
        let mut left = bases.len();
        for _ in 0..3 + random.below(LONGEST - 9) {
            let op = any(&bases[..left], &VALUES, 9, random);
            if let Op::Access(access) = op
                && access.load
                && !access.vector
                && let Some(at) = bases[..left]
                    .iter()
                    .position(|base| *base != SP && access.regs[..access.count].contains(base))
            {
                if left < 3 {
                    continue;
                }
                bases.swap(at, left - 1);
                left -= 1;
            }
            self.add(op);
        }
        // Those that were overwritten come back, and one of the others.
        for (base, keeper) in BASES.into_iter().zip(KEEPERS) {
            if !bases[..left].contains(&base) || base == bases[0] {
                self.add(Op::Move(base, keeper, 0));
            }
        }
    }

    /// Two loops and a function. The register that one of them hardly uses is another one's favourite.
    fn nested(&mut self, random: &mut Random) {
        // A function doesn't write where it returns to.
        let values = &VALUES[..VALUES.len() - 2];
        let part = |block: &mut Block, random: &mut Random| {
            let few = 1 + random.below(4);
            let favourites = [0; 4].map(|_| values[random.below(values.len())]);
            let base = [BASES[random.below(BASES.len())]];
            for _ in 0..1 + random.below(9) {
                let common = random.below(8) == 0;
                let values = if common { values } else { &favourites[..few] };
                let op = any(&base, values, 3, random);
                let clobbers = matches!(op, Op::Access(a)
                    if a.load && !a.vector && a.regs[..a.count].contains(&base[0]));
                if !clobbers {
                    block.add(op);
                }
            }
        };
        for (base, keeper) in BASES.into_iter().zip(KEEPERS) {
            self.start.x[usize::from(keeper)] = self.start.x[usize::from(base)];
        }
        part(self, random);
        let skip = self.len;
        self.add(Op::End);
        self.add(Op::Set(INNER, 1 + random.below(4) as u64));
        let inner = self.len;
        if random.below(2) == 0 {
            part(self, random);
        }
        let call = self.len;
        self.add(Op::End);
        part(self, random);
        self.add(Op::Count(INNER, INNER, 1, true));
        self.add(Op::Back(self.len - inner));
        self.ops[skip] = Op::Skip(self.len - skip);
        if random.below(2) == 0 {
            part(self, random);
        }
        for (base, keeper) in BASES.into_iter().zip(KEEPERS) {
            if random.below(2) == 0 {
                self.add(Op::Move(base, keeper, 0));
            }
        }
        self.add(Op::Count(TURNS, TURNS, 1, true));
        self.add(Op::Back(self.len));
        self.add(Op::End);
        self.ops[call] = Op::Call(self.len - call);
        part(self, random);
        self.add(Op::Return);
    }

    /// A translator that gives each loop host registers of its own has to move the one it is about on every way between
    /// them, and to know where its last value is.
    fn handed(&mut self, random: &mut Random) {
        // Those that a translator for x86-64 has homes for by itself, most likely, and others.
        const FIRST: [&[u8]; 2] = [
            &[0, 1, 2, 8, 9, 16, 29, TURNS, LINK, SP],
            &[0, 1, 2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20],
        ];
        let vector = random.below(2);
        let first = FIRST[vector];
        // The last ones have other work.
        let about = first[random.below(if vector == 0 { 7 } else { first.len() })];
        // A register, and as it was after two of these.
        let twice = |block: &mut Block, register: u8| {
            if vector == 0 {
                block.add(Op::Move(register, register, 16));
                block.add(Op::Move(register, register, -16));
            } else {
                block.add(Op::VectorAdd(register, register, register));
                block.add(Op::VectorAdd(register, register, register));
            }
        };
        // To general registers that such a translator has no home for.
        let read = |block: &mut Block, to: u8, register: u8| {
            block.add(if vector == 0 {
                Op::Move(to, register, 0)
            } else {
                Op::Lower(to, register)
            });
        };
        let access = |block: &mut Block, random: &mut Random| {
            let base = BASES[random.below(BASES.len())];
            let access = access(&[base], &[14, 15], random);
            let regs = &access.regs[..access.count];
            if base != about && !access.load && !regs.contains(&about) && random.below(2) == 0 {
                block.add(Op::Access(access));
            }
        };
        // Now and then not all, or not as much.
        let (keep, times) = (random.below(4) == 0, 3 - random.below(9) / 7);
        let others = |register: &&u8| **register != about;
        for &register in first.iter().filter(others) {
            if !keep || random.below(4) != 0 {
                (0..times).for_each(|_| twice(self, register));
            }
        }
        let often = match (vector, random.below(4)) {
            (0, 0) => 10 + random.below(3) as u8,
            (0, _) => 3,
            (_, 0) => 21 + random.below(3) as u8,
            _ => 8,
        };
        for _ in 0..20 + random.below(8) {
            self.add(if vector == 0 {
                Op::Move(often, often, 16)
            } else {
                Op::VectorAdd(often, often, often)
            });
        }
        access(self, random);
        let skip = self.len;
        self.add(Op::End);
        self.add(Op::Set(INNER, 1 + random.below(5) as u64));
        let inner = self.len;
        if random.below(3) == 0 {
            read(self, 5, about);
        }
        let call = self.len;
        self.add(Op::End);
        for to in 0..1 + random.below(3) as u8 {
            read(self, 4 + to, about);
        }
        // So that the first which this loop does without is the one that the other uses most.
        let before = first
            .iter()
            .filter(others)
            .filter(|&&register| register < often);
        for (&register, to) in before.zip([14, 15, 17].into_iter().cycle()) {
            read(self, to, register);
        }
        access(self, random);
        self.add(Op::Move(INNER, INNER, -1));
        self.add(Op::Again(INNER, self.len - inner));
        self.ops[skip] = Op::Skip(self.len - skip);
        read(self, 7, about);
        self.add(Op::Count(TURNS, TURNS, 1, true));
        self.add(Op::Back(self.len));
        self.add(Op::End);
        self.ops[call] = Op::Call(self.len - call);
        self.add(if vector == 0 {
            Op::Move(about, about, 1 + random.below(40) as i64)
        } else {
            Op::VectorXor(about, about, 22 + random.below(5) as u8)
        });
        self.add(Op::Return);
    }

    /// From `x1` to `x0`, which is 1 to 64 bytes before or behind it.
    fn copy(&mut self, random: &mut Random) {
        let by = 1 + random.below(64) as i64;
        let by = if random.below(4) == 0 { -by } else { by };
        self.start.x[0] = self.start.x[1].wrapping_add_signed(by);
        for _ in 0..1 + random.below(3) {
            let mut load = loop {
                let load = access(&[1], &VALUES, random);
                if load.index.is_none() && load.signed == 0 {
                    break load;
                }
            };
            load.load = true;
            // Registers that no address is in, each once.
            for (n, register) in load.regs.iter_mut().enumerate() {
                *register = VALUES[(usize::from(*register) + n) % 4 + 4 * n];
            }
            if load.layout != Layout::Plain {
                let first = load.regs[0];
                load.regs = [0, 1, 2, 3].map(|n| first + n);
            }
            let store = Access {
                load: false,
                base: 0,
                ..load
            };
            self.add(Op::Access(load));
            if random.below(3) == 0 {
                self.add(Op::Add(26, 28, 30));
            }
            self.add(Op::Access(store));
        }
    }

    /// `stp x29, x30, [sp, #-n]!`, `mov x29, sp`, whatever comes, and `ldp x29, x30, [sp], #n`.
    fn stack(&mut self, random: &mut Random) {
        let room = 16 * (1 + random.below(6) as i64);
        let pair = |load, regs: [u8; 2], base, before, behind| {
            Op::Access(Access {
                load,
                vector: false,
                bytes: 8,
                layout: Layout::Plain,
                regs: [regs[0], regs[1], 255, 255],
                count: 2,
                signed: 0,
                base,
                before,
                index: None,
                behind,
            })
        };
        let other = [[3, 4], [5, 26], [28, 30]][random.below(3)];
        self.add(pair(false, [29, 30], SP, -room, Some(-room)));
        if room > 16 {
            self.add(pair(false, other, SP, 16, None));
        }
        self.add(Op::Move(29, SP, 0));
        for _ in 0..random.below(12) {
            let mut store = access(&[0, 1, 2, 29], &VALUES, random);
            if store.base == 29 {
                if store.layout != Layout::Plain {
                    // It has no offset, and would go to what is saved.
                    continue;
                }
                (store.behind, store.index) = (None, None);
                store.before = store.before.max(16);
            }
            if !store.load
                || store.vector
                || store.regs[..store.count].iter().all(|r| *r > 2 && *r != 29)
            {
                self.add(Op::Access(store));
            }
        }
        if room > 16 {
            self.add(pair(true, other, SP, 16, None));
        }
        self.add(pair(true, [29, 30], SP, 0, Some(room)));
        // The next time somewhere else.
        self.add(Op::Move(SP, SP, 16 * (random.below(5) as i64 - 2)));
    }
}

/// An instruction that computes something, or in so many of 16 cases an access. It uses these registers.
fn any(bases: &[u8], values: &[u8], accesses: usize, random: &mut Random) -> Op {
    let mut value = || values[random.below(values.len())];
    let [d, n, m] = [value(), value(), value()];
    // The same few for both kinds of registers.
    let vectors = [d, n, m].map(|n| n % 32);
    if random.below(16) < accesses {
        return Op::Access(access(bases, values, random));
    }
    match random.below(8) {
        0 => Op::Add(d, n, m),
        1 => Op::Xor(d, n, m),
        2 => Op::Carry(d, n, m),
        3 | 4 => {
            // Here 31 would be SP.
            let from = if n == 31 { 3 } else { n };
            Op::Count(d, from, 1 + random.below(99) as u64, n > m)
        }
        5 | 6 => Op::VectorXor(vectors[0], vectors[1], vectors[2]),
        _ => {
            let base = bases[random.below(bases.len())];
            Op::Move(base, base, random.below(5) as i64 * 16 - 32)
        }
    }
}

/// An access of any form from one of these bases, mostly of these registers.
fn access(bases: &[u8], values: &[u8], random: &mut Random) -> Access {
    let base = bases[random.below(bases.len())];
    let vector = random.below(2) == 0;
    let (load, form) = (random.below(2) == 0, random.below(10));
    let mut a = Access {
        load,
        vector,
        bytes: 1 << random.below(if vector { 5 } else { 4 }),
        layout: Layout::Plain,
        regs: [255; 4],
        count: 1,
        signed: 0,
        base,
        before: 0,
        index: None,
        behind: None,
    };
    let scaled = |bytes: usize, random: &mut Random| (random.below(16) as i64 - 8) * bytes as i64;
    match form {
        // Several registers.
        0..=2 if vector => {
            a.count = 1 + random.below(4);
            a.layout = match random.below(3) {
                0 if a.count > 1 => {
                    a.bytes = 8 << random.below(2);
                    Layout::Turns(1 << random.below(if a.bytes == 16 { 4 } else { 3 }))
                }
                1 if a.bytes < 16 => Layout::Lane(random.below(16 / a.bytes)),
                _ => {
                    a.bytes = 8 << random.below(2);
                    Layout::Row
                }
            };
            if random.below(2) == 0 && (base != SP || a.len() % 16 == 0) {
                a.behind = Some(a.len() as i64);
            }
            let first = random.below(29) as u8;
            a.regs = [0, 1, 2, 3].map(|n| first + n);
            return a;
        }
        // Pairs.
        0..=6 => {
            a.count = 2;
            a.bytes = 4 << random.below(if vector { 3 } else { 2 });
            if !vector && load && a.bytes == 4 && random.below(2) == 0 {
                a.signed = 64;
            }
            let unit = if base == SP { 16 } else { a.bytes };
            offset(&mut a, scaled(unit, random), random);
        }
        // With an index.
        7 => {
            let shift = if random.below(2) == 0 {
                0
            } else {
                a.bytes.ilog2()
            };
            let extended = [Extended::No, Extended::Unsigned, Extended::Signed][random.below(3)];
            a.index = Some((shift, extended));
        }
        // At an offset of any number of bytes, or a multiple of its own.
        _ => {
            let by = match random.below(2) {
                _ if base == SP => scaled(16, random),
                0 => scaled(a.bytes, random),
                _ => random.below(100) as i64 - 50,
            };
            offset(&mut a, by, random);
        }
    }
    if load && !vector && a.count == 1 && a.bytes < 8 {
        a.signed = [0, 0, 64, 32][random.below(4)];
        if a.bytes == 4 && a.signed == 32 {
            a.signed = 0;
        }
    }
    // A load without write-back may overwrite its base.
    let mut register = |last: u8| loop {
        let register = match random.below(12) {
            _ if vector && values.len() == VALUES.len() => random.below(32) as u8,
            0 if !vector && a.load && a.behind.is_none() && base != SP => base,
            1 => VALUES[random.below(VALUES.len() - 2)],
            _ => values[random.below(values.len())],
        };
        if register != last {
            return register;
        }
    };
    a.regs[0] = register(255);
    if a.count == 2 {
        a.regs[1] = register(a.regs[0]);
    }
    a
}

/// Counted from the base, and with it moved before or behind the access or not at all.
fn offset(a: &mut Access, by: i64, random: &mut Random) {
    match random.below(3) {
        0 => a.before = by,
        1 => (a.before, a.behind) = (by, Some(by)),
        _ => a.behind = Some(by),
    }
}

// ---------------------------------------------------------------------------------------------- pages

/// What a page's entry says.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    Gone,
    ReadOnly,
    /// Without its access flag.
    Old,
    Open,
}

/// The pages of one vCPU.
struct Pages {
    /// The first one's address.
    from: u64,
    page: u64,
    /// EL0's, or EL1's.
    user: bool,
    entries: [u64; PAGES],
    frames: [u64; PAGES],
    shown: [Shown; PAGES],
    spares: [u64; SPARES],
}

/// What a frame has while it is nobody's.
const POISON: u64 = 0xdead_dead_dead_dead;

fn words(frame: u64, page: u64) -> Range<*mut u64> {
    let start = reach::<u64>(frame);
    start..start.wrapping_add(page as usize / 8)
}

/// A word of a frame, by [`words`].
fn get(at: *mut u64) -> u64 {
    // SAFETY: a frame of ours, or one of the model's.
    unsafe { at.read_volatile() }
}

fn put(at: *mut u64, word: u64) {
    // SAFETY: as above.
    unsafe { at.write_volatile(word) };
}

impl Pages {
    fn show(&mut self, page: usize, shown: Shown) {
        let entry = reach::<u64>(self.entries[page]);
        let bits = MEMORY | TABLE | if self.user { USER } else { 0 };
        let bits = match shown {
            Shown::Gone => 0,
            Shown::ReadOnly => self.frames[page] | bits | READ_ONLY,
            Shown::Old => self.frames[page] | bits & !(1 << 10),
            Shown::Open => self.frames[page] | bits,
        };
        // SAFETY: the entry of a page of ours.
        unsafe { entry.write_volatile(bits) };
        self.shown[page] = shown;
        maintain!(
            "tlbi vaae1is",
            (self.from + page as u64 * self.page) >> 12 & 0xfff_ffff_ffff
        );
    }

    /// Takes a page away and moves it to another frame. Returns whether somebody had written to that one, which was
    /// nobody's.
    fn take(&mut self, page: usize, spare: usize) -> bool {
        self.show(page, Shown::Gone);
        core::mem::swap(&mut self.frames[page], &mut self.spares[spare]);
        let (from, to) = (self.spares[spare], self.frames[page]);
        let mut clean = true;
        for (from, to) in pairs(words(from, self.page), words(to, self.page)) {
            clean &= get(to) == POISON;
            put(to, get(from));
            put(from, POISON);
        }
        clean
    }

    /// The first byte that is not what the model has, but for those in `but`.
    fn unlike(&self, memory: &Memory, but: &Range<u64>) -> Option<u64> {
        for (n, frame) in self.frames.into_iter().enumerate() {
            let at = n as u64 * self.page;
            let both = pairs(words(frame, self.page), words(memory.at + at, self.page));
            for (word, (real, model)) in both.enumerate() {
                let (real, model) = (get(real), get(model));
                if real != model {
                    let first = memory.from + at + 8 * word as u64;
                    let mut bytes = (first..).zip(real.to_le_bytes()).zip(model.to_le_bytes());
                    let wrong =
                        bytes.find(|((va, real), model)| real != model && !but.contains(va));
                    if let Some(((va, _), _)) = wrong {
                        return Some(va);
                    }
                }
            }
        }
        None
    }

    fn byte(&self, va: u64) -> u8 {
        let off = va - self.from;
        let at = self.frames[(off / self.page) as usize] + off % self.page;
        // SAFETY: a byte of a frame of ours.
        unsafe { reach::<u8>(at).read_volatile() }
    }
}

fn pairs(a: Range<*mut u64>, b: Range<*mut u64>) -> impl Iterator<Item = (*mut u64, *mut u64)> {
    let len = (a.end as usize - a.start as usize) / 8;
    (0..len).map(move |n| (a.start.wrapping_add(n), b.start.wrapping_add(n)))
}

// ---------------------------------------------------------------------------------------------- runs

/// What a vCPU needs for its blocks. Only itself has it.
struct Run {
    cpu: usize,
    random: Random,
    memory: Memory,
    block: Block,
    /// Where the model is.
    model: State,
    /// What the vector registers had at the last exception.
    vectors: Vectors,
    /// How many pages the handler may still take in this block.
    thefts: u32,
    faults: u64,
    /// Of this block.
    wrong: bool,
    /// The frame of an end at EL1.
    end: Frame,
}
struct Runs([UnsafeCell<Run>; CPUS]);
// SAFETY: each vCPU reaches only its own, and the first one all of them before the others start.
unsafe impl Sync for Runs {}
static RUNS: Runs = Runs(
    [const {
        UnsafeCell::new(Run {
            cpu: 0,
            random: Random(0),
            memory: Memory {
                from: 0,
                at: 0,
                len: 0,
            },
            block: Block {
                ops: [Op::End; WORDS],
                len: 0,
                start: NOTHING,
            },
            model: NOTHING,
            vectors: [0; 32],
            thefts: 0,
            faults: 0,
            wrong: false,
            end: EMPTY,
        })
    }; CPUS],
);
const EMPTY: Frame = Frame {
    x: [0; 31],
    sp: 0,
    elr: 0,
    spsr: 0,
    esr: 0,
    far: 0,
    vector: 0,
    state: 0,
};
static PAGES_OF: [Lock<Pages>; CPUS] = [const {
    Lock::new(Pages {
        from: 0,
        page: 0,
        user: false,
        entries: [0; PAGES],
        frames: [0; PAGES],
        shown: [Shown::Gone; PAGES],
        spares: [0; SPARES],
    })
}; CPUS];
/// The physical address of each vCPU's code.
static CODES: [AtomicU64; CPUS] = [const { AtomicU64::new(0) }; CPUS];
static ROOT: AtomicU64 = AtomicU64::new(0);
/// The part that runs: 0 before the first, and [`OVER`] behind the last. And how many vCPUs are done with it.
static PART: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
const OVER: u64 = u64::MAX;
static WRONG: AtomicU64 = AtomicU64::new(0);
static FAULTS: AtomicU64 = AtomicU64::new(0);
/// Writes to a frame that was nobody's.
static LATE: AtomicU64 = AtomicU64::new(0);
static TELLING: Lock<u32> = Lock::new(0);

impl Run {
    fn code(&self) -> u64 {
        CODE + self.cpu as u64 * APART + BLOCK_AT
    }

    /// Runs a block, and compares.
    fn block(&mut self, kind: Kind, user: bool) {
        let page = PAGES_OF[self.cpu].with(|pages| pages.page);
        self.make(kind, page);
        self.write();
        PAGES_OF[self.cpu].with(|pages| {
            for page in 0..PAGES {
                let shown = [
                    Shown::Gone,
                    Shown::Gone,
                    Shown::ReadOnly,
                    Shown::Old,
                    Shown::Open,
                ];
                pages.show(page, shown[self.random.below(5)]);
            }
        });
        (self.thefts, self.wrong) = (THEFTS, false);
        self.model = self.block.start;
        let start = &self.block.start;
        let mut frame = Frame {
            sp: start.x[usize::from(SP)],
            elr: self.code(),
            spsr: start.flags | if user { 0 } else { EL1T },
            ..EMPTY
        };
        frame.x.copy_from_slice(&start.x[..31]);
        self.vectors = start.v;
        // SAFETY: from memory of ours.
        unsafe { straddle_load(&raw const self.vectors) };
        loop {
            enter(&mut frame);
            if frame.esr & 0xffff == 0xffe && frame.class() == SVC {
                break;
            }
            if self.serve(&mut frame) {
                break;
            }
        }
    }

    /// Makes up a block whose addresses are all in the pages.
    fn make(&mut self, kind: Kind, page: u64) {
        loop {
            self.block
                .fill(kind, self.code(), self.memory.from, page, &mut self.random);
            let mut state = self.block.start;
            let mut steps = 0;
            // The model's pages are those of the real run, so this one only looks at addresses. What is loaded is
            // never one.
            let fine = loop {
                steps += 1;
                let op = self.block.ops[state.at];
                match op {
                    Op::End => break true,
                    Op::Access(access) => {
                        if steps > STEPS || !self.memory.has(access.va(&state), access.len()) {
                            break false;
                        }
                        if let Some(by) = access.behind {
                            let base = &mut state.x[usize::from(access.base)];
                            *base = base.wrapping_add_signed(by);
                        }
                        state.at += 1;
                    }
                    _ => step(&mut state, &self.block.ops, &mut self.memory),
                }
            };
            if fine {
                return;
            }
        }
    }

    fn write(&self) {
        let code = CODES[self.cpu].load(SeqCst) + BLOCK_AT;
        for (n, op) in self.block.ops[..self.block.len].iter().enumerate() {
            let at = reach::<u32>(code) as u64 + 4 * n as u64;
            // SAFETY: this vCPU's page of code, which it does not run now.
            unsafe { (at as *mut u32).write_volatile(encoded(op)) };
        }
        for line in (0..4 * WORDS as u64).step_by(64) {
            maintain!("dc cvau", reach::<u8>(code + line) as u64);
            maintain!("ic ivau", reach::<u8>(code + line) as u64);
        }
    }

    /// Sees to an exception of the block. Returns whether it was the end.
    fn serve(&mut self, frame: &mut Frame) -> bool {
        // SAFETY: to memory of ours.
        unsafe { straddle_store(&raw mut self.vectors) };
        let over = match frame.class() {
            SVC => true,
            ABORT_EL0 | ABORT_EL1 => self.fault(frame),
            _ => {
                self.tell(format_args!("another exception"), frame);
                true
            }
        };
        if over {
            if frame.class() == SVC {
                self.compare_end(frame);
            }
            // The next block begins with the same pages in both.
            if self.wrong {
                WRONG.fetch_add(1, SeqCst);
                PAGES_OF[self.cpu].with(|pages| {
                    for va in self.memory.from..self.memory.from + self.memory.len {
                        self.memory.write(va, &[pages.byte(va)]);
                    }
                });
            }
        }
        over
    }

    fn fault(&mut self, frame: &mut Frame) -> bool {
        self.faults += 1;
        let at = frame.elr.wrapping_sub(self.code()) / 4;
        // The turns are those that both count.
        let counts = [TURNS, INNER].map(usize::from);
        while self.model.at as u64 != at
            || counts
                .iter()
                .any(|&count| self.model.x[count] != frame.x[count])
        {
            if matches!(self.block.ops[self.model.at], Op::End) {
                self.tell(format_args!("a fault where the model has none"), frame);
                return true;
            }
            step(&mut self.model, &self.block.ops, &mut self.memory);
        }
        let Op::Access(access) = self.block.ops[self.model.at] else {
            self.tell(
                format_args!("a fault of an instruction that accesses nothing"),
                frame,
            );
            return true;
        };
        let va = access.va(&self.model);
        let range = va..va + access.len() as u64;
        let write = frame.esr >> 6 & 1 != 0;
        if !range.contains(&frame.far) || write == access.load {
            self.tell(
                format_args!("a fault that names another address or kind"),
                frame,
            );
            return true;
        }
        // What the registers have once it is done.
        let mut done = self.model;
        if access.load && (access.vector || access.count == 2) {
            let mut bytes = [0; 64];
            self.memory.read(va, &mut bytes[..access.len()]);
            access.load(&mut done, &bytes);
            if let Layout::Turns(_) = access.layout {
                for register in access.regs.into_iter().take(access.count).map(usize::from) {
                    done.v[register] = self.vectors[register];
                }
            }
        }
        for made_of in [access.base, INDEX].map(usize::from) {
            done.x[made_of] = self.model.x[made_of];
        }
        self.compare(frame, &done);
        let bytes = access.stored(&self.model);
        let but = if access.load { va..va } else { range };
        let (thief, spare, how) = (
            self.random.below(24),
            self.random.below(SPARES),
            self.random.below(8),
        );
        let (unlike, late) = PAGES_OF[self.cpu].with(|pages| {
            let half = but.clone().zip(bytes).find(|(va, new)| {
                let mut old = [0];
                self.memory.read(*va, &mut old);
                let real = pages.byte(*va);
                real != *new && real != old[0]
            });
            let unlike = half.map(|(va, _)| va);
            let unlike = unlike.or_else(|| pages.unlike(&self.memory, &but));
            let page = ((frame.far - pages.from) / pages.page) as usize;
            // As a kernel, it may find that somebody else has seen to it.
            let next = match (pages.shown[page], how) {
                (Shown::Gone, 0) => Shown::Old,
                (Shown::Gone | Shown::Old, 1) => Shown::ReadOnly,
                (Shown::ReadOnly, _) if !write => Shown::ReadOnly,
                _ => Shown::Open,
            };
            pages.show(page, next);
            let mut clean = true;
            if thief < PAGES && self.thefts > 0 {
                self.thefts -= 1;
                clean = pages.take(thief, spare);
            }
            (unlike, !clean)
        });
        if late {
            LATE.fetch_add(1, SeqCst);
        }
        if let Some(va) = unlike {
            self.tell_memory("at a fault", va, frame);
        }
        self.wrong
    }

    fn compare_end(&mut self, frame: &Frame) {
        while !matches!(self.block.ops[self.model.at], Op::End) {
            step(&mut self.model, &self.block.ops, &mut self.memory);
        }
        let done = self.model;
        self.compare(frame, &done);
        if frame.spsr & FLAGS != self.model.flags {
            self.tell(format_args!("the flags at the end"), frame);
        }
        let unlike = PAGES_OF[self.cpu].with(|pages| pages.unlike(&self.memory, &(0..0)));
        if let Some(va) = unlike {
            self.tell_memory("at the end", va, frame);
        }
    }

    /// The registers. Each has what the model has, or what it has in `done`.
    fn compare(&mut self, frame: &Frame, done: &State) {
        let model = self.model;
        let real = frame.x.iter().chain([&frame.sp]);
        let mut both = real.zip(model.x.iter().zip(&done.x));
        let other = both.position(|(real, (model, done))| real != model && real != done);
        if let Some(n) = other {
            let real = if n == 31 { frame.sp } else { frame.x[n] };
            let model = model.x[n];
            self.tell(format_args!("x{n} is {real:x} and not {model:x}"), frame);
        }
        let vectors = self.vectors.iter().zip(model.v.iter().zip(&done.v));
        let other = vectors.map(|(real, (model, done))| real != model && real != done);
        if let Some(n) = other.into_iter().position(|other| other) {
            let (real, model) = (self.vectors[n], model.v[n]);
            self.tell(format_args!("q{n} is {real:x} and not {model:x}"), frame);
        }
    }

    fn tell_memory(&mut self, when: &str, va: u64, frame: &Frame) {
        let mut model = [0; 1];
        self.memory.read(va, &mut model);
        let real = PAGES_OF[self.cpu].with(|pages| pages.byte(va));
        let model = model[0];
        self.tell(
            format_args!("{when} {va:x} has {real:x} and not {model:x}"),
            frame,
        );
    }

    fn tell(&mut self, what: fmt::Arguments<'_>, frame: &Frame) {
        self.wrong = true;
        TELLING.with(|told| {
            *told += 1;
            if *told > 3 {
                return;
            }
            let Frame { elr, esr, far, .. } = *frame;
            say!(
                "# WRONG, vCPU {}: {what}; instruction {}, esr {esr:x}, far {far:x}, turn {}",
                self.cpu,
                elr.wrapping_sub(self.code()) as i64 / 4,
                frame.x[usize::from(TURNS)]
            );
            for (n, op) in self.block.ops[..self.block.len].iter().enumerate() {
                say!("#   {n}: {:08x}", encoded(op));
            }
            for base in BASES {
                say!(
                    "#   x{base} was {:x}",
                    self.block.start.x[usize::from(base)]
                );
            }
        });
    }
}

/// This vCPU's.
fn own(cpu: usize) -> &'static mut Run {
    // SAFETY: see `Runs`; the handler has it while the block runs and nobody else looks.
    unsafe { &mut *RUNS.0[cpu].get() }
}

/// An exception of a block at EL1. Its end becomes one at EL0, which goes back to where the block was entered.
fn at_el1(frame: &mut Frame) {
    let cpu = crate::start::number();
    let run = own(cpu);
    if run.serve(frame) {
        run.end = *frame;
        (frame.elr, frame.spsr) = (CODE + cpu as u64 * APART, 0);
    }
}

fn blocks(cpu: usize, part: Part) {
    let run = own(cpu);
    PAGES_OF[cpu].with(|pages| pages.user = part.user);
    hook(Some(at_el1));
    for _ in 0..BLOCKS * EFFORT.load(SeqCst) {
        run.block(part.kind, part.user);
    }
    hook(None);
    FAULTS.fetch_add(core::mem::take(&mut run.faults), SeqCst);
    DONE.fetch_add(1, SeqCst);
}

#[derive(Clone, Copy)]
struct Part {
    kind: Kind,
    user: bool,
    alone: bool,
}

const KINDS: [(Kind, &str); KINDS_LEN] = [
    (Kind::Alone, "single accesses"),
    (Kind::Stack, "saves and restores"),
    (Kind::Copy, "copies"),
    (Kind::Any, "loops"),
    (Kind::Nested, "loops in loops"),
    (Kind::Handed, "registers handed on"),
];

const KINDS_LEN: usize = 6;
/// The number of a part is its place here, and one more.
fn part(number: u64) -> Part {
    let n = number as usize - 1;
    Part {
        kind: KINDS[n % KINDS_LEN].0,
        user: n / KINDS_LEN % 2 == 0,
        alone: n < 2 * KINDS_LEN,
    }
}
const PARTS: u64 = 4 * KINDS_LEN as u64;

pub(crate) fn run(granule: Granule) -> ! {
    match granule {
        Granule::K4 => climb(granule, small),
        Granule::K16 => climb(granule, large),
    }
}

extern "C" fn small() {
    main(Granule::K4);
}

extern "C" fn large() {
    main(Granule::K16);
}

fn main(granule: Granule) {
    let (tables, page) = (Tables::new(granule), granule.page());
    ROOT.store(tables.root, SeqCst);
    use_low(tables.root);
    for (cpu, pages) in PAGES_OF.iter().enumerate() {
        let from = DATA + cpu as u64 * APART;
        let run = own(cpu);
        run.cpu = cpu;
        run.random = Random(0x9e37_79b9_7f4a_7c15 * (cpu as u64 + 1));
        run.memory = Memory {
            from,
            at: fresh(PAGES as u64),
            len: PAGES as u64 * page,
        };
        pages.with(|pages| {
            *pages = Pages {
                from,
                page,
                user: true,
                entries: [0, 1, 2, 3]
                    .map(|n| crate::mmu::physical(tables.place(from + n * page, 3))),
                frames: [0; PAGES].map(|_| fresh(1)),
                shown: [Shown::Gone; PAGES],
                spares: [0; SPARES].map(|_| fresh(1)),
            };
            for (at, _) in pages
                .spares
                .into_iter()
                .flat_map(|spare| pairs(words(spare, page), words(spare, page)))
            {
                put(at, POISON);
            }
        });
        let code = fresh(1);
        CODES[cpu].store(code, SeqCst);
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(code).write_volatile(END_EL0) };
        maintain!("dc cvau", reach::<u8>(code) as u64);
        maintain!("ic ivau", reach::<u8>(code) as u64);
        tables.map(
            CODE + cpu as u64 * APART,
            3,
            code,
            MEMORY | USER | READ_ONLY,
        );
    }
    set!("cpacr_el1", 3 << 20);
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    for number in 1..=PARTS {
        let part = part(number);
        for count in [&WRONG, &FAULTS, &LATE, &DONE] {
            count.store(0, SeqCst);
        }
        let start = super::now();
        PART.store(number, SeqCst);
        let mut taken = 0;
        if part.alone {
            blocks(0, part);
        } else {
            taken = steal();
        }
        let others = if part.alone { 1 } else { CPUS as u64 - 1 };
        while DONE.load(SeqCst) != others {
            spin_loop();
        }
        let what = KINDS[(number as usize - 1) % KINDS_LEN].1;
        let level = if part.user { "el0" } else { "el1" };
        let by = if part.alone {
            "one vCPU"
        } else {
            "three vCPUs, whose pages another takes"
        };
        let [wrong, late, faults] = [&WRONG, &LATE, &FAULTS].map(|count| count.load(SeqCst));
        say!(
            "{what} at {level}, {by}: {wrong} blocks wrong, {late} writes to a page that was gone"
        );
        let count = others * BLOCKS * EFFORT.load(SeqCst);
        say!(
            "# {count} blocks, {faults} faults, {taken} pages taken, {} ns a block",
            super::each_took(start, count)
        );
    }
    PART.store(OVER, SeqCst);
}

/// Takes pages from the other vCPUs until they are done.
fn steal() -> u64 {
    let mut random = Random(0x1234_5678_9abc);
    let mut taken = 0;
    while DONE.load(SeqCst) != CPUS as u64 - 1 {
        let (cpu, page, spare) = (
            1 + random.below(CPUS - 1),
            random.below(PAGES),
            random.below(SPARES),
        );
        let clean = PAGES_OF[cpu].with(|pages| {
            (
                pages.shown[page] == Shown::Gone || pages.take(page, spare),
                pages.shown[page],
            )
        });
        taken += 1;
        if !clean.0 {
            LATE.fetch_add(1, SeqCst);
        }
        (0..random.below(3000)).for_each(|_| spin_loop());
    }
    taken
}

pub(crate) fn other(cpu: usize) -> ! {
    use_low(ROOT.load(SeqCst));
    set!("cpacr_el1", 3 << 20);
    let mut last = 0;
    loop {
        let number = PART.load(SeqCst);
        if number == OVER {
            cpu_off();
        }
        if number == last {
            spin_loop();
            continue;
        }
        last = number;
        if !part(number).alone {
            blocks(cpu, part(number));
        }
    }
}
