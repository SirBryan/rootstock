//! Cases: an instruction with registers and memory chosen for it, the same ones on every run.
//!
//! A case is made from its encoding in Arm's table and its number, and from nothing else. So a
//! recording holds only what the chip answered. A change to how cases are made asks for a new
//! recording: [`Case::hash`] tells.

use a64::{
    Addr, Auth, ExcOp, Extend, Flow, Fp2Op, HintOp, Inst, Mask, Reg, Size, SysOp, SysReg, V3LongOp,
    V3Op, Wb, decode,
};

use crate::block::reach;
use crate::random::Random;
use crate::table::Leaf;
use crate::values::{self, Class, Pair};
use crate::{CODE_AT, State, WINDOW_AT, WINDOW_BYTES};

/// Words, and the state and memory they start from.
#[derive(Clone, Debug)]
pub struct Case {
    /// One instruction, or a short sequence.
    pub words: Vec<u32>,
    /// The registers before.
    pub state: State,
    /// The window's bytes before.
    pub memory: Box<[u8; WINDOW_BYTES]>,
}

/// Why an instruction has no cases. A user process cannot run it, or not twice alike.
#[must_use]
pub fn untestable(inst: &Inst) -> Option<&'static str> {
    Some(match *inst {
        Inst::Undefined(_) => "undefined",
        Inst::Sve(_) | Inst::Sme(_) | Inst::Amx(_) => "not decoded",
        Inst::Exc { op, .. } if op != ExcOp::Brk => "leaves the process",
        Inst::Eret { .. } | Inst::Drps => "leaves the process",
        Inst::Hint {
            op: HintOp::Wfe | HintOp::Wfi,
            ..
        }
        | Inst::WaitUntil { .. } => "waits",
        Inst::MsrImm { .. } => "needs EL1",
        Inst::Msr { reg, .. } | Inst::Mrs { reg, .. }
            if ![SysReg::NZCV, SysReg::FPCR, SysReg::FPSR].contains(&reg) =>
        {
            "a system register"
        }
        Inst::Sys { op, .. } if !USER_OPS.contains(&op) => "needs EL1",
        Inst::Sysl { .. } => "needs EL1",
        Inst::Pac { .. }
        | Inst::Pacga { .. }
        | Inst::LoadAuth { .. }
        | Inst::BranchReg {
            auth: Auth::With { .. },
            ..
        } => "depends on secret keys",
        _ => return None,
    })
}

/// DC CVAC, CVAU, CVAP, CIVAC, ZVA and IC IVAU: what EL0 may do.
const USER_OPS: [SysOp; 6] = [
    SysOp::new(3, 7, 10, 1),
    SysOp::new(3, 7, 11, 1),
    SysOp::new(3, 7, 12, 1),
    SysOp::new(3, 7, 14, 1),
    SysOp::new(3, 7, 4, 1),
    SysOp::new(3, 7, 5, 1),
];

/// Whether the architecture says what the instruction does with these registers: a write-back of a
/// register that is loaded or stored too, or a pair loaded into one register, may do anything. x18
/// is left out besides, since macOS clears it at any time.
pub(crate) fn predictable(inst: &Inst) -> bool {
    let written_back = |rn: Reg, wb: Wb, data: &[Reg]| wb != Wb::No && data.contains(&rn);
    let base = |addr: Addr| match addr {
        Addr::Imm { rn, wb, .. } => (rn, wb),
        Addr::Reg { rn, .. } => (rn, Wb::No),
    };
    // A branch to itself never ends.
    if matches!(inst.flow(), Flow::Jump(0) | Flow::Cond(0) | Flow::Call(0)) {
        return false;
    }
    if (inst.uses().x | inst.defs().x) & 1 << 18 != 0 {
        return false;
    }
    !match *inst {
        Inst::Load { rt, addr, .. } | Inst::Store { rt, addr, .. } => {
            let (rn, wb) = base(addr);
            written_back(rn, wb, &[rt])
        }
        Inst::LoadPair {
            rt, rt2, rn, wb, ..
        } => rt == rt2 || written_back(rn, wb, &[rt, rt2]),
        Inst::StorePair {
            rt, rt2, rn, wb, ..
        } => written_back(rn, wb, &[rt, rt2]),
        Inst::VLoadPair { vt, vt2, .. } => vt == vt2,
        Inst::LoadExPair { rt, rt2, .. } => rt == rt2,
        Inst::StoreEx { rs, rt, rn, .. } => rs == rt || rs == rn,
        Inst::StoreExPair {
            rs, rt, rt2, rn, ..
        } => rs == rt || rs == rt2 || rs == rn,
        _ => false,
    }
}

