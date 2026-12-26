//! Blocks: short random programs, for what goes wrong between instructions and not inside one.
//!
//! A block is made from its kind and its number, and from nothing else, as a [`Case`] is. Its
//! instructions share a handful of registers. It has branches forward, loops that count down, calls of a
//! function behind it, flags that are read some instructions after they were set, and addresses made by
//! the instructions before the access. How often it has what follows roughly what compiled programs do.
//!
//! What a block should do is known from [`trace`]: the same words one at a time. A single instruction is
//! held to the chip by its own cases, and a recording has a hash of each trace as the chip made it.

use std::fmt::Write as _;
use std::io;

use a64::{Addr, Extend, Flow, Inst, Need, Reg, Size, SysReg, Wb, decode};

use crate::case::{Case, Hash, fpcr, predictable, untestable};
use crate::random::Random;
use crate::table::{Leaf, Table};
use crate::values::{self, Class};
use crate::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};

/// What a block is made of. Each has the integer instructions and the branches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// No memory.
    Integer,
    /// Loads and stores of general registers.
    Memory,
    /// Of vector registers, too.
    VectorMemory,
    /// Atomics.
    Atomic,
    /// Scalar floating point.
    Float,
    /// Vectors.
    Vector,
}

impl Kind {
    /// All of them.
    pub const ALL: [Kind; 6] = [
        Kind::Integer,
        Kind::Memory,
        Kind::VectorMemory,
        Kind::Atomic,
        Kind::Float,
        Kind::Vector,
    ];

    /// How many blocks of it are recorded.
    #[must_use]
    pub const fn blocks(self) -> u32 {
        match self {
            Kind::Integer => 8000,
            Kind::Memory => 14000,
            Kind::VectorMemory | Kind::Vector => 4000,
            Kind::Atomic | Kind::Float => 3000,
        }
    }
}

/// Encodings of one group, and how often they come beside the others.
struct Group {
    weight: u64,
    leaves: Vec<&'static Leaf>,
}

/// The fields that name a register, with their lowest bit: `Rn` and 5.
pub(crate) fn registers(leaf: &Leaf) -> impl Iterator<Item = (&'static str, u32)> {
    let fields = leaf.fields.split(' ');
    fields.filter_map(|field| {
        let mut parts = field.split(':');
        let (name, high, low) = (parts.next()?, parts.next()?, parts.next()?);
        let (high, low): (u32, u32) = (high.parse().ok()?, low.parse().ok()?);
        let free = (leaf.mask | leaf.loose) >> low & 31 == 0;
        (name.starts_with('R') && high - low == 4 && free).then_some((name, low))
    })
}

/// Makes blocks.
pub struct Maker {
    plain: [Vec<Group>; 6],
    memory: [Vec<Group>; 6],
}

/// Whether the chip the recordings are from has it.
pub(crate) const fn on_chip(need: Need) -> bool {
    !matches!(
        need,
        Need::Cssc
            | Need::Hbc
            | Need::Ls64
            | Need::Ls64V
            | Need::Ls64Accdata
            | Need::Mte
            | Need::Mte2
            | Need::Sm3
            | Need::Sm4
            | Need::Xs
            | Need::Sve
            | Need::Sme
            | Need::Amx
    )
}

const INTEGER: [(&str, u64); 21] = [
    ("dpimm/addsub_imm", 14),
    ("dpimm/log_imm", 6),
    ("dpimm/movewide", 9),
    ("dpimm/bitfield", 6),
    ("dpimm/extract", 1),
    ("dpimm/pcreladdr", 1),
    ("dpreg/addsub_shift", 8),
    ("dpreg/addsub_ext", 3),
    ("dpreg/addsub_carry", 3),
    ("dpreg/log_shift", 13),
    ("dpreg/condsel", 7),
    ("dpreg/condcmp_imm", 3),
    ("dpreg/condcmp_reg", 2),
    ("dpreg/dp_1src", 2),
    ("dpreg/dp_2src", 3),
    ("dpreg/dp_3src", 4),
    ("dpreg/rmif", 1),
    ("dpreg/setf", 1),
    ("control/hints", 1),
    ("control/barriers", 1),
    ("control/systemmove", 1),
];
const FLOAT: [(&str, u64); 9] = [
    ("simd_dp/floatdp1", 14),
    ("simd_dp/floatdp2", 24),
    ("simd_dp/floatdp3", 10),
    ("simd_dp/floatcmp", 14),
    ("simd_dp/floatccmp", 3),
    ("simd_dp/floatsel", 8),
    ("simd_dp/floatimm", 8),
    ("simd_dp/float2int", 18),
    ("simd_dp/float2fix", 3),
];
const MEMORY: [(&str, u64); 13] = [
    ("ldst/ldst_pos", 28),
    ("ldst/ldst_unscaled", 8),
    ("ldst/ldst_immpost", 6),
    ("ldst/ldst_immpre", 6),
    ("ldst/ldst_regoff", 14),
    ("ldst/ldst_unpriv", 1),
    ("ldst/ldstpair_off", 14),
    ("ldst/ldstpair_post", 6),
    ("ldst/ldstpair_pre", 6),
    ("ldst/ldstnapair_offs", 1),
    ("ldst/loadlit", 2),
    ("ldst/ldstord", 3),
    ("ldst/ldapstl_unscaled", 2),
];
const VECTOR_MEMORY: [(&str, u64); 5] = [
    ("ldst/asisdlse", 2),
    ("ldst/asisdlsep", 3),
    ("ldst/asisdlso", 1),
    ("ldst/asisdlsop", 2),
    ("ldst/ldapstl_simd", 1),
];
const ATOMIC: [(&str, u64); 3] = [
    ("ldst/memop", 40),
    ("ldst/comswap", 24),
    ("ldst/comswappr", 8),
];

