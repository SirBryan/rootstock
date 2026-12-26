//! What becomes of each word.
//!
//! What is [`Fate::Same`] is said here by name, instruction by instruction, and the rest is
//! [`Fate::Trap`]: a word that nobody thought of never runs by accident.

use a64::{
    Addr, Auth, BarrierOp, BranchOp, ExcOp, Fill, FlagOp, Inst, Lanes, Need, Order, Reg, Size,
    SysOp, SysReg, V3Op, Wb, decode,
};

use crate::asm;
use crate::bodies::{self, Atomic, Swap};
use crate::kernel::{self, Kernel};
use crate::stub::Stub;

/// What becomes of a word in the copy that runs.
#[derive(Clone, Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "a fate is looked at once and thrown away, and nothing here can allocate"
)]
pub enum Fate {
    /// It stays: this CPU does what the guest's would.
    Same,
    /// Another word does the same.
    Word(u32),
    /// A branch to a stub.
    Stub(Stub),
    /// An undefined word: it is done by other means, or is undefined for the guest too.
    Trap,
}

/// What of the guest the fate of a word depends on.
#[derive(Clone, Copy, Debug)]
pub struct Guest {
    pub thread: Thread,
    /// Whether pointers to code have a tag in their top byte, which XPACI then leaves alone.
    pub code_tags: Tags,
    /// The same for pointers to data, and XPACD.
    pub data_tags: Tags,
    /// For code of EL1: what it has beyond a program.
    pub kernel: Option<Kernel>,
}

/// Which half of the addresses has tags: TBI0 and TBI1 of TCR_EL1, with TBID for code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tags {
    pub low: bool,
    pub high: bool,
}

/// Where the guest's TPIDR_EL0 is, as stubs use the CPU's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thread {
    /// In the save area, at [`save::THREAD`](crate::save::THREAD).
    Memory,
    /// In the CPU's TPIDRRO_EL0, which only EL1 can write.
    ReadOnly,
}

/// Whether the word number `at` of these, an XPAC, only serves to find out if an AUT has failed: `AUT a`, `MOV b, a`,
/// `XPAC b`, `CMP a, b`, as compilers write it for CPUs whose AUT gives a wrong pointer instead of an exception. No AUT
/// fails here, so a `NOP` in its place lets the comparison find what it should.
///
/// `words` are those of a page. It is not taken for such a check if a branch among them goes into the middle of it, or if
/// it is not on the page as a whole.
#[must_use]
pub fn is_check(words: &[u32], at: usize) -> bool {
    let Some(&[check, copy, strip, compare]) = at
        .checked_sub(2)
        .and_then(|first| words.get(first..)?.first_chunk())
    else {
        return false;
    };
    let (
        Inst::Pac {
            auth: true, rd: a, ..
        },
        Inst::Xpac { rd: b, .. },
    ) = (decode(check), decode(strip))
    else {
        return false;
    };
    let is_check = a != b
        && a.0 < 31
        && b.0 < 31
        && copy == asm::mov(true, b, a)
        && compare == asm::cmp(Size::D, false, a, b);
    let middle = at - 1..=at + 1;
    let into_it = |(n, &word): (usize, &u32)| {
        goes(word)
            .and_then(|by| n.checked_add_signed(by / 4))
            .is_some_and(|to| middle.contains(&to))
    };
    is_check && !words.iter().enumerate().any(into_it)
}

/// How far a branch goes whose word says that, in bytes.
fn goes(word: u32) -> Option<isize> {
    match decode(word) {
        Inst::B { off } | Inst::Bl { off } => Some(off as isize),
        Inst::BCond { off, .. } | Inst::Cbz { off, .. } | Inst::Tbz { off, .. } => {
            Some(off as isize)
        }
        _ => None,
    }
}