/// How the vector registers of an instruction are read.
fn class(inst: &Inst) -> Class {
    let named = |name: &str, size| match name.strip_prefix("bf").or(name.strip_prefix('f')) {
        Some(_) => Class::Fp(size),
        None => Class::Int(size),
    };
    let up = |size: Size| Size::of(size.log2() + 1);
    match *inst {
        Inst::V3 { op, esz, .. } | Inst::VElem { op, esz, .. } => {
            use V3Op::*;
            match op {
                Sdot | Udot | Usdot | Sudot | Smmla | Ummla | Usmmla => Class::Int(Size::B),
                Fmlal | Fmlal2 | Fmlsl | Fmlsl2 => Class::Fp(Size::H),
                // The upper half of a single is a BFloat16.
                Bfdot | Bfmmla | Bfmlalb | Bfmlalt => Class::Fp(Size::S),
                _ => named(op.name(), esz),
            }
        }
        Inst::V3Long { op, esz, .. } | Inst::VElemLong { op, esz, .. } => {
            use V3LongOp::*;
            match op {
                Addhn | Raddhn | Subhn | Rsubhn => Class::Int(up(esz)),
                _ => Class::Int(esz),
            }
        }
        Inst::V2 { op, esz, .. } => match op.name() {
            "scvtf" | "ucvtf" => Class::Int(esz),
            name => named(name, esz),
        },
        Inst::VNarrow { op, esz, .. } => named(op.name(), up(esz)),
        Inst::VAcross { op, esz, .. } => named(op.name(), esz),
        Inst::VPair { op, esz, .. } => named(op.name(), esz),
        Inst::VShift { esz, .. } | Inst::VShiftLong { esz, .. } | Inst::Shll { esz, .. } => {
            Class::Int(esz)
        }
        Inst::VShiftNarrow { esz, .. } => Class::Int(up(esz)),
        Inst::VFixed { to_int, esz, .. } => {
            if to_int {
                Class::Fp(esz)
            } else {
                Class::Int(esz)
            }
        }
        Inst::Fcvtl { esz, .. }
        | Inst::Fcmla { esz, .. }
        | Inst::FcmlaElem { esz, .. }
        | Inst::Fcadd { esz, .. } => Class::Fp(esz),
        Inst::FpToInt { size, .. }
        | Inst::Fp1 { size, .. }
        | Inst::Fp2 { size, .. }
        | Inst::Fp3 { size, .. }
        | Inst::Fcmp { size, .. }
        | Inst::FcmpZero { size, .. }
        | Inst::Fccmp { size, .. }
        | Inst::Fcsel { size, .. } => Class::Fp(size),
        Inst::Fcvt { from, .. } => Class::Fp(from),
        Inst::Fjcvtzs { .. } => Class::Fp(Size::D),
        Inst::Bfcvt { .. } => Class::Fp(Size::S),
        // Indices within reach of up to four registers.
        Inst::VTable { .. } => Class::Int(Size::B),
        _ => Class::Int(Size::D),
    }
}

fn is_float(inst: &Inst) -> bool {
    match *inst {
        Inst::V2 { op, .. } => matches!(op.name(), "scvtf" | "ucvtf") || op.name().starts_with('f'),
        Inst::IntToFp { .. } | Inst::VFixed { .. } => true,
        _ => matches!(class(inst), Class::Fp(_)),
    }
}