/// Whether an encoding can be in a block at all, by a few of its words.
fn usable(leaf: &Leaf, wanted: impl Fn(&Inst) -> bool) -> bool {
    let mut random = Random(leaf.value.into());
    let words = (0..200).map(|_| random.word() & !(leaf.mask | leaf.loose) | leaf.value);
    let inst = words
        .map(decode)
        .find(|inst| !matches!(inst, Inst::Undefined(_)));
    leaf.decoded()
        && inst.is_some_and(|inst| {
            // Those that name a system register can name one that is allowed.
            let system = matches!(inst, Inst::Msr { .. } | Inst::Mrs { .. });
            (system || untestable(&inst).is_none()) && on_chip(inst.need()) && wanted(&inst)
        })
}

fn vector(inst: &Inst) -> bool {
    inst.uses().v | inst.defs().v != 0
}

impl Maker {
    /// Reads the table for what blocks are made of.
    #[must_use]
    pub fn new(table: &'static Table) -> Maker {
        let group = |name: &str, weight, wanted: &dyn Fn(&Inst) -> bool| {
            let leaves = table.leaves.iter().filter(|leaf| leaf.group == name);
            let leaves: Vec<_> = leaves.filter(|leaf| usable(leaf, wanted)).collect();
            (!leaves.is_empty()).then_some(Group { weight, leaves })
        };
        let vectors: Vec<(&str, u64)> = {
            let names = table.leaves.iter().map(|leaf| leaf.group);
            let names = names.filter(|name| {
                name.strip_prefix("simd_dp/")
                    .is_some_and(|name| !name.starts_with("float"))
            });
            let mut names: Vec<_> = names.map(|name| (name, 0)).collect();
            names.dedup();
            names
        };
        let any = |_: &Inst| true;
        let plain = |kind| {
            let more = match kind {
                Kind::Float => &FLOAT[..],
                Kind::Vector => &vectors,
                _ => &[],
            };
            let own = INTEGER.iter().chain(more);
            own.filter_map(|&(name, weight)| {
                let group = group(name, weight, &any)?;
                // Vectors: by how many encodings there are, and as often as integers in all.
                let weight = if weight == 0 {
                    group.leaves.len() as u64 / 3 + 1
                } else {
                    weight
                };
                Some(Group { weight, ..group })
            })
            .collect()
        };
        let memory = |kind| {
            let vectors = !matches!(kind, Kind::Integer | Kind::Memory | Kind::Atomic);
            let general =
                |(name, weight): &(&str, u64)| group(name, *weight, &|inst| !vector(inst));
            let vector_ones = |(name, weight): &(&str, u64)| group(name, *weight, &vector);
            let mut all: Vec<Group> = MEMORY.iter().filter_map(general).collect();
            if vectors {
                all.extend(MEMORY.iter().chain(&VECTOR_MEMORY).filter_map(vector_ones));
            }
            if kind == Kind::Atomic {
                all.extend(ATOMIC.iter().filter_map(general));
            }
            all
        };
        Maker {
            plain: Kind::ALL.map(plain),
            memory: Kind::ALL.map(memory),
        }
    }

    /// Block `number` of a kind.
    #[must_use]
    pub fn block(&self, kind: Kind, number: u32) -> Case {
        let mut random = Random((kind as u64 + 1) << 32 | u64::from(number));
        random.bits();
        // x18 is macOS's.
        let mut all: Vec<u8> = (0..31).filter(|&n| n != 18).collect();
        for at in (1..all.len()).rev() {
            all.swap(at, random.below(at as u64 + 1) as usize);
        }
        let calls = random.below(3) == 0;
        let taken = |n: &u8| !(calls && *n == 30);
        let mut free = all.into_iter().filter(taken);
        let mut next = || free.next().unwrap_or_default();
        let (bases, counters) = ([next(), next()], [next(), next()]);
        // Now and then more than a plan keeps in host registers.
        let shared = match random.below(4) {
            0 => 8 + random.below(12),
            _ => 3 + random.below(4),
        } as usize;
        let pool: Vec<u8> = free.take(shared).collect();
        let mut block = Block {
            plain: &self.plain[kind as usize],
            memory: &self.memory[kind as usize],
            random,
            words: Vec::new(),
            jumps: Vec::new(),
            pool,
            bases,
            counters,
            untouched: [true; 2],
            calls,
            kind,
        };
        block.write();
        block.finish()
    }
}