/// The fate of `word`, in a program or in a kernel.
#[must_use]
pub fn vet(word: u32, guest: &Guest) -> Fate {
    let inst = decode(word);
    if let Some(kernel) = &guest.kernel
        && let Some(fate) = kernel::vet(word, &inst, kernel)
    {
        return fate;
    }
    if stays(&inst, word) {
        return Fate::Same;
    }
    match inst {
        Inst::Pac { hint: false, .. } => Fate::Word(asm::NOP),
        Inst::Xpac { data, rd, .. } => {
            let tags = if data {
                guest.data_tags
            } else {
                guest.code_tags
            };
            if rd == Reg::ZR {
                Fate::Word(asm::NOP)
            } else {
                Fate::Stub(bodies::strip(rd, tags))
            }
        }
        Inst::Pacga { rd: Reg::ZR, .. } => Fate::Word(asm::NOP),
        Inst::Pacga { rd, rn, rm } => {
            // SP as a modifier has no place in the checksum's operands.
            if rm == Reg::SP {
                Fate::Trap
            } else {
                Fate::Stub(bodies::mix(&inst, rd, rn, rm))
            }
        }
        Inst::BranchReg {
            op,
            rn,
            auth: Auth::With { .. },
        } => Fate::Word(asm::branch_register(op, rn)),
        Inst::LoadAuth {
            rt, rn, wb, off, ..
        } => load_auth(&inst, rt, rn, wb, off),
        Inst::Load {
            size,
            fill,
            order: order @ (Order::Weak | Order::Region),
            rt,
            addr: Addr::Imm { rn, off, .. },
            ..
        } => {
            if fill == Fill::Zero && off == 0 {
                Fate::Word(asm::ordered(size, true, rt, rn))
            } else if order == Order::Weak {
                let opc = match fill {
                    Fill::Zero => 1,
                    Fill::Sign64 => 2,
                    Fill::Sign32 => 3,
                };
                let load = asm::unscaled(size, opc, 0, rt, rn, off);
                Fate::Stub(bodies::between(None, load, asm::DMB_ISHLD))
            } else {
                Fate::Trap
            }
        }
        Inst::Store {
            size,
            order: Order::Strong | Order::Region,
            rt,
            addr: Addr::Imm { rn, off, .. },
            ..
        } => {
            if off == 0 {
                Fate::Word(asm::ordered(size, false, rt, rn))
            } else {
                // The second barrier keeps a later LDAR behind it, as STLR would.
                let store = asm::unscaled(size, 0, 0, rt, rn, off);
                Fate::Stub(bodies::between(Some(asm::DMB_ISH), store, asm::DMB_ISH))
            }
        }
        Inst::Atomic {
            op,
            size,
            acquire,
            release,
            rs,
            rt,
            rn,
        } => Fate::Stub(bodies::atomic(
            &inst,
            &Atomic {
                op,
                size,
                acquire,
                release,
                rs,
                rt,
                rn,
            },
        )),
        Inst::Cas {
            size,
            acquire,
            release,
            rs,
            rt,
            rn,
        } => Fate::Stub(bodies::compare_and_swap(
            &inst,
            &Swap {
                size,
                acquire,
                release,
                rs,
                rt,
                rn,
            },
        )),
        Inst::CasPair {
            size,
            acquire,
            release,
            rs,
            rt,
            rn,
        } => Fate::Stub(bodies::compare_and_swap_pair(
            &inst,
            &Swap {
                size,
                acquire,
                release,
                rs,
                rt,
                rn,
            },
        )),
        Inst::Barrier {
            op: BarrierOp::Sb, ..
        } => Fate::Stub(bodies::between(None, asm::DSB_NSH, asm::ISB)),
        Inst::Flag { op: FlagOp::Cfinv } => Fate::Stub(bodies::invert_carry()),
        Inst::V3 {
            op: op @ (V3Op::Sdot | V3Op::Udot),
            lanes,
            vd,
            vn,
            vm,
            ..
        } => Fate::Stub(bodies::dot(
            &inst,
            op == V3Op::Sdot,
            lanes == Lanes::Full,
            vd,
            vn,
            vm,
            None,
        )),
        Inst::VElem {
            op: op @ (V3Op::Sdot | V3Op::Udot),
            lanes,
            vd,
            vn,
            vm,
            idx,
            ..
        } => Fate::Stub(bodies::dot(
            &inst,
            op == V3Op::Sdot,
            lanes == Lanes::Full,
            vd,
            vn,
            vm,
            Some(idx),
        )),
        Inst::Mrs {
            rt,
            reg: SysReg::TPIDR_EL0,
        } => match guest.thread {
            Thread::ReadOnly => Fate::Word(asm::mrs(rt, SysReg::TPIDRRO_EL0)),
            Thread::Memory if rt == Reg::ZR => Fate::Word(asm::NOP),
            Thread::Memory => Fate::Stub(bodies::thread_read(rt)),
        },
        Inst::Msr {
            rt,
            reg: SysReg::TPIDR_EL0,
        } if guest.thread == Thread::Memory => Fate::Stub(bodies::thread_write(&inst, rt)),
        _ => Fate::Trap,
    }
}

/// LDRAA and LDRAB: a load of 8 bytes, whose offset goes further down than that of any other.
fn load_auth(inst: &Inst, rt: Reg, rn: Reg, wb: Wb, off: i32) -> Fate {
    let near = (-256..256).contains(&off);
    match wb {
        // The architecture lets this one do anything.
        Wb::Pre if rt == rn => Fate::Trap,
        Wb::Pre if near => Fate::Word(asm::unscaled(Size::D, 1, 3, rt, rn, off)),
        Wb::No if off >= 0 => Fate::Word(asm::x_at(true, rt, rn, off as u32)),
        Wb::No if near => Fate::Word(asm::unscaled(Size::D, 1, 0, rt, rn, off)),
        // One word can't have it, and 4096 is one more than one addition has.
        _ if off == -4096 => Fate::Trap,
        _ => Fate::Stub(bodies::far_load(inst, rt, rn, off, wb == Wb::Pre)),
    }
}