/// Gives an FP operation the numbers of one of its hard cases, in every lane.
fn relate(inst: &Inst, state: &mut State, random: &mut Random) {
    let (size, pair, vn, vm, va) = match *inst {
        Inst::Fp2 {
            op, size, vn, vm, ..
        } => {
            let pair = match op {
                Fp2Op::Mul | Fp2Op::Nmul => Pair::Product,
                Fp2Op::Div => Pair::Quotient,
                _ => Pair::Sum,
            };
            (size, pair, vn, vm, None)
        }
        Inst::Fp3 {
            size, vn, vm, va, ..
        } => (size, Pair::Product, vn, vm, Some(va)),
        Inst::V3 {
            op,
            esz,
            vd,
            vn,
            vm,
            ..
        } if matches!(class(inst), Class::Fp(size) if size == esz) => match op {
            V3Op::Fmul | V3Op::Fmulx => (esz, Pair::Product, vn, vm, None),
            V3Op::Fdiv => (esz, Pair::Quotient, vn, vm, None),
            V3Op::Fmla | V3Op::Fmls => (esz, Pair::Product, vn, vm, Some(vd)),
            _ => (esz, Pair::Sum, vn, vm, None),
        },
        Inst::Fcmp { size, vn, vm, .. } | Inst::Fccmp { size, vn, vm, .. } => {
            (size, Pair::Sum, vn, vm, None)
        }
        _ => return,
    };
    let [vn, vm] = [vn, vm].map(|v| usize::from(v.0));
    let sum = va.map(|va| usize::from(va.0));
    let mask = u64::MAX >> (64 - size.bits());
    for lane in 0..128 / size.bits() {
        let shift = lane * size.bits();
        let get = |state: &State, v: usize| (state.v[v] >> shift) as u64 & mask;
        let set = |state: &mut State, v: usize, value: u64| {
            let rest = state.v[v] & !(u128::from(mask) << shift);
            state.v[v] = rest | u128::from(value) << shift;
        };
        let n = get(state, vn);
        match sum {
            // A sum with the product that cancels it, or a product that underflows.
            Some(va) if random.below(3) != 0 => {
                let a = values::product(random, size, n, get(state, vm));
                set(state, va, a);
            }
            _ => {
                let m = values::partner(random, size, pair, n);
                set(state, vm, m);
            }
        }
    }
}

/// FPCR's rounding modes, FZ16, FZ, DN and AHP.
pub(crate) fn fpcr(random: &mut Random) -> u32 {
    const FZ16: u32 = 1 << 19;
    const FZ: u32 = 1 << 24;
    const DN: u32 = 1 << 25;
    const AHP: u32 = 1 << 26;
    let rounding = (random.below(4) as u32) << 22;
    match random.below(13) {
        0..6 => 0,
        6 | 7 => rounding,
        8 => FZ,
        9 => DN,
        10 => FZ16 | rounding,
        11 => AHP | rounding,
        _ => random.word() & (FZ16 | FZ | DN | AHP) | rounding,
    }
}

impl Case {
    /// Case `number` of an encoding, or `None` where chance made it one that has no answer.
    #[must_use]
    pub fn new(leaf: &Leaf, number: u32) -> Option<Case> {
        let mut random = Random(u64::from(leaf.value) << 32 | u64::from(number));
        random.bits();
        let word = random.word() & !(leaf.mask | leaf.loose) | leaf.value;
        Case::of(leaf, word, random)
    }

    /// The same, but for an access that goes to the window through a register: it is over the end of a page of
    /// 4 KiB, or if that can't be, just before it.
    #[must_use]
    pub fn over_an_edge(leaf: &Leaf, number: u32) -> Option<Case> {
        let mut case = Case::new(leaf, number)?;
        let insts = case.words.iter().map(|&word| decode(word));
        let inst = insts.max_by_key(|inst| inst.access().map(|access| access.bytes))?;
        let access = inst.access()?;
        let bytes = u64::from(access.bytes.max(1));
        let at = reach(&inst, &case.state)?;
        let mut random = Random(u64::from(number));
        random.bits();
        let before = if access.ordered {
            bytes.next_power_of_two()
        } else {
            1 + random.below(bytes)
        };
        let by = (WINDOW_AT + 4096 * (1 + random.below(3)) - before).wrapping_sub(at);
        for base in 0..32 {
            let mut moved = case.state;
            let by = if base == 31 { by & !15 } else { by };
            let register = moved.x.get_mut(base).unwrap_or(&mut moved.sp);
            *register = register.wrapping_add(by);
            if by != 0 && reach(&inst, &moved) == Some(at.wrapping_add(by)) {
                case.state = moved;
                break;
            }
        }
        Some(case)
    }