/// Where a branch goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum To {
    Word(usize),
    /// The function behind the block.
    Function,
}

struct Block<'a> {
    plain: &'a [Group],
    memory: &'a [Group],
    random: Random,
    words: Vec<u32>,
    /// The branches whose targets are not in their words yet.
    jumps: Vec<(usize, To)>,
    /// The registers everything works on, X and V.
    pool: Vec<u8>,
    /// Those that point into the window, beside SP.
    bases: [u8; 2],
    /// Those that loops count down, the outer one first.
    counters: [u8; 2],
    /// Whether a counter still has the value it starts with.
    untouched: [bool; 2],
    calls: bool,
    kind: Kind,
}

const SP: u8 = 31;
const ZR: u32 = 31;

fn pick<'a>(random: &mut Random, groups: &'a [Group]) -> &'a Leaf {
    let mut at = random.below(groups.iter().map(|group| group.weight).sum());
    for group in groups {
        if at < group.weight {
            return group.leaves[random.below(group.leaves.len() as u64) as usize];
        }
        at -= group.weight;
    }
    unreachable!("the number is below the sum of the weights");
}

impl Block<'_> {
    fn one_in(&mut self, n: u64) -> bool {
        self.random.below(n) == 0
    }

    fn shared(&mut self) -> u32 {
        self.pool[self.random.below(self.pool.len() as u64) as usize].into()
    }

    fn base(&mut self) -> u8 {
        [self.bases[0], self.bases[1], SP][self.random.below(3) as usize]
    }

    fn jump(&mut self, word: u32, to: To) {
        self.jumps.push((self.words.len(), to));
        self.words.push(word);
    }

    /// A word of an encoding, on the shared registers.
    fn fill(&mut self, leaf: &Leaf) -> u32 {
        let mut word = self.random.word() & !(leaf.mask | leaf.loose) | leaf.value;
        for (_, low) in registers(leaf) {
            let n = if self.one_in(16) { ZR } else { self.shared() };
            word = word & !(31 << low) | n << low;
        }
        word
    }

    /// An instruction that goes on to the next one and leaves alone what holds the block together.
    /// None: no luck.
    fn try_plain(&mut self, wanted: impl Fn(&Inst) -> bool) -> Option<u32> {
        let leaf = pick(&mut self.random, self.plain);
        let mut word = self.fill(leaf);
        if leaf.group == "control/systemmove" {
            let reads = matches!(decode(leaf.value), Inst::Mrs { .. });
            let regs = [SysReg::NZCV, SysReg::FPSR, SysReg::FPCR];
            let reg = regs[self.random.below(if reads { 3 } else { 1 }) as usize];
            word = word & !0x000f_ffe0 | u32::from(reg.0) << 5 & 0x000f_ffe0;
        }
        let inst = decode(word);
        let (uses, defs) = (inst.uses().x, inst.defs().x);
        let own = self.pool.iter().fold(0, |all, n| all | 1u32 << n);
        let fits = untestable(&inst).is_none()
            && predictable(&inst)
            && on_chip(inst.need())
            && inst.flow() == Flow::Next
            && inst.access().is_none()
            && uses >> SP == 0
            && defs & !own == 0
            && wanted(&inst);
        fits.then_some(word)
    }

    fn plain(&mut self, wanted: impl Fn(&Inst) -> bool) {
        const NOP: u32 = 0xd503_201f;
        let word = (0..1000).find_map(|_| self.try_plain(&wanted));
        self.words.push(word.unwrap_or(NOP));
    }

    /// A branch that depends on flags or a register, without its target.
    fn condition(&mut self, on_flags: bool) -> u32 {
        let r = self.shared();
        let sf = (self.random.below(2) as u32) << 31;
        let other = (self.random.below(2) as u32) << 24;
        let bit = (self.random.below(32) as u32) << 19;
        match self.random.below(4) {
            2 if !on_flags => 0x3400_0000 | sf | other | r,
            3 if !on_flags => 0x3600_0000 | sf | other | bit | r,
            _ => 0x5400_0000 | self.random.below(14) as u32,
        }
    }

    /// To one of the next instructions.
    fn ahead(&mut self) -> To {
        To::Word(self.words.len() + 2 + self.random.below(6) as usize)
    }

    /// Something that sets flags, and what reads them.
    fn flags(&mut self) {
        self.plain(|inst| inst.defs().nzcv != 0);
        for _ in 0..[0, 0, 0, 1, 2][self.random.below(5) as usize] {
            self.plain(|_| true);
        }
        if self.one_in(2) {
            let (word, to) = (self.condition(true), self.ahead());
            self.jump(word, to);
        } else {
            self.plain(|inst| inst.uses().nzcv != 0);
        }
    }

    /// A few pieces that are run up to four times, `depth` other loops around them.
    fn round(&mut self, depth: usize) {
        const MOVZ: u32 = 0xd280_0000;
        const SUB: u32 = 0xd100_0400;
        const SUBS: u32 = 0xf100_0400;
        const CBNZ: u32 = 0xb500_0000;
        const B_NE: u32 = 0x5400_0001;
        const B_HI: u32 = 0x5400_0008;
        let c = u32::from(self.counters[depth]);
        // Each starts as a small number, which is good for one loop, and one that is not in another.
        let untouched = std::mem::take(&mut self.untouched[depth]);
        self.untouched[depth..].fill(false);
        if !untouched || !self.one_in(3) {
            let times = 1 + self.random.below(4) as u32;
            self.words.push(MOVZ | times << 5 | c);
        }
        let start = self.words.len();
        let on = c << 5 | c;
        let mut past_zero = false;
        for _ in 0..1 + self.random.below(4) {
            self.piece(depth + 1);
            if self.one_in(8) {
                // Another way back. The last one then goes by the borrow.
                past_zero = true;
                self.words.push(SUBS | on);
                self.jump(B_NE, To::Word(start));
            }
        }
        match self.random.below(4) {
            _ if past_zero => {
                self.words.push(SUBS | on);
                self.jump(B_HI, To::Word(start));
            }
            0 => {
                self.words.push(SUB | on);
                self.jump(CBNZ | c, To::Word(start));
            }
            1 => {
                self.words.push(SUBS | on);
                self.plain(|inst| inst.defs().nzcv == 0);
                self.jump(B_NE, To::Word(start));
            }
            n => {
                self.words.push(SUBS | on);
                self.jump(if n == 2 { B_NE } else { B_HI }, To::Word(start));
            }
        }
    }

    fn call(&mut self) {
        const BL: u32 = 0x9400_0000;
        const ADR: u32 = 0x1000_0000;
        const BLR: u32 = 0xd63f_0000;
        const BR: u32 = 0xd61f_0000;
        let at = self.shared();
        match self.random.below(4) {
            0 if self.calls => {
                self.jump(ADR | at, To::Function);
                self.words.push(BLR | at << 5);
            }
            1 => {
                let to = self.ahead();
                self.jump(ADR | at, to);
                self.words.push(BR | at << 5);
            }
            _ if self.calls => self.jump(BL, To::Function),
            _ => {
                let (word, to) = (self.condition(false), self.ahead());
                self.jump(word, to);
            }
        }
    }

    /// Makes an address in the window from a base, and says in which register it is.
    fn address(&mut self) -> u8 {
        const ADD_IMMEDIATE: u32 = 0x9100_0000;
        const ADD_EXTENDED: u32 = 0x8b20_6000;
        const ADRP: u32 = 0x9000_0000;
        let to = self.shared();
        let base = u32::from(self.base());
        let small = self.random.below(256) as u32;
        match self.random.below(4) {
            0 => {
                let index = self.index();
                let shift = self.random.below(4) as u32;
                let word = ADD_EXTENDED | index << 16 | shift << 10 | base << 5 | to;
                self.words.push(word);
            }
            1 | 2 => {
                // The window is eight pages of 4 KiB before the words, and has four.
                let page = 0u32.wrapping_sub(8 - self.random.below(4) as u32) & 0x1f_ffff;
                self.words
                    .push(ADRP | (page & 3) << 29 | page >> 2 << 5 | to);
                if !self.one_in(4) {
                    let within = self.random.below(4096 - 256) as u32;
                    self.words.push(ADD_IMMEDIATE | within << 10 | to << 5 | to);
                }
            }
            _ => self
                .words
                .push(ADD_IMMEDIATE | small << 10 | base << 5 | to),
        }
        to as u8
    }

    /// Makes a small number in a shared register.
    fn index(&mut self) -> u32 {
        // AND with 0x7f8 or 0xff.
        const MASKS: [u32; 2] = [0x927d_1c00, 0x9240_1c00];
        let (to, from) = (self.shared(), self.shared());
        let mask = MASKS[self.random.below(2) as usize];
        self.words.push(mask | from << 5 | to);
        to
    }

    /// An access to the window, or now and then past its end.
    fn access(&mut self) {
        const AND_16: u32 = 0x927c_ec00;
        let start = self.words.len();
        for _ in 0..100 {
            self.words.truncate(start);
            let leaf = pick(&mut self.random, self.memory);
            let mut word = self.fill(leaf);
            match leaf.group {
                "ldst/ldst_pos" => word &= !(0x3f << 16),
                "ldst/loadlit" => {
                    let at = WINDOW_AT + 4 * self.random.below(WINDOW_BYTES as u64 / 4 - 4);
                    let here = CODE_AT + 4 * self.words.len() as u64;
                    let offset = at.wrapping_sub(here) as u32 >> 2;
                    word = word & !0x00ff_ffe0 | offset << 5 & 0x00ff_ffe0;
                }
                _ => {}
            }
            let access = decode(word).access();
            let Some(access) = access else {
                continue;
            };
            // What is atomic must be inside 16 bytes, and pairs are aligned.
            let aligned = access.ordered;
            if leaf.group == "ldst/ldapstl_unscaled" || leaf.group == "ldst/ldapstl_simd" {
                word &= !(15 << 12);
            }
            let indexed = registers(leaf).any(|(name, _)| name == "Rm");
            if indexed {
                let index = if leaf.group.ends_with('p') && self.one_in(2) {
                    ZR
                } else {
                    self.index()
                };
                word = word & !(31 << 16) | index << 16;
            }
            if leaf.group != "ldst/loadlit" {
                let mut base = if self.one_in(3) {
                    self.address()
                } else {
                    self.base()
                };
                if aligned {
                    let to = self.shared();
                    // AND of SP is of ZR, so that one is copied first.
                    if base == SP {
                        self.words.push(0x9100_03e0 | to);
                        base = to as u8;
                    }
                    self.words.push(AND_16 | u32::from(base) << 5 | to);
                    base = to as u8;
                }
                word = word & !(31 << 5) | u32::from(base) << 5;
            }
            if !self.accepts(word) {
                continue;
            }
            if let Inst::Cas { size, rs, rn, .. } = decode(word)
                && self.one_in(2)
                && rs.0 < 31
                && rs != rn
            {
                // What is there, so that it is swapped.
                let load = 0x3940_0000 | size.log2() << 30;
                self.words
                    .push(load | u32::from(rn.0) << 5 | u32::from(rs.0));
            }
            self.words.push(word);
            return;
        }
        self.words.truncate(start);
    }

    /// Whether an access does what the architecture says and nothing to what holds the block together.
    fn accepts(&self, word: u32) -> bool {
        let inst = decode(word);
        if untestable(&inst).is_some() || !predictable(&inst) || !on_chip(inst.need()) {
            return false;
        }
        let (rn, wb, off) = match inst {
            Inst::Load { addr, .. }
            | Inst::Store { addr, .. }
            | Inst::VLoad { addr, .. }
            | Inst::VStore { addr, .. } => match addr {
                Addr::Imm { rn, wb, off } => (rn, wb, off),
                // An index that is the base is no small number.
                Addr::Reg { rn, rm, .. } if rn == rm => return false,
                Addr::Reg { rn, .. } => (rn, Wb::No, 0),
            },
            Inst::LoadPair { rn, wb, off, .. }
            | Inst::StorePair { rn, wb, off, .. }
            | Inst::VLoadPair { rn, wb, off, .. }
            | Inst::VStorePair { rn, wb, off, .. } => (rn, wb, off),
            // The amount they add may be of any alignment.
            _ if inst.defs().x >> SP != 0 => return false,
            _ => (Reg::ZR, Wb::No, 0),
        };
        if rn == Reg::SP && wb != Wb::No && off % 16 != 0 {
            return false;
        }
        let own = self.pool.iter().fold(0, |all, n| all | 1u32 << n);
        let base = self.bases.iter().fold(1 << SP, |all, n| all | 1u32 << n);
        let written_back = match rn {
            Reg::SP => 1 << SP,
            Reg(n) if n < 31 => 1 << n,
            _ => base,
        };
        inst.defs().x & !(own | base & written_back) == 0
    }

    /// Some instructions that belong together, with `depth` loops around them.
    fn piece(&mut self, depth: usize) {
        let accesses = if self.kind == Kind::Integer { 0 } else { 38 };
        match self.random.below(100) {
            n if n < accesses => self.access(),
            n if n < accesses + 10 => self.flags(),
            n if n < accesses + 17 => {
                let (word, to) = (self.condition(false), self.ahead());
                self.jump(word, to);
            }
            n if n < accesses + 18 => {
                const B: u32 = 0x1400_0000;
                let to = self.ahead();
                self.jump(B, to);
            }
            n if n < accesses + 24 => self.call(),
            n if n < accesses + 29 && depth < self.counters.len() => self.round(depth),
            n if n < accesses + 31 => {
                // A stack that grows and shrinks, and a pointer to it.
                let bytes = 16 * self.random.below(5) as u32;
                let to = self.shared();
                self.words.push(match self.random.below(3) {
                    0 => 0xd100_03ff | bytes << 10,
                    1 => 0x9100_03ff | bytes << 10,
                    _ => 0x9100_03e0 | bytes << 10 | to,
                });
            }
            n if n == accesses + 31 && matches!(self.kind, Kind::Float | Kind::Vector) => {
                // Another rounding, and ways to treat small numbers and NaNs: bits 26 to 22 of FPCR.
                const AND: u32 = 0x926a_1000;
                const MSR: u32 = 0xd51b_4400;
                let to = self.shared();
                self.words.extend([AND | to << 5 | to, MSR | to]);
            }
            _ => self.plain(|_| true),
        }
    }

    fn write(&mut self) {
        const B: u32 = 0x1400_0000;
        const RET: u32 = 0xd65f_03c0;
        const PUSH: u32 = 0xa9bf_7bfd;
        const POP: u32 = 0xa8c1_7bfd;
        let length = 4 + self.random.below(26) as usize;
        while self.words.len() < length {
            self.piece(0);
        }
        self.keep_jumps_inside(0);
        if !self.calls {
            return;
        }
        let end = self.words.len();
        self.words.push(B);
        let function = self.words.len();
        let frame = self.one_in(2) && self.kind != Kind::Integer;
        if frame {
            self.words.push(PUSH);
        }
        self.calls = false;
        for _ in 0..1 + self.random.below(3) {
            self.piece(usize::MAX);
        }
        self.keep_jumps_inside(function);
        if frame {
            self.words.push(POP);
        }
        self.words.push(RET);
        for (_, to) in &mut self.jumps {
            if *to == To::Function {
                *to = To::Word(function);
            }
        }
        self.jumps.push((end, To::Word(self.words.len())));
    }

    /// The branches since `start` go to the end of what there is at most.
    fn keep_jumps_inside(&mut self, start: usize) {
        let end = self.words.len();
        for (at, to) in &mut self.jumps {
            if let To::Word(to) = to
                && *at >= start
            {
                *to = (*to).min(end);
            }
        }
    }

    fn finish(mut self) -> Case {
        for &(at, to) in &self.jumps {
            let To::Word(to) = to else {
                continue;
            };
            let offset = (to as u32).wrapping_sub(at as u32);
            let word = &mut self.words[at];
            *word |= match *word >> 24 {
                // ADR, whose offset is in bytes.
                0x10 => offset << 5 & 0x00ff_ffe0,
                0x36 | 0x37 | 0xb6 | 0xb7 => (offset & 0x3fff) << 5,
                0x14 | 0x94 => offset & 0x03ff_ffff,
                _ => (offset & 0x7_ffff) << 5,
            };
        }
        let state = self.state();
        let mut memory = Box::new([0; WINDOW_BYTES]);
        for bytes in memory.as_chunks_mut::<8>().0 {
            *bytes = self.random.bits().to_le_bytes();
        }
        Case {
            words: self.words,
            state,
            memory,
        }
    }

    fn state(&mut self) -> State {
        let kind = self.kind;
        let random = &mut self.random;
        let float = matches!(kind, Kind::Float | Kind::Vector);
        let mut x = [(); 31].map(|()| match random.below(3) {
            0 => values::integer(random, 32) | random.bits() << 32,
            1 => values::integer(random, 32),
            _ => values::integer(random, 64),
        });
        let v = [(); 32].map(|()| {
            let sizes = [Size::S, Size::D, Size::H, Size::B];
            let size = sizes[random.below(if float { 4 } else { 2 }) as usize];
            let class = if float && size != Size::B && random.below(3) != 0 {
                Class::Fp(size)
            } else {
                Class::Int(size)
            };
            values::vector(random, class)
        });
        x[18] = 0;
        for n in self.counters {
            x[usize::from(n)] = 1 + random.below(3);
        }
        let mut place = |unit| {
            let at = if random.below(24) == 0 {
                WINDOW_BYTES as u64 - 1 - random.below(512)
            } else {
                4096 + random.below(8192)
            };
            WINDOW_AT + at / unit * unit
        };
        for n in self.bases {
            x[usize::from(n)] = place([16, 8, 1][usize::from(n) % 3]);
        }
        let sp = place(16);
        State {
            x,
            sp,
            pc: CODE_AT,
            nzcv: random.word() & 0xf000_0000,
            v,
            fpcr: if float { fpcr(random) } else { 0 },
            fpsr: 0,
        }
    }
}