/// Whether this CPU does the instruction, and as the guest's would.
fn stays(inst: &Inst, word: u32) -> bool {
    if !matches!(inst.need(), Need::Base | Need::Crc32) {
        return false;
    }
    match *inst {
        // Without a signature there is nothing to do, and that is what these are here.
        Inst::Pac { hint, .. } => hint,
        Inst::Exc { op, .. } => matches!(op, ExcOp::Svc | ExcOp::Brk),
        Inst::Barrier { .. } | Inst::Hint { .. } => true,
        Inst::Mrs { reg, .. } | Inst::Msr { reg, .. } => HERE.contains(&reg),
        Inst::Sys { op, .. } => op == ZVA,
        // The two forms that `need` does not tell from an older one, by their bits: STLUR with an
        // offset of 0, and FMOV of a half-precision constant to a vector.
        Inst::Store { .. } => word & 0x3f20_0c00 != 0x1900_0000,
        Inst::VImm { .. } => word & 0xbff8_fc00 != 0x0f00_fc00,
        Inst::BranchReg { op, .. } => matches!(op, BranchOp::Br | BranchOp::Blr | BranchOp::Ret),

        Inst::Adr { .. }
        | Inst::Adrp { .. }
        | Inst::AddSubImm { .. }
        | Inst::AddSubReg { .. }
        | Inst::AddSubExt { .. }
        | Inst::AddSubCarry { .. }
        | Inst::LogicImm { .. }
        | Inst::LogicReg { .. }
        | Inst::MovWide { .. }
        | Inst::Bitfield { .. }
        | Inst::Extr { .. }
        | Inst::ShiftReg { .. }
        | Inst::Div { .. }
        | Inst::Crc32 { .. }
        | Inst::MulAdd { .. }
        | Inst::MulAddLong { .. }
        | Inst::MulHigh { .. }
        | Inst::Unary { .. }
        | Inst::CondSel { .. }
        | Inst::CondCmpReg { .. }
        | Inst::CondCmpImm { .. }
        | Inst::B { .. }
        | Inst::Bl { .. }
        | Inst::BCond { .. }
        | Inst::Cbz { .. }
        | Inst::Tbz { .. }
        | Inst::Load { .. }
        | Inst::LoadLit { .. }
        | Inst::LoadPair { .. }
        | Inst::StorePair { .. }
        | Inst::LoadEx { .. }
        | Inst::StoreEx { .. }
        | Inst::LoadExPair { .. }
        | Inst::StoreExPair { .. }
        | Inst::Prefetch { .. }
        | Inst::PrefetchLit { .. }
        | Inst::VLoad { .. }
        | Inst::VStore { .. }
        | Inst::VLoadLit { .. }
        | Inst::VLoadPair { .. }
        | Inst::VStorePair { .. }
        | Inst::VMulti { .. }
        | Inst::VLane { .. }
        | Inst::VLoadDup { .. }
        | Inst::FmovToGp { .. }
        | Inst::FmovFromGp { .. }
        | Inst::FpToInt { .. }
        | Inst::IntToFp { .. }
        | Inst::Fp1 { .. }
        | Inst::Fp2 { .. }
        | Inst::Fp3 { .. }
        | Inst::Fcvt { .. }
        | Inst::Fcmp { .. }
        | Inst::FcmpZero { .. }
        | Inst::Fccmp { .. }
        | Inst::Fcsel { .. }
        | Inst::FmovImm { .. } => true,
        _ => vector_stays(inst),
    }
}

/// The system registers that a program reads and writes here as there. FPCR is not one of them, as
/// it has no FZ16 here.
const HERE: [SysReg; 4] = [
    SysReg::NZCV,
    SysReg::FPSR,
    SysReg::CNTVCT_EL0,
    SysReg::CNTFRQ_EL0,
];
/// It clears 64 bytes here and there.
const ZVA: SysOp = SysOp::new(3, 7, 4, 1);

/// Whether the CPU would do this word without a trap, and otherwise than the guest's. Where words are
/// replaced only once they trap, these have to be looked for.
#[must_use]
pub fn silent(word: u32) -> bool {
    let inst = decode(word);
    match inst {
        Inst::Xpac { hint, .. } => hint,
        Inst::Mrs { reg, .. } | Inst::Msr { reg, .. } => {
            // At EL0 the CPU, or the system under us, answers for op1 3 and for the identity registers.
            reg.op0() == 3 && !HERE.contains(&reg) && (reg.op1() == 3 || reg.crn() == 0)
        }
        Inst::Sys { op, .. } => op != ZVA && op.op1() == 3,
        _ => false,
    }
}

/// The same for the vector instructions, whose newer operations `need` has told already.
fn vector_stays(inst: &Inst) -> bool {
    matches!(
        inst,
        Inst::V3 { .. }
            | Inst::VElem { .. }
            | Inst::V3Long { .. }
            | Inst::VElemLong { .. }
            | Inst::V2 { .. }
            | Inst::VNarrow { .. }
            | Inst::Fcvtl { .. }
            | Inst::Shll { .. }
            | Inst::VAcross { .. }
            | Inst::VPair { .. }
            | Inst::VShift { .. }
            | Inst::VShiftNarrow { .. }
            | Inst::VShiftLong { .. }
            | Inst::VFixed { .. }
            | Inst::VDup { .. }
            | Inst::VDupGp { .. }
            | Inst::VIns { .. }
            | Inst::VInsGp { .. }
            | Inst::VToGp { .. }
            | Inst::VExt { .. }
            | Inst::VTable { .. }
    )
}