    /// Makes the case of a floating-point operation one with FPCR.FZ set and numbers that are denormal, or whose result is or nearly is.
    /// `None` for any other.
    pub(crate) fn flushed(mut self, random: &mut Random) -> Option<Case> {
        const FZ: u32 = 1 << 24;
        let inst = decode(*self.words.last()?);
        if !is_float(&inst) {
            return None;
        }
        let state = &mut self.state;
        let others = if random.below(4) == 0 { !0 } else { 3 << 22 };
        state.fpcr = FZ | fpcr(random) & others;
        state.fpsr = 0;
        if let Class::Fp(size) = class(&inst)
            && size != Size::B
        {
            for v in &mut state.v {
                *v = (0..128 / size.bits()).fold(0, |value, lane| {
                    value | u128::from(values::tiny(random, size)) << (lane * size.bits())
                });
            }
            if random.below(2) == 0 {
                relate(&inst, state, random);
            }
        }
        Some(self)
    }

    /// A case for one word of an encoding, or `None` as for [`Case::new`].
    pub(crate) fn of(leaf: &Leaf, mut word: u32, mut random: Random) -> Option<Case> {
        // Of all the registers and operations these can name, a user process has few.
        match leaf.name {
            "MRS_RS_systemmove" | "MSR_SR_systemmove" => {
                let regs = [SysReg::NZCV, SysReg::FPCR, SysReg::FPSR];
                let reg = regs[random.below(3) as usize];
                word = word & !0x000f_ffe0 | u32::from(reg.0) << 5 & 0x000f_ffe0;
            }
            "SYS_CR_systeminstrs" => {
                let op = USER_OPS[random.below(USER_OPS.len() as u64) as usize];
                word = word & !0x0007_ffe0 | u32::from(op.0) << 5;
            }
            // For some larger numbers macOS ends the process without a signal.
            "BRK_EX_exception" => word &= !0x001f_e000,
            // A literal is within a megabyte, and so is the window: aim at it, or across its end.
            _ if leaf.group == "ldst/loadlit" => {
                let at = if random.below(8) == 0 {
                    WINDOW_AT + WINDOW_BYTES as u64 - 4 * random.below(4)
                } else {
                    WINDOW_AT + 4 * random.below(WINDOW_BYTES as u64 / 4)
                };
                let offset = at.wrapping_sub(CODE_AT) as u32 >> 2;
                word = word & !0x00ff_ffe0 | offset << 5 & 0x00ff_ffe0;
            }
            _ => {}
        }
        let inst = decode(word);
        if untestable(&inst).is_some() || !predictable(&inst) {
            return None;
        }

        let class = class(&inst);
        let mut state = State {
            x: [(); 31].map(|()| values::integer(&mut random, 64)),
            sp: WINDOW_AT + WINDOW_BYTES as u64 / 2,
            pc: CODE_AT,
            nzcv: random.word() & 0xf000_0000,
            v: [(); 32].map(|()| values::vector(&mut random, class)),
            fpcr: if is_float(&inst) {
                fpcr(&mut random)
            } else {
                0
            },
            // Bits already set must stay.
            fpsr: if random.below(4) == 0 { 0x0800_009f } else { 0 },
        };
        // The half of a register a 32-bit form ignores is not always the sign's.
        if random.below(2) == 0 {
            for x in &mut state.x {
                *x = values::integer(&mut random, 32) | random.bits() << 32;
            }
        }
        if is_float(&inst) && random.below(3) == 0 {
            relate(&inst, &mut state, &mut random);
        }
        state.x[18] = 0;
        let mut memory = Box::new([0; WINDOW_BYTES]);
        for bytes in memory.as_chunks_mut::<8>().0 {
            *bytes = random.bits().to_le_bytes();
        }
        let words = exclusive(word, &inst, &mut random);
        let mut case = Case {
            words,
            state,
            memory,
        };
        case.place(&inst, &mut random).then_some(case)
    }