/// One instruction of a run.
#[derive(Clone, Debug)]
pub struct Step {
    /// The instruction.
    pub word: u32,
    /// The registers before it.
    pub state: State,
    /// The memory before it.
    pub memory: Box<[u8; WINDOW_BYTES]>,
}

/// What a block did, one instruction at a time.
#[derive(Clone, Debug)]
pub struct Trace {
    /// The state before each instruction, if they were asked for.
    pub steps: Vec<Step>,
    /// How many instructions were done.
    pub length: u32,
    /// How it ended.
    pub outcome: Outcome,
    /// The registers at the end.
    pub state: State,
    /// The memory at the end.
    pub memory: Box<[u8; WINDOW_BYTES]>,
    /// Of the registers after every instruction, how the block ended, and the memory at the end.
    pub hash: u32,
}

/// The most instructions of a run. A block that takes more is not one to compare.
const MOST: u32 = 400;

/// What a store that faults may have written, which is not compared: this much at each end of the window.
const EDGE: usize = 64;

/// The part of the window's bytes that has to be the same after a run with this end.
#[must_use]
pub fn settled(outcome: Outcome, memory: &[u8; WINDOW_BYTES]) -> &[u8] {
    match outcome {
        Outcome::Fault { write: true, .. } => &memory[EDGE..WINDOW_BYTES - EDGE],
        _ => memory,
    }
}

/// The address an instruction accesses first. `None`: it accesses nothing.
pub(crate) fn reach(inst: &Inst, state: &State) -> Option<u64> {
    let read = |r: Reg| match r {
        Reg::SP => state.sp,
        Reg(n) => state.x.get(usize::from(n)).copied().unwrap_or(0),
    };
    let displaced = |rn: Reg, wb: Wb, off: i32| {
        let off = if wb == Wb::Post { 0 } else { off };
        read(rn).wrapping_add_signed(off.into())
    };
    inst.access()?;
    Some(match *inst {
        Inst::Load { addr, .. }
        | Inst::Store { addr, .. }
        | Inst::VLoad { addr, .. }
        | Inst::VStore { addr, .. } => match addr {
            Addr::Imm { rn, wb, off } => displaced(rn, wb, off),
            Addr::Reg { rn, rm, ext, shift } => {
                let index = match ext {
                    Extend::Uxtw => read(rm) & 0xffff_ffff,
                    Extend::Sxtw => i64::from(read(rm) as i32) as u64,
                    _ => read(rm),
                };
                read(rn).wrapping_add(index << shift)
            }
        },
        Inst::LoadPair { rn, wb, off, .. }
        | Inst::StorePair { rn, wb, off, .. }
        | Inst::VLoadPair { rn, wb, off, .. }
        | Inst::VStorePair { rn, wb, off, .. } => displaced(rn, wb, off),
        Inst::LoadLit { off, .. } | Inst::VLoadLit { off, .. } => {
            state.pc.wrapping_add_signed(off.into())
        }
        Inst::Cas { rn, .. }
        | Inst::CasPair { rn, .. }
        | Inst::Atomic { rn, .. }
        | Inst::VMulti { rn, .. }
        | Inst::VLane { rn, .. }
        | Inst::VLoadDup { rn, .. } => read(rn),
        // No other is in a block. This is no address of the window.
        _ => 0,
    })
}