    /// Chooses the registers an address or a branch target comes from. False where the registers
    /// the instruction names leave no choice.
    fn place(&mut self, inst: &Inst, random: &mut Random) -> bool {
        let x = &mut self.state.x;
        match *inst {
            Inst::Msr { reg, rt } => {
                let value = match reg {
                    SysReg::FPCR => fpcr(random).into(),
                    SysReg::FPSR => random.bits() & 0x0800_009f,
                    _ => random.bits() & 0xf000_0000,
                };
                return set(&mut self.state, rt, value);
            }
            Inst::Sys { rt, .. } => {
                let at = WINDOW_AT + random.below(WINDOW_BYTES as u64);
                return set(&mut self.state, rt, at);
            }
            Inst::BranchReg { rn, .. } => {
                // Past the words, or into the window: where it lands ends the case.
                let to = CODE_AT + 4 + 4 * random.below(1000);
                return set(&mut self.state, rn, to);
            }
            // Every bit that a signature may take, both ways. The answers are for 47-bit addresses, as
            // macOS has them.
            Inst::Xpac { rd, .. } => return set(&mut self.state, rd, random.bits()),
            Inst::Cbz { rt, .. } | Inst::Tbz { rt, .. } if rt != Reg::ZR => {
                if random.below(2) == 0 {
                    x[usize::from(rt.0)] = [0, 1 << 32, 1][random.below(3) as usize];
                }
                return true;
            }
            _ => {}
        }
        let Some(access) = inst.access() else {
            return true;
        };
        let bytes = u64::from(access.bytes.max(1));
        let end = WINDOW_AT + WINDOW_BYTES as u64;
        let at = if random.below(8) == 0 {
            // Partly or wholly outside.
            let past = random.below(2 * bytes) + 1;
            if random.below(4) == 0 {
                WINDOW_AT - past
            } else {
                end - bytes + past
            }
        } else {
            WINDOW_AT + 64 + random.below(WINDOW_BYTES as u64 - 256)
        };
        // Any access may be unaligned. One that is atomic or ordered then faults if it leaves its 16
        // bytes, and an exclusive always: that is worth a few cases.
        let leaves = access.ordered && at % 16 + bytes > 16 && random.below(16) != 0;
        let at = if leaves || random.below(2) == 0 {
            let unit = if access.bytes == 32 {
                16
            } else {
                bytes.next_power_of_two().min(16)
            };
            at / unit * unit
        } else {
            at
        };
        let (rn, off) = match *inst {
            Inst::Load { addr, .. }
            | Inst::Store { addr, .. }
            | Inst::VLoad { addr, .. }
            | Inst::VStore { addr, .. } => match addr {
                Addr::Imm { rn, wb, off } => (rn, if wb == Wb::Post { 0 } else { off.into() }),
                Addr::Reg { rn, rm, ext, shift } => {
                    if rn == rm {
                        return false;
                    }
                    let bits = [12, 32, 64][random.below(3) as usize];
                    let index = values::integer(random, bits);
                    if rm != Reg::ZR {
                        x[usize::from(rm.0)] = index;
                    }
                    let index = if rm == Reg::ZR { 0 } else { index };
                    let extended = match ext {
                        Extend::Uxtw => i64::from(index as u32),
                        Extend::Sxtw => i64::from(index as i32),
                        _ => index as i64,
                    };
                    (rn, extended << shift)
                }
            },
            Inst::LoadPair { rn, wb, off, .. }
            | Inst::StorePair { rn, wb, off, .. }
            | Inst::VLoadPair { rn, wb, off, .. }
            | Inst::VStorePair { rn, wb, off, .. } => {
                (rn, if wb == Wb::Post { 0 } else { off.into() })
            }
            Inst::LoadEx { rn, .. }
            | Inst::StoreEx { rn, .. }
            | Inst::LoadExPair { rn, .. }
            | Inst::StoreExPair { rn, .. }
            | Inst::Cas { rn, .. }
            | Inst::CasPair { rn, .. }
            | Inst::Atomic { rn, .. }
            | Inst::Load64 { rn, .. }
            | Inst::Store64 { rn, .. }
            | Inst::Store64Status { rn, .. }
            | Inst::VMulti { rn, .. }
            | Inst::VLane { rn, .. }
            | Inst::VLoadDup { rn, .. }
            | Inst::StoreTag { rn, .. }
            | Inst::LoadTag { rn, .. }
            | Inst::TagBulk { rn, .. }
            | Inst::StoreTagPair { rn, .. } => (rn, 0),
            // A literal's address is the word's own.
            _ => return true,
        };
        let base = at.wrapping_sub(off as u64);
        // SP must be aligned where it is a base.
        let base = if rn == Reg::SP { base & !15 } else { base };
        if !set(&mut self.state, rn, base) {
            return false;
        }
        self.meet(inst, base.wrapping_add(off as u64), random);
        true
    }