/// Whether every machine does the same with an instruction. An access has to be to the window, or so near
/// that nothing else is there: elsewhere there may be something, and the block's own words are nobody's
/// data. An ordered access that crosses 16 bytes may fault or not. And FPCR has bits that not every CPU
/// has: they make floating point trap, or treat small numbers in other ways.
fn is_comparable(inst: &Inst, state: &State) -> bool {
    const NEAR: u64 = 4096;
    if let Inst::Msr {
        reg: SysReg::FPCR,
        rt: Reg(n),
    } = *inst
    {
        // AHP, DN, FZ, the rounding and FZ16. The upper half is ignored.
        const EVERYWHERE: u32 = 0x07c8_0000;
        let value = state.x.get(usize::from(n)).copied().unwrap_or(0) as u32;
        return value & !EVERYWHERE == 0;
    }
    let (Some(access), Some(at)) = (inst.access(), reach(inst, state)) else {
        return true;
    };
    let bytes = u64::from(access.bytes);
    at >= WINDOW_AT - NEAR
        && at <= WINDOW_AT + WINDOW_BYTES as u64 + NEAR
        && !(access.ordered && at % 16 + bytes > 16)
}

/// Runs a block one instruction at a time, and keeps the states between them if `keep` says so.
/// `None`: it takes too long, or machines may differ in an access it makes.
pub fn trace(machine: &mut dyn Machine, block: &Case, keep: bool) -> Option<Trace> {
    let (mut state, mut memory) = (block.state, block.memory.clone());
    let mut hash = Hash::default();
    let (mut steps, mut length) = (Vec::new(), 0);
    let outcome = loop {
        let index = state.pc.wrapping_sub(block.state.pc) / 4;
        let Some(&word) = block.words.get(index as usize) else {
            break Outcome::Done;
        };
        if length == MOST || !is_comparable(&decode(word), &state) {
            return None;
        }
        if keep {
            let memory = memory.clone();
            steps.push(Step {
                word,
                state,
                memory,
            });
        }
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut memory,
        };
        let outcome = machine.run(&[word], &mut state, &mut window);
        if outcome != Outcome::Done {
            break outcome;
        }
        length += 1;
        add_state(&mut hash, &state);
    };
    if outcome == Outcome::Endless {
        return None;
    }
    add_state(&mut hash, &state);
    let (kind, detail) = match outcome {
        Outcome::Done => (0, 0),
        Outcome::Undefined => (1, 0),
        Outcome::Fault { va, write } => (2 + u64::from(write), va),
        Outcome::Exception(syndrome) => (4, syndrome.into()),
        Outcome::Endless => (5, 0),
    };
    hash.add(kind);
    hash.add(detail);
    for bytes in settled(outcome, &memory).as_chunks::<8>().0 {
        hash.add(u64::from_le_bytes(*bytes));
    }
    Some(Trace {
        steps,
        length,
        outcome,
        state,
        memory,
        hash: hash.0 as u32,
    })
}

fn add_state(hash: &mut Hash, state: &State) {
    let State {
        x,
        sp,
        pc,
        nzcv,
        v,
        fpcr,
        fpsr,
    } = state;
    x.iter().for_each(|&x| hash.add(x));
    for &v in v {
        hash.add(v as u64);
        hash.add((v >> 64) as u64);
    }
    for n in [*sp, *pc, (*nzcv).into(), (*fpcr).into(), (*fpsr).into()] {
        hash.add(n);
    }
}

impl Trace {
    /// What each instruction changed, in lines, to lay beside what another machine tells of the block. The
    /// states were kept.
    #[must_use]
    pub fn tell(&self) -> String {
        let after = self.steps.iter().skip(1).map(|step| &step.state);
        let after = after.chain([&self.state]);
        let mut text = String::new();
        for (step, after) in self.steps.iter().zip(after) {
            let (word, pc) = (step.word, step.state.pc - CODE_AT);
            // Writing to a string does not fail.
            let _ = write!(text, "{pc:4x}: {word:08x} {}", decode(word));
            let State {
                x,
                sp,
                pc: _,
                nzcv,
                v,
                fpcr,
                fpsr,
            } = step.state;
            for n in (0..31).filter(|&n| x[n] != after.x[n]) {
                let _ = write!(text, " x{n}={:x}", after.x[n]);
            }
            for n in (0..32).filter(|&n| v[n] != after.v[n]) {
                let _ = write!(text, " v{n}={:x}", after.v[n]);
            }
            let others = [
                ("sp", sp, after.sp),
                ("nzcv", (nzcv >> 28).into(), (after.nzcv >> 28).into()),
                ("fpcr", fpcr.into(), after.fpcr.into()),
                ("fpsr", fpsr.into(), after.fpsr.into()),
            ];
            for (name, _, after) in others.into_iter().filter(|(_, a, b)| a != b) {
                let _ = write!(text, " {name}={after:x}");
            }
            text.push('\n');
        }
        let _ = writeln!(text, "{:x?} at {:x}", self.outcome, self.state.pc);
        text
    }
}