    /// Makes a compare-and-swap find what it compares with, half the time.
    fn meet(&mut self, inst: &Inst, at: u64, random: &mut Random) {
        let (size, regs) = match *inst {
            Inst::Cas { size, rs, .. } => (size, vec![rs]),
            Inst::CasPair { size, rs, .. } => (size, vec![rs, Reg(rs.0 + 1)]),
            _ => return,
        };
        if random.below(2) == 0 {
            return;
        }
        let bytes = size.bytes() as usize;
        for (i, r) in regs.iter().enumerate() {
            let value = if r.0 < 31 {
                self.state.x[usize::from(r.0)]
            } else {
                0
            };
            let offset = at.wrapping_sub(WINDOW_AT) as usize;
            let offset = offset.wrapping_add(i * bytes);
            if let Some(to) = self.memory.get_mut(offset..offset.wrapping_add(bytes)) {
                to.copy_from_slice(&value.to_le_bytes()[..bytes]);
            }
        }
    }

    /// A hash of all it holds.
    #[must_use]
    pub fn hash(&self) -> u64 {
        let mut hash = Hash::default();
        self.words.iter().for_each(|&w| hash.add(w.into()));
        let State {
            x,
            sp,
            pc,
            nzcv,
            v,
            fpcr,
            fpsr,
        } = self.state;
        x.iter().for_each(|&x| hash.add(x));
        v.iter().for_each(|&v| {
            hash.add(v as u64);
            hash.add((v >> 64) as u64);
        });
        for n in [sp, pc, nzcv.into(), fpcr.into(), fpsr.into()] {
            hash.add(n);
        }
        self.memory
            .as_chunks::<8>()
            .0
            .iter()
            .for_each(|b| hash.add(u64::from_le_bytes(*b)));
        hash.0
    }
}

/// The words of a case for `word`. A store-exclusive does nothing alone, so most have the load of
/// the same address and size before them, and some of those a CLREX between.
fn exclusive(word: u32, inst: &Inst, random: &mut Random) -> Vec<u32> {
    const CLREX: u32 = 0xd503_3f5f;
    const RS: u32 = 31 << 16;
    const RT2: u32 = 31 << 10;
    if !matches!(inst, Inst::StoreEx { .. } | Inst::StoreExPair { .. }) || random.below(4) == 0 {
        return vec![word];
    }
    // Two registers the store has no use for.
    let taken = inst.uses().x | inst.defs().x | 1 << 18;
    let mut free = (0..31).filter(|n| taken >> n & 1 == 0);
    let (Some(rt), Some(rt2)) = (free.next(), free.next()) else {
        return vec![word];
    };
    let rt2 = match inst {
        Inst::StoreExPair { .. } => rt2 << 10,
        _ => RT2,
    };
    let load = word & !(RT2 | 31) | 1 << 22 | RS | rt2 | rt;
    if random.below(6) == 0 {
        vec![load, CLREX, word]
    } else {
        vec![load, word]
    }
}

/// A 64-bit hash of numbers, to tell whether two sides mean the same cases.
#[derive(Clone, Copy, Default, Debug)]
pub struct Hash(pub u64);
impl Hash {
    /// Adds a number.
    pub fn add(&mut self, n: u64) {
        self.0 = Random(self.0 ^ n).bits();
    }
}

fn set(state: &mut State, r: Reg, value: u64) -> bool {
    match r {
        Reg::SP => state.sp = value,
        Reg::ZR => return false,
        Reg(n) => state.x[usize::from(n)] = value,
    }
    true
}

/// The registers an instruction may change, for checking that a run changed no other.
#[must_use]
pub fn may_change(words: &[u32]) -> Mask {
    words
        .iter()
        .map(|&w| decode(w).defs())
        .fold(Mask::default(), |all, one| all | one)
}