/// What the chip answered to the blocks of a kind: [`Trace::hash`] of each, or 0 for one that is not to
/// be compared.
///
/// # Errors
/// Where the file is not one of these answers, or the blocks are no longer made as they were.
pub fn recording(maker: &Maker, kind: Kind) -> io::Result<Vec<u32>> {
    let mut rest: &[u8] = include_bytes!("../answers/blocks.bin");
    let bad = || io::Error::other("not a file of answers to blocks");
    let mut take = |bytes| rest.split_off(..bytes).ok_or_else(bad);
    for one in Kind::ALL {
        let mark = u64::from_le_bytes(take(8)?.try_into().map_err(io::Error::other)?);
        let answers = take(4 * one.blocks() as usize)?;
        if one != kind {
            continue;
        }
        if mark != maker.mark(kind) {
            let text = format!("the blocks of {kind:?} changed since the recording: record again");
            return Err(io::Error::other(text));
        }
        let answers = answers.as_chunks().0.iter();
        return Ok(answers.map(|&bytes| u32::from_le_bytes(bytes)).collect());
    }
    Err(bad())
}

/// The file of answers, from those to each kind's blocks.
#[must_use]
pub fn file(maker: &Maker, answers: &[Vec<u32>; 6]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (kind, answers) in Kind::ALL.iter().zip(answers) {
        bytes.extend(maker.mark(*kind).to_le_bytes());
        bytes.extend(answers.iter().flat_map(|answer| answer.to_le_bytes()));
    }
    bytes
}

impl Maker {
    /// A hash of the first blocks of a kind, which tells whether they are still made as they were.
    fn mark(&self, kind: Kind) -> u64 {
        let mut hash = Hash::default();
        for number in 0..200 {
            hash.add(self.block(kind, number).hash());
        }
        hash.0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    static MAKER: LazyLock<Maker> = LazyLock::new(|| {
        static TABLE: LazyLock<Table> = LazyLock::new(Table::new);
        Maker::new(&TABLE)
    });

    #[test]
    fn the_recording_is_of_the_blocks_as_they_are_made_now() {
        for kind in Kind::ALL {
            let answers = recording(&MAKER, kind).unwrap();
            assert_eq!(answers.len(), kind.blocks() as usize);
            let compared = answers.iter().filter(|answer| **answer != 0).count();
            assert!(compared * 5 > answers.len() * 4, "{kind:?}: {compared}");
        }
    }

    /// Whatever a block has in it, it is defined, and stays inside but for calls through a register.
    #[test]
    fn blocks_have_loops_calls_and_flags_and_no_way_out() {
        let (mut back, mut calls, mut conditions, mut accesses) = (0, 0, 0, 0);
        for kind in Kind::ALL {
            for number in 0..300 {
                let words = MAKER.block(kind, number).words;
                assert!((4..80).contains(&words.len()), "{} words", words.len());
                for (at, &word) in (0..).zip(&words) {
                    let inst = decode(word);
                    assert_ne!(inst, Inst::Undefined(word));
                    let (Flow::Jump(offset) | Flow::Cond(offset) | Flow::Call(offset)) =
                        inst.flow()
                    else {
                        calls += u32::from(inst.flow() == Flow::CallReg);
                        conditions += u32::from(inst.uses().nzcv != 0);
                        accesses += u32::from(inst.access().is_some());
                        continue;
                    };
                    let to = at + offset / 4;
                    assert!((0..=words.len() as i64).contains(&to), "{kind:?} {number}");
                    back += u32::from(offset < 0);
                    calls += u32::from(matches!(inst.flow(), Flow::Call(_)));
                }
            }
        }
        let counts = [back, calls, conditions, accesses];
        assert!(counts.iter().all(|&count| count > 300), "{counts:?}");
    }
}
