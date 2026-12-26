//! What an instruction reads, writes, accesses and needs, and where it goes next.

use core::ops::BitOr;

use crate::inst::*;

/// Where control goes after an instruction. Displacements are in bytes from its own address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    /// To the next instruction.
    Next,
    /// To the displacement.
    Jump(i64),
    /// To the displacement, or to the next instruction.
    Cond(i64),
    /// To the displacement, with the next instruction's address in x30.
    Call(i64),
    /// To an address in a register.
    JumpReg,
    /// To an address in a register, with the next instruction's address in x30.
    CallReg,
    /// The same as [`Flow::JumpReg`], and a function returns by it.
    Ret,
    /// Into an exception, or out of one: SVC, BRK, ERET, or an undefined word.
    Exception,
}

/// Registers and flags, as bits. FPCR, FPSR and the system registers have none.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Mask {
    /// X0 to X30, and in bit 31 SP, the one in use at the time.
    pub x: u32,
    /// V0 to V31.
    pub v: u32,
    /// N, Z, C and V in bits 3 to 0.
    pub nzcv: u8,
}

impl Mask {
    /// N in [`Mask::nzcv`].
    pub const N: u8 = 8;
    /// Z in [`Mask::nzcv`].
    pub const Z: u8 = 4;
    /// C in [`Mask::nzcv`].
    pub const C: u8 = 2;
    /// V in [`Mask::nzcv`].
    pub const V: u8 = 1;
    const NONE: Mask = Mask {
        x: 0,
        v: 0,
        nzcv: 0,
    };

    const fn x(r: Reg) -> Mask {
        Mask {
            x: if r.0 < 32 { 1 << r.0 } else { 0 },
            v: 0,
            nzcv: 0,
        }
    }
    const fn v(r: V) -> Mask {
        Mask {
            x: 0,
            v: 1 << r.0,
            nzcv: 0,
        }
    }
    const fn flags(nzcv: u8) -> Mask {
        Mask { x: 0, v: 0, nzcv }
    }
    /// `count` vector registers from `first` on, 31 followed by 0.
    const fn run(first: V, count: u8) -> Mask {
        Mask {
            x: 0,
            v: ((1u32 << count) - 1).rotate_left(first.0 as u32),
            nzcv: 0,
        }
    }
}

impl BitOr for Mask {
    type Output = Mask;
    fn bitor(self, o: Mask) -> Mask {
        Mask {
            x: self.x | o.x,
            v: self.v | o.v,
            nzcv: self.nzcv | o.nzcv,
        }
    }
}

/// The block DC ZVA zeroes, as on Apple's CPUs. The guest's DCZID_EL0 must say the same.
pub const ZVA_BYTES: u8 = 64;

/// An instruction's data access.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Access {
    /// All bytes it touches, both of a pair's included. 0 for tags and for the maintenance of a
    /// cache by address, which are checked and fault like any access.
    pub bytes: u8,
    /// Whether it needs permission to read. An atomic does both.
    pub load: bool,
    /// Whether it needs permission to write.
    pub store: bool,
    /// Whether the base register changes.
    pub write_back: bool,
    /// Whether it acquires or releases, or is exclusive or atomic: whether other CPUs could tell it
    /// from a plain access of the same size.
    pub ordered: bool,
    /// Whether it is checked as an access from EL0 (LDTR, STTR).
    pub user: bool,
}

/// The extension an instruction belongs to. Where the ID registers don't list it, the instruction
/// is undefined.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Need {
    /// Part of every CPU, floating point and vectors included.
    Base,
    Aes,
    Bf16,
    Crc32,
    Cssc,
    DotProd,
    Fcma,
    Fhm,
    FlagM,
    FlagM2,
    Fp16,
    FrintTs,
    Hbc,
    I8mm,
    Jscvt,
    Lor,
    Lrcpc,
    Lrcpc2,
    Ls64,
    Ls64Accdata,
    Ls64V,
    Lse,
    Mte,
    Mte2,
    Nmi,
    PAuth,
    Pan,
    Pmull,
    Rdm,
    Sb,
    Sha1,
    Sha256,
    Sha3,
    Sha512,
    Sm3,
    Sm4,
    Ssbs,
    Dit,
    Uao,
    WfxT,
    Xs,
    Sve,
    Sme,
    /// Apple's matrix instructions, which no ID register lists.
    Amx,
}

impl Cond {
    /// The flags the condition reads.
    #[must_use]
    pub const fn flags(self) -> u8 {
        match self {
            Cond::Eq | Cond::Ne => Mask::Z,
            Cond::Cs | Cond::Cc => Mask::C,
            Cond::Mi | Cond::Pl => Mask::N,
            Cond::Vs | Cond::Vc => Mask::V,
            Cond::Hi | Cond::Ls => Mask::C | Mask::Z,
            Cond::Ge | Cond::Lt => Mask::N | Mask::V,
            Cond::Gt | Cond::Le => Mask::N | Mask::Z | Mask::V,
            Cond::Al | Cond::Nv => 0,
        }
    }
}

impl Addr {
    const fn base(self) -> Reg {
        match self {
            Addr::Imm { rn, .. } | Addr::Reg { rn, .. } => rn,
        }
    }
    const fn uses(self) -> Mask {
        match self {
            Addr::Imm { rn, .. } => Mask::x(rn),
            Addr::Reg { rn, rm, .. } => Mask {
                x: Mask::x(rn).x | Mask::x(rm).x,
                v: 0,
                nzcv: 0,
            },
        }
    }
    const fn wb(self) -> Wb {
        match self {
            Addr::Imm { wb, .. } => wb,
            Addr::Reg { .. } => Wb::No,
        }
    }
}

impl V3Op {
    /// Whether the destination is an input too.
    #[must_use]
    pub const fn accumulates(self) -> bool {
        use V3Op::*;
        matches!(
            self,
            Saba | Uaba
                | Mla
                | Mls
                | Sqrdmlah
                | Sqrdmlsh
                | Bsl
                | Bit
                | Bif
                | Fmla
                | Fmls
                | Sdot
                | Udot
                | Usdot
                | Sudot
                | Smmla
                | Ummla
                | Usmmla
                | Bfdot
                | Bfmmla
                | Bfmlalb
                | Bfmlalt
                | Fmlal
                | Fmlal2
                | Fmlsl
                | Fmlsl2
        )
    }
}

impl V3LongOp {
    /// Whether the destination is an input too. The narrowing ones keep its lower half besides,
    /// where they write the upper.
    #[must_use]
    pub const fn accumulates(self) -> bool {
        use V3LongOp::*;
        matches!(
            self,
            Sabal | Uabal | Smlal | Umlal | Smlsl | Umlsl | Sqdmlal | Sqdmlsl
        )
    }
    const fn narrows(self) -> bool {
        use V3LongOp::*;
        matches!(self, Addhn | Raddhn | Subhn | Rsubhn)
    }
}

/// The register after `r`, as a pair of CASP or the eight of LD64B has it.
const fn next(r: Reg, n: u8) -> Reg {
    let n = r.0 + n;
    if n >= 31 { Reg::ZR } else { Reg(n) }
}

const fn eight(first: Reg) -> Mask {
    Mask {
        x: 0xff << first.0 & 0x7fff_ffff,
        v: 0,
        nzcv: 0,
    }
}

/// Whether an operation covers the upper half alone, so that the lower one stays.
fn keeps(lanes: Lanes, vd: V) -> Mask {
    if lanes == Lanes::Full {
        Mask::v(vd)
    } else {
        Mask::NONE
    }
}

impl Inst {
    /// Where control goes next.
    #[must_use]
    pub fn flow(&self) -> Flow {
        match *self {
            Inst::B { off } => Flow::Jump(off.into()),
            Inst::Bl { off } => Flow::Call(off.into()),
            Inst::BCond {
                cond: Cond::Al | Cond::Nv,
                off,
                ..
            } => Flow::Jump(off.into()),
            Inst::BCond { off, .. } | Inst::Cbz { off, .. } | Inst::Tbz { off, .. } => {
                Flow::Cond(off.into())
            }
            Inst::BranchReg {
                op: BranchOp::Br, ..
            } => Flow::JumpReg,
            Inst::BranchReg {
                op: BranchOp::Blr, ..
            } => Flow::CallReg,
            Inst::BranchReg {
                op: BranchOp::Ret, ..
            } => Flow::Ret,
            Inst::Exc { .. } | Inst::Eret { .. } | Inst::Drps | Inst::Undefined(_) => {
                Flow::Exception
            }
            _ => Flow::Next,
        }
    }

    /// The registers and flags it reads, a kept part of a destination included. SVE, SME and AMX
    /// name none.
    #[must_use]
    pub fn uses(&self) -> Mask {
        let (x, v) = (Mask::x, Mask::v);
        let flags = |cond: Cond| Mask::flags(cond.flags());
        let none = Mask::NONE;
        let also = |yes: bool, r: V| if yes { Mask::v(r) } else { none };
        match *self {
            Inst::Undefined(_)
            | Inst::Sve(_)
            | Inst::Sme(_)
            | Inst::Amx(_)
            | Inst::Adr { .. }
            | Inst::Adrp { .. }
            | Inst::B { .. }
            | Inst::Bl { .. }
            | Inst::Drps
            | Inst::Exc { .. }
            | Inst::Hint { .. }
            | Inst::Barrier { .. }
            | Inst::Sysl { .. }
            | Inst::LoadLit { .. }
            | Inst::PrefetchLit { .. }
            | Inst::VLoadLit { .. }
            | Inst::FmovImm { .. } => none,

            Inst::AddSubImm { rn, .. }
            | Inst::LogicImm { rn, .. }
            | Inst::Unary { rn, .. }
            | Inst::MinMaxImm { rn, .. }
            | Inst::AddTag { rn, .. }
            | Inst::VDupGp { rn, .. } => x(rn),
            Inst::MovWide { op, rd, .. } => {
                if op == MovOp::Movk {
                    x(rd)
                } else {
                    none
                }
            }
            Inst::Bitfield { op, rd, rn, .. } => {
                if op == BitfieldOp::Bfm {
                    x(rd) | x(rn)
                } else {
                    x(rn)
                }
            }
            Inst::AddSubCarry { rn, rm, .. } => x(rn) | x(rm) | Mask::flags(Mask::C),
            Inst::AddSubReg { rn, rm, .. }
            | Inst::AddSubExt { rn, rm, .. }
            | Inst::LogicReg { rn, rm, .. }
            | Inst::Extr { rn, rm, .. }
            | Inst::ShiftReg { rn, rm, .. }
            | Inst::Div { rn, rm, .. }
            | Inst::Crc32 { rn, rm, .. }
            | Inst::MulHigh { rn, rm, .. }
            | Inst::MinMax { rn, rm, .. }
            | Inst::Pacga { rn, rm, .. }
            | Inst::SubPtr { rn, rm, .. }
            | Inst::Irg { rn, rm, .. }
            | Inst::Gmi { rn, rm, .. } => x(rn) | x(rm),
            Inst::MulAdd { rn, rm, ra, .. } | Inst::MulAddLong { rn, rm, ra, .. } => {
                x(rn) | x(rm) | x(ra)
            }
            Inst::CondSel { rn, rm, cond, .. } => x(rn) | x(rm) | flags(cond),
            Inst::CondCmpReg { rn, rm, cond, .. } => x(rn) | x(rm) | flags(cond),
            Inst::CondCmpImm { rn, cond, .. } => x(rn) | flags(cond),
            // The flags outside the mask, and C of SETF, are not written.
            Inst::Rmif { rn, .. } | Inst::Setf { rn, .. } => x(rn),
            Inst::Flag { op } => Mask::flags(match op {
                FlagOp::Cfinv => Mask::C,
                FlagOp::Xaflag => Mask::Z | Mask::C,
                FlagOp::Axflag => Mask::Z | Mask::C | Mask::V,
            }),

            Inst::Pac { rd, modifier, .. } => x(rd) | x(modifier),
            Inst::Xpac { rd, .. } => x(rd),
            Inst::StoreTag { rt, rn, .. }
            | Inst::TagBulk {
                op: TagBulkOp::Stgm,
                rt,
                rn,
            } => x(rt) | x(rn),
            Inst::TagBulk {
                op: TagBulkOp::Stzgm,
                rt,
                rn,
            }
            | Inst::LoadTag { rt, rn, .. } => x(rt) | x(rn),
            Inst::TagBulk { rn, .. } => x(rn),
            Inst::StoreTagPair { rt, rt2, rn, .. } | Inst::StorePair { rt, rt2, rn, .. } => {
                x(rt) | x(rt2) | x(rn)
            }

            Inst::BCond { cond, .. } => flags(cond),
            Inst::Cbz { rt, .. } | Inst::Tbz { rt, .. } | Inst::WaitUntil { rt, .. } => x(rt),
            Inst::BranchReg { rn, auth, .. } => match auth {
                Auth::No => x(rn),
                Auth::With { modifier, .. } => x(rn) | x(modifier),
            },
            Inst::Eret { key } => {
                if key.is_some() {
                    x(Reg::SP)
                } else {
                    none
                }
            }
            Inst::Msr { reg, rt } => x(rt) | stack(reg == SysReg::SPSEL),
            Inst::MsrImm { field, .. } => stack(field == PstateField::SpSel),
            Inst::Sys { rt, .. } => x(rt),
            Inst::Mrs { reg, .. } => {
                if reg == SysReg::NZCV {
                    Mask::flags(15)
                } else {
                    none
                }
            }

            Inst::Load { addr, .. } | Inst::Prefetch { addr, .. } | Inst::VLoad { addr, .. } => {
                addr.uses()
            }
            Inst::Store { rt, addr, .. } => x(rt) | addr.uses(),
            Inst::LoadPair { rn, .. }
            | Inst::LoadAuth { rn, .. }
            | Inst::LoadEx { rn, .. }
            | Inst::LoadExPair { rn, .. }
            | Inst::Load64 { rn, .. }
            | Inst::VLoadPair { rn, .. } => x(rn),
            Inst::StoreEx { rt, rn, .. } => x(rt) | x(rn),
            Inst::StoreExPair { rt, rt2, rn, .. } => x(rt) | x(rt2) | x(rn),
            Inst::Cas { rs, rt, rn, .. } => x(rs) | x(rt) | x(rn),
            Inst::CasPair { rs, rt, rn, .. } => {
                x(rs) | x(next(rs, 1)) | x(rt) | x(next(rt, 1)) | x(rn)
            }
            Inst::Atomic { rs, rn, .. } => x(rs) | x(rn),
            Inst::Store64 { rt, rn } | Inst::Store64Status { rt, rn, .. } => eight(rt) | x(rn),
            Inst::VStore { vt, addr, .. } => v(vt) | addr.uses(),
            Inst::VStorePair { vt, vt2, rn, .. } => v(vt) | v(vt2) | x(rn),
            Inst::VMulti {
                load,
                regs,
                vt,
                rn,
                post,
                ..
            } => {
                let data = if load { none } else { Mask::run(vt, regs) };
                data | x(rn) | post_uses(post)
            }
            // A lane's load keeps the others.
            Inst::VLane {
                regs, vt, rn, post, ..
            } => Mask::run(vt, regs) | x(rn) | post_uses(post),
            Inst::VLoadDup { rn, post, .. } => x(rn) | post_uses(post),

            Inst::FmovFromGp { top, vd, rn, .. } => x(rn) | also(top, vd),
            Inst::IntToFp { rn, .. } => x(rn),
            Inst::FmovToGp { vn, .. }
            | Inst::FpToInt { vn, .. }
            | Inst::Fjcvtzs { vn, .. }
            | Inst::Fp1 { vn, .. }
            | Inst::Fcvt { vn, .. }
            | Inst::Bfcvt { vn, .. }
            | Inst::FcmpZero { vn, .. }
            | Inst::Fcvtl { vn, .. }
            | Inst::Shll { vn, .. }
            | Inst::VAcross { vn, .. }
            | Inst::VPair { vn, .. }
            | Inst::VShiftLong { vn, .. }
            | Inst::VFixed { vn, .. }
            | Inst::VDup { vn, .. }
            | Inst::VToGp { vn, .. } => v(vn),
            Inst::Fp2 { vn, vm, .. } | Inst::Fcmp { vn, vm, .. } | Inst::VExt { vn, vm, .. } => {
                v(vn) | v(vm)
            }
            Inst::Xar { vn, vm, .. } | Inst::Fcadd { vn, vm, .. } => v(vn) | v(vm),
            Inst::Fp3 { vn, vm, va, .. } | Inst::Crypto4 { vn, vm, va, .. } => {
                v(vn) | v(vm) | v(va)
            }
            Inst::Fccmp { vn, vm, cond, .. } | Inst::Fcsel { vn, vm, cond, .. } => {
                v(vn) | v(vm) | flags(cond)
            }

            Inst::V3 { op, vd, vn, vm, .. } | Inst::VElem { op, vd, vn, vm, .. } => {
                v(vn) | v(vm) | also(op.accumulates(), vd)
            }
            Inst::V3Long {
                op,
                lanes,
                vd,
                vn,
                vm,
                ..
            }
            | Inst::VElemLong {
                op,
                lanes,
                vd,
                vn,
                vm,
                ..
            } => {
                let kept = op.accumulates() || op.narrows() && lanes == Lanes::Full;
                v(vn) | v(vm) | also(kept, vd)
            }
            Inst::V2 { op, vd, vn, .. } => {
                use V2Op::*;
                v(vn) | also(matches!(op, Sadalp | Uadalp | Suqadd | Usqadd), vd)
            }
            Inst::VNarrow { lanes, vd, vn, .. } | Inst::VShiftNarrow { lanes, vd, vn, .. } => {
                v(vn) | keeps(lanes, vd)
            }
            Inst::VShift { op, vd, vn, .. } => {
                use VShiftOp::*;
                v(vn) | also(matches!(op, Ssra | Usra | Srsra | Ursra | Sri | Sli), vd)
            }
            Inst::VIns { vd, vn, .. } => v(vd) | v(vn),
            Inst::VInsGp { vd, rn, .. } => v(vd) | x(rn),
            Inst::VImm { op, vd, .. } => also(op != VImmOp::Mov, vd),
            Inst::VTable {
                keep,
                regs,
                vd,
                vn,
                vm,
                ..
            } => Mask::run(vn, regs) | v(vm) | also(keep, vd),
            Inst::Fcmla { vd, vn, vm, .. }
            | Inst::FcmlaElem { vd, vn, vm, .. }
            | Inst::Sm3tt { vd, vn, vm, .. } => v(vd) | v(vn) | v(vm),
            Inst::Crypto2 { op, vd, vn } => {
                use Crypto2Op::*;
                v(vn) | also(!matches!(op, Aesmc | Aesimc | Sha1h), vd)
            }
            Inst::Crypto3 { op, vd, vn, vm } => {
                use Crypto3Op::*;
                v(vn) | v(vm) | also(!matches!(op, Rax1 | Sm4ekey), vd)
            }
        }
    }

    /// The registers and flags it writes. SVE, SME and AMX name none.
    #[must_use]
    pub fn defs(&self) -> Mask {
        let (x, v) = (Mask::x, Mask::v);
        let none = Mask::NONE;
        let all = |yes: bool| Mask::flags(if yes { 15 } else { 0 });
        let back = |wb: Wb, rn: Reg| if wb == Wb::No { none } else { Mask::x(rn) };
        match *self {
            Inst::Undefined(_)
            | Inst::Sve(_)
            | Inst::Sme(_)
            | Inst::Amx(_)
            | Inst::B { .. }
            | Inst::BCond { .. }
            | Inst::Cbz { .. }
            | Inst::Tbz { .. }
            | Inst::Drps
            | Inst::Exc { .. }
            | Inst::Eret { .. }
            | Inst::Hint { .. }
            | Inst::WaitUntil { .. }
            | Inst::Barrier { .. }
            | Inst::Sys { .. }
            | Inst::Prefetch { .. }
            | Inst::PrefetchLit { .. }
            | Inst::Store64 { .. } => none,

            Inst::Adr { rd, .. }
            | Inst::Adrp { rd, .. }
            | Inst::MovWide { rd, .. }
            | Inst::Bitfield { rd, .. }
            | Inst::Extr { rd, .. }
            | Inst::ShiftReg { rd, .. }
            | Inst::Div { rd, .. }
            | Inst::Crc32 { rd, .. }
            | Inst::MulAdd { rd, .. }
            | Inst::MulAddLong { rd, .. }
            | Inst::MulHigh { rd, .. }
            | Inst::Unary { rd, .. }
            | Inst::MinMax { rd, .. }
            | Inst::MinMaxImm { rd, .. }
            | Inst::CondSel { rd, .. }
            | Inst::Pac { rd, .. }
            | Inst::Xpac { rd, .. }
            | Inst::Pacga { rd, .. }
            | Inst::AddTag { rd, .. }
            | Inst::Irg { rd, .. }
            | Inst::Gmi { rd, .. }
            | Inst::FmovToGp { rd, .. }
            | Inst::FpToInt { rd, .. }
            | Inst::VToGp { rd, .. } => x(rd),
            Inst::AddSubImm { s, rd, .. }
            | Inst::AddSubReg { s, rd, .. }
            | Inst::AddSubExt { s, rd, .. }
            | Inst::AddSubCarry { s, rd, .. }
            | Inst::SubPtr { s, rd, .. } => x(rd) | all(s),
            Inst::LogicImm { op, rd, .. } | Inst::LogicReg { op, rd, .. } => {
                x(rd) | all(op == LogicOp::Ands)
            }
            Inst::CondCmpReg { .. }
            | Inst::CondCmpImm { .. }
            | Inst::Fcmp { .. }
            | Inst::FcmpZero { .. }
            | Inst::Fccmp { .. } => all(true),
            Inst::Rmif { mask, .. } => Mask::flags(mask),
            Inst::Setf { .. } => Mask::flags(Mask::N | Mask::Z | Mask::V),
            Inst::Flag { op } => match op {
                FlagOp::Cfinv => Mask::flags(Mask::C),
                _ => all(true),
            },
            Inst::Fjcvtzs { rd, .. } => x(rd) | all(true),

            Inst::Bl { .. } => x(Reg::LR),
            Inst::BranchReg { op, .. } => {
                if op == BranchOp::Blr {
                    x(Reg::LR)
                } else {
                    none
                }
            }
            Inst::Msr { reg, .. } => all(reg == SysReg::NZCV) | stack(reg == SysReg::SPSEL),
            Inst::MsrImm { field, .. } => stack(field == PstateField::SpSel),
            // RNDR and RNDRRS tell in the flags whether there was a number.
            Inst::Mrs { rt, reg } => x(rt) | all(matches!(reg, SysReg::RNDR | SysReg::RNDRRS)),
            Inst::Sysl { rt, .. } | Inst::LoadLit { rt, .. } | Inst::LoadTag { rt, .. } => x(rt),
            Inst::StoreTag { rn, wb, .. }
            | Inst::StoreTagPair { rn, wb, .. }
            | Inst::StorePair { rn, wb, .. }
            | Inst::VStorePair { rn, wb, .. } => back(wb, rn),
            Inst::TagBulk { op, rt, .. } => {
                if op == TagBulkOp::Ldgm {
                    x(rt)
                } else {
                    none
                }
            }

            Inst::Load { rt, addr, .. } => x(rt) | back(addr.wb(), addr.base()),
            Inst::Store { addr, .. } | Inst::VStore { addr, .. } => back(addr.wb(), addr.base()),
            Inst::LoadPair {
                rt, rt2, rn, wb, ..
            } => x(rt) | x(rt2) | back(wb, rn),
            Inst::LoadAuth { rt, rn, wb, .. } => x(rt) | back(wb, rn),
            Inst::LoadEx { rt, .. } | Inst::Atomic { rt, .. } => x(rt),
            Inst::LoadExPair { rt, rt2, .. } => x(rt) | x(rt2),
            Inst::StoreEx { rs, .. }
            | Inst::StoreExPair { rs, .. }
            | Inst::Cas { rs, .. }
            | Inst::Store64Status { rs, .. } => x(rs),
            Inst::CasPair { rs, .. } => x(rs) | x(next(rs, 1)),
            Inst::Load64 { rt, .. } => eight(rt),

            Inst::VLoad { vt, addr, .. } => v(vt) | back(addr.wb(), addr.base()),
            Inst::VLoadLit { vt, .. } => v(vt),
            Inst::VLoadPair {
                vt, vt2, rn, wb, ..
            } => v(vt) | v(vt2) | back(wb, rn),
            Inst::VMulti {
                load,
                regs,
                vt,
                rn,
                post,
                ..
            }
            | Inst::VLane {
                load,
                regs,
                vt,
                rn,
                post,
                ..
            } => {
                let data = if load { Mask::run(vt, regs) } else { none };
                data | if post == Post::No { none } else { x(rn) }
            }
            Inst::VLoadDup {
                regs, vt, rn, post, ..
            } => Mask::run(vt, regs) | if post == Post::No { none } else { x(rn) },

            Inst::FmovFromGp { vd, .. }
            | Inst::IntToFp { vd, .. }
            | Inst::Fp1 { vd, .. }
            | Inst::Fp2 { vd, .. }
            | Inst::Fp3 { vd, .. }
            | Inst::Fcvt { vd, .. }
            | Inst::Bfcvt { vd, .. }
            | Inst::Fcsel { vd, .. }
            | Inst::FmovImm { vd, .. }
            | Inst::V3 { vd, .. }
            | Inst::VElem { vd, .. }
            | Inst::V3Long { vd, .. }
            | Inst::VElemLong { vd, .. }
            | Inst::V2 { vd, .. }
            | Inst::VNarrow { vd, .. }
            | Inst::Fcvtl { vd, .. }
            | Inst::Shll { vd, .. }
            | Inst::VAcross { vd, .. }
            | Inst::VPair { vd, .. }
            | Inst::VShift { vd, .. }
            | Inst::VShiftNarrow { vd, .. }
            | Inst::VShiftLong { vd, .. }
            | Inst::VFixed { vd, .. }
            | Inst::VDup { vd, .. }
            | Inst::VDupGp { vd, .. }
            | Inst::VIns { vd, .. }
            | Inst::VInsGp { vd, .. }
            | Inst::VImm { vd, .. }
            | Inst::VExt { vd, .. }
            | Inst::VTable { vd, .. }
            | Inst::Fcmla { vd, .. }
            | Inst::FcmlaElem { vd, .. }
            | Inst::Fcadd { vd, .. }
            | Inst::Crypto2 { vd, .. }
            | Inst::Crypto3 { vd, .. }
            | Inst::Crypto4 { vd, .. }
            | Inst::Xar { vd, .. }
            | Inst::Sm3tt { vd, .. } => v(vd),
        }
    }

    /// Whether it needs the floating-point and vector unit, which CPACR_EL1.FPEN can have trap: for
    /// one of its registers, FPCR or FPSR.
    #[must_use]
    pub fn needs_float(&self) -> bool {
        match *self {
            Inst::Mrs { reg, .. } | Inst::Msr { reg, .. } => {
                matches!(reg, SysReg::FPCR | SysReg::FPSR)
            }
            _ => (self.uses() | self.defs()).v != 0,
        }
    }

    /// The conditions it reads, one bit each by their numbers in the encoding, always apart. A
    /// reader of C alone, ADC or SBC, counts as [`Cond::Cs`].
    #[must_use]
    pub fn conditions(&self) -> u16 {
        match *self {
            Inst::BCond { cond, .. }
            | Inst::CondSel { cond, .. }
            | Inst::CondCmpReg { cond, .. }
            | Inst::CondCmpImm { cond, .. }
            | Inst::Fccmp { cond, .. }
            | Inst::Fcsel { cond, .. } => 1 << cond as u16 & 0x3fff,
            Inst::AddSubCarry { .. } => 1 << Cond::Cs as u16,
            _ => 0,
        }
    }

    /// Its data access, or `None` for an instruction that cannot fault on data. AT is of the
    /// latter: what its walk meets goes to PAR_EL1.
    #[must_use]
    pub fn access(&self) -> Option<Access> {
        let one = |size: Size, load, store| Access {
            bytes: size.bytes() as u8,
            load,
            store,
            write_back: false,
            ordered: false,
            user: false,
        };
        let pair = |size: Size, load, wb| Access {
            bytes: 2 * size.bytes() as u8,
            write_back: wb != Wb::No,
            ..one(size, load, !load)
        };
        let ordered = |access: Access| Access {
            ordered: true,
            ..access
        };
        let vector = |load, bytes: u32, post| Access {
            bytes: bytes as u8,
            write_back: post != Post::No,
            ..one(Size::B, load, !load)
        };
        Some(match *self {
            Inst::Load {
                size,
                order,
                user,
                addr,
                ..
            } => {
                let write_back = addr.wb() != Wb::No;
                let ordered = order != Order::No;
                Access {
                    write_back,
                    ordered,
                    user,
                    ..one(size, true, false)
                }
            }
            Inst::Store {
                size,
                order,
                user,
                addr,
                ..
            } => {
                let write_back = addr.wb() != Wb::No;
                let ordered = order != Order::No;
                Access {
                    write_back,
                    ordered,
                    user,
                    ..one(size, false, true)
                }
            }
            Inst::LoadPair { size, wb, .. } | Inst::VLoadPair { size, wb, .. } => {
                pair(size, true, wb)
            }
            Inst::StorePair { size, wb, .. } | Inst::VStorePair { size, wb, .. } => {
                pair(size, false, wb)
            }
            Inst::StoreTagPair { wb, .. } => pair(Size::D, false, wb),
            Inst::LoadAuth { wb, .. } => Access {
                write_back: wb != Wb::No,
                ..one(Size::D, true, false)
            },
            Inst::LoadEx { size, .. } => ordered(one(size, true, false)),
            Inst::StoreEx { size, .. } => ordered(one(size, false, true)),
            Inst::LoadExPair { size, .. } => ordered(pair(size, true, Wb::No)),
            Inst::StoreExPair { size, .. } => ordered(pair(size, false, Wb::No)),
            Inst::Cas { size, .. } | Inst::Atomic { size, .. } => ordered(one(size, true, true)),
            Inst::CasPair { size, .. } => Access {
                store: true,
                ..ordered(pair(size, true, Wb::No))
            },
            Inst::Load64 { .. } => ordered(vector(true, 64, Post::No)),
            Inst::Store64 { .. } | Inst::Store64Status { .. } => {
                ordered(vector(false, 64, Post::No))
            }
            Inst::StoreTag { zero, pair, wb, .. } => {
                // Without zeroing it writes tags alone, and faults all the same.
                let bytes = if zero { 16 << u32::from(pair) } else { 0 };
                Access {
                    write_back: wb != Wb::No,
                    ..vector(false, bytes, Post::No)
                }
            }
            Inst::LoadTag { .. } => vector(true, 0, Post::No),
            Inst::TagBulk { op, .. } => vector(op == TagBulkOp::Ldgm, 0, Post::No),
            Inst::VLoad { size, addr, .. } => Access {
                write_back: addr.wb() != Wb::No,
                ..one(size, true, false)
            },
            Inst::VStore { size, addr, .. } => Access {
                write_back: addr.wb() != Wb::No,
                ..one(size, false, true)
            },
            Inst::LoadLit { size, .. } | Inst::VLoadLit { size, .. } => one(size, true, false),
            Inst::VMulti {
                load,
                q,
                regs,
                post,
                ..
            } => vector(load, u32::from(regs) * if q { 16 } else { 8 }, post),
            Inst::VLane {
                load,
                esz,
                regs,
                post,
                ..
            } => vector(load, u32::from(regs) * esz.bytes(), post),
            Inst::VLoadDup {
                esz, regs, post, ..
            } => vector(true, u32::from(regs) * esz.bytes(), post),
            Inst::Sys { op, .. } => match (op.op1(), op.crn(), op.crm(), op.op2()) {
                // DC ZVA and GZVA, which sets tags too; then GVA, tags alone.
                (3, 7, 4, 1 | 4) => vector(false, ZVA_BYTES.into(), Post::No),
                (3, 7, 4, 3) => vector(false, 0, Post::No),
                // DC IVAC and its forms for tags throw away what was written.
                (0, 7, 6, 1 | 3 | 5) => vector(false, 0, Post::No),
                // IC IVAU, and the DC operations that clean by address.
                (3, 7, 5, 1) | (3, 7, 10..=14, 1 | 3 | 5) => vector(true, 0, Post::No),
                _ => return None,
            },
            _ => return None,
        })
    }

    /// The extension it belongs to.
    ///
    /// Two forms that [`Inst`] does not tell apart count as the older: STLUR without an offset as
    /// STLR, and FMOV of a half-precision vector constant as MOVI. FCMLA and FCADD say
    /// [`Need::Fcma`] in half precision too, where they need [`Need::Fp16`] besides.
    ///
    /// MRS, MSR, SYS and SYSL are [`Need::Base`]: which registers and operations a guest has is
    /// for whoever carries them out to say.
    #[must_use]
    pub fn need(&self) -> Need {
        let half = |size: Size| {
            if size == Size::H {
                Need::Fp16
            } else {
                Need::Base
            }
        };
        match *self {
            Inst::Sve(_) => Need::Sve,
            Inst::Sme(_) => Need::Sme,
            Inst::Amx(_) => Need::Amx,
            Inst::Unary {
                op: UnaryOp::Ctz | UnaryOp::Cnt | UnaryOp::Abs,
                ..
            }
            | Inst::MinMax { .. }
            | Inst::MinMaxImm { .. } => Need::Cssc,
            Inst::Crc32 { .. } => Need::Crc32,
            Inst::Rmif { .. } | Inst::Setf { .. } | Inst::Flag { op: FlagOp::Cfinv } => Need::FlagM,
            Inst::Flag { .. } => Need::FlagM2,
            // The hint forms of these are NOPs without the extension.
            Inst::Pac { hint, .. } | Inst::Xpac { hint, .. } if hint => Need::Base,
            Inst::Pac { .. }
            | Inst::Xpac { .. }
            | Inst::Pacga { .. }
            | Inst::BranchReg {
                auth: Auth::With { .. },
                ..
            }
            | Inst::Eret { key: Some(_) }
            | Inst::LoadAuth { .. } => Need::PAuth,
            Inst::AddTag { .. }
            | Inst::SubPtr { .. }
            | Inst::Irg { .. }
            | Inst::Gmi { .. }
            | Inst::StoreTag { .. }
            | Inst::LoadTag { .. }
            | Inst::StoreTagPair { .. }
            | Inst::MsrImm {
                field: PstateField::Tco,
                ..
            } => Need::Mte,
            Inst::TagBulk { .. } => Need::Mte2,
            Inst::BCond { hinted: true, .. } => Need::Hbc,
            Inst::WaitUntil { .. } => Need::WfxT,
            Inst::Barrier {
                op: BarrierOp::Sb, ..
            } => Need::Sb,
            Inst::Barrier {
                op: BarrierOp::DsbNxs,
                ..
            } => Need::Xs,
            Inst::MsrImm { field, .. } => match field {
                PstateField::Uao => Need::Uao,
                PstateField::Pan => Need::Pan,
                PstateField::AllInt => Need::Nmi,
                PstateField::Ssbs => Need::Ssbs,
                PstateField::Dit => Need::Dit,
                _ => Need::Base,
            },
            Inst::Load {
                order: Order::Region,
                ..
            }
            | Inst::Store {
                order: Order::Region,
                ..
            } => Need::Lor,
            // LDAPUR and STLUR came after LDAPR, and all with a signed load or an offset are theirs.
            Inst::Load {
                order: Order::Weak,
                fill,
                addr,
                ..
            } => {
                let first = fill == Fill::Zero && matches!(addr, Addr::Imm { off: 0, .. });
                if first { Need::Lrcpc } else { Need::Lrcpc2 }
            }
            Inst::Store {
                order: Order::Strong,
                addr: Addr::Imm { off, .. },
                ..
            } if off != 0 => Need::Lrcpc2,
            Inst::Cas { .. } | Inst::CasPair { .. } | Inst::Atomic { .. } => Need::Lse,
            Inst::Load64 { .. } | Inst::Store64 { .. } => Need::Ls64,
            Inst::Store64Status { el0: true, .. } => Need::Ls64Accdata,
            Inst::Store64Status { .. } => Need::Ls64V,

            Inst::Fjcvtzs { .. } => Need::Jscvt,
            Inst::Bfcvt { .. } => Need::Bf16,
            Inst::Fp1 { op, size, .. } => match op {
                Fp1Op::Rint32Z | Fp1Op::Rint32X | Fp1Op::Rint64Z | Fp1Op::Rint64X => Need::FrintTs,
                _ => half(size),
            },
            Inst::FmovToGp { size, .. }
            | Inst::FmovFromGp { size, .. }
            | Inst::FpToInt { size, .. }
            | Inst::IntToFp { size, .. }
            | Inst::Fp2 { size, .. }
            | Inst::Fp3 { size, .. }
            | Inst::Fcmp { size, .. }
            | Inst::FcmpZero { size, .. }
            | Inst::Fccmp { size, .. }
            | Inst::Fcsel { size, .. }
            | Inst::FmovImm { size, .. } => half(size),

            Inst::V3 { op, esz, .. } | Inst::VElem { op, esz, .. } => {
                use V3Op::*;
                match op {
                    Sqrdmlah | Sqrdmlsh => Need::Rdm,
                    Sdot | Udot => Need::DotProd,
                    Usdot | Sudot | Smmla | Ummla | Usmmla => Need::I8mm,
                    Bfdot | Bfmmla | Bfmlalb | Bfmlalt => Need::Bf16,
                    Fmlal | Fmlal2 | Fmlsl | Fmlsl2 => Need::Fhm,
                    Fmaxnm | Fminnm | Fmaxnmp | Fminnmp | Fmla | Fmls | Fadd | Fsub | Faddp
                    | Fabd | Fmulx | Fmul | Fdiv | Fcmeq | Fcmge | Fcmgt | Facge | Facgt | Fmax
                    | Fmin | Fmaxp | Fminp | Frecps | Frsqrts => half(esz),
                    _ => Need::Base,
                }
            }
            Inst::V3Long {
                op: V3LongOp::Pmull,
                esz: Size::D,
                ..
            } => Need::Pmull,
            Inst::V2 { op, esz, .. } => {
                use V2Op::*;
                match op {
                    Frint32z | Frint32x | Frint64z | Frint64x => Need::FrintTs,
                    Fcmgt | Fcmge | Fcmeq | Fcmle | Fcmlt | Fabs | Fneg | Fsqrt | Frintn
                    | Frintm | Frintp | Frintz | Frinta | Frintx | Frinti | Fcvtns | Fcvtnu
                    | Fcvtms | Fcvtmu | Fcvtps | Fcvtpu | Fcvtzs | Fcvtzu | Fcvtas | Fcvtau
                    | Scvtf | Ucvtf | Frecpe | Frsqrte | Frecpx => half(esz),
                    _ => Need::Base,
                }
            }
            Inst::VNarrow {
                op: VNarrowOp::Bfcvtn,
                ..
            } => Need::Bf16,
            Inst::VAcross { op, esz, .. } => {
                use VAcrossOp::*;
                match op {
                    Fmaxnmv | Fminnmv | Fmaxv | Fminv => half(esz),
                    _ => Need::Base,
                }
            }
            Inst::VPair { esz, .. } | Inst::VFixed { esz, .. } => half(esz),
            Inst::Fcmla { .. } | Inst::FcmlaElem { .. } | Inst::Fcadd { .. } => Need::Fcma,
            Inst::Crypto2 { op, .. } => {
                use Crypto2Op::*;
                match op {
                    Aese | Aesd | Aesmc | Aesimc => Need::Aes,
                    Sha1h | Sha1su1 => Need::Sha1,
                    Sha256su0 => Need::Sha256,
                    Sha512su0 => Need::Sha512,
                    Sm4e => Need::Sm4,
                }
            }
            Inst::Crypto3 { op, .. } => {
                use Crypto3Op::*;
                match op {
                    Sha1c | Sha1p | Sha1m | Sha1su0 => Need::Sha1,
                    Sha256h | Sha256h2 | Sha256su1 => Need::Sha256,
                    Sha512h | Sha512h2 | Sha512su1 => Need::Sha512,
                    Rax1 => Need::Sha3,
                    Sm3partw1 | Sm3partw2 => Need::Sm3,
                    Sm4ekey => Need::Sm4,
                }
            }
            Inst::Crypto4 { op, .. } => {
                if op == Crypto4Op::Sm3ss1 {
                    Need::Sm3
                } else {
                    Need::Sha3
                }
            }
            Inst::Xar { .. } => Need::Sha3,
            Inst::Sm3tt { .. } => Need::Sm3,
            _ => Need::Base,
        }
    }
}

/// SP, for what puts another in its place: the one it was is kept, so it is read and written.
fn stack(changes: bool) -> Mask {
    if changes {
        Mask::x(Reg::SP)
    } else {
        Mask::NONE
    }
}

fn post_uses(post: Post) -> Mask {
    match post {
        Post::Reg(rm) => Mask::x(rm),
        _ => Mask::NONE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode;

    /// A word, what it is, what it uses, what it defines, and its access: the bytes, then `l` for
    /// a load, `s` a store, `w` a write-back, `o` ordered, `u` as from EL0.
    const EXAMPLES: &str = "\
        8b224820 | add x0, x1, w2, uxtw #2 | x1 x2 | x0 | -
        2b04007f | adds wzr, w3, w4 | x3 x4 | nzcv | -
        9a020020 | adc x0, x1, x2 | x1 x2 c | x0 | -
        f2800025 | movk x5, #1 | x5 | x5 | -
        d2800025 | movz x5, #1 | - | x5 | -
        b37d0c41 | bfi x1, x2, #3, #4 | x1 x2 | x1 | -
        d3431841 | ubfx x1, x2, #3, #4 | x2 | x1 | -
        9a828020 | csel x0, x1, x2, hi | x1 x2 cz | x0 | -
        9a82e020 | csel x0, x1, x2, al | x1 x2 | x0 | -
        fa42b020 | ccmp x1, x2, #0, lt | x1 x2 nv | nzcv | -
        ba018425 | rmif x1, #3, #5 | x1 | zv | -
        3a00082d | setf8 w1 | x1 | nzv | -
        d500401f | cfinv | c | c | -
        d500405f | axflag | zcv | nzcv | -
        d51b4203 | msr nzcv, x3 | x3 | nzcv | -
        d53b4203 | mrs x3, nzcv | nzcv | x3 | -
        d53b2403 | mrs x3, rndr | - | x3 nzcv | -
        d50041bf | msr spsel, #1 | sp | sp | -
        d5184204 | msr spsel, x4 | x4 sp | sp | -
        94000002 | bl .+8 | - | x30 | -
        d63f0060 | blr x3 | x3 | x30 | -
        d65f03c0 | ret | x30 | - | -
        d65f0bff | retaa | x30 sp | - | -
        d71f083f | braa x1, sp | x1 sp | - | -
        d503233f | paciasp | x30 sp | x30 | -
        d503211f | pacia1716 | x17 x16 | x17 | -
        dac10841 | pacda x1, x2 | x1 x2 | x1 | -
        9adf3041 | pacga x1, x2, sp | x2 sp | x1 | -
        f8408c20 | ldr x0, [x1, #8]! | x1 | x0 x1 | 8 lw
        f8627820 | ldr x0, [x1, x2, lsl #3] | x1 x2 | x0 | 8 l
        b8804420 | ldrsw x0, [x1], #4 | x1 | x0 x1 | 4 lw
        f81f0fe0 | str x0, [sp, #-16]! | x0 sp | sp | 8 sw
        a8c107e0 | ldp x0, x1, [sp], #16 | sp | x0 x1 sp | 16 lw
        6d000440 | stp d0, d1, [x2] | v0 v1 x2 | - | 16 s
        9c000083 | ldr q3, .+16 | - | v3 | 16 l
        f8400820 | ldtr x0, [x1] | x1 | x0 | 8 lu
        889ffc20 | stlr w0, [x1] | x0 x1 | - | 4 so
        d9408020 | ldapur x0, [x1, #8] | x1 | x0 | 8 lo
        c87f0440 | ldxp x0, x1, [x2] | x2 | x0 x1 | 16 lo
        c8200861 | stxp w0, x1, x2, [x3] | x1 x2 x3 | x0 | 16 so
        88a07c41 | cas w0, w1, [x2] | x0 x1 x2 | x0 | 4 lso
        4862fcc4 | caspal x2, x3, x4, x5, [x6] | x2 x3 x4 x5 x6 | x2 x3 | 16 lso
        f8208041 | swp x0, x1, [x2] | x0 x2 | x1 | 8 lso
        f820005f | stadd x0, [x2] | x0 x2 | - | 8 lso
        f83fd028 | ld64b x8, [x1] | x1 | x8 x9 x10 x11 x12 x13 x14 x15 | 64 lo
        f820b028 | st64bv x0, x8, [x1] | x1 x8 x9 x10 x11 x12 x13 x14 x15 | x0 | 64 so
        f9800020 | prfm pldl1keep, [x1] | x1 | - | -
        d50b7423 | dc zva, x3 | x3 | - | 64 s
        d50b7b23 | dc cvau, x3 | x3 | - | 0 l
        d5087623 | dc ivac, x3 | x3 | - | 0 s
        d50b7523 | ic ivau, x3 | x3 | - | 0 l
        d5088323 | tlbi vae1is, x3 | x3 | - | -
        d9601441 | stzg x1, [x2], #16 | x1 x2 | x2 | 16 sw
        d9200841 | stg x1, [x2] | x1 x2 | - | 0 s
        4cdf003e | ld4 {v30.16b, v31.16b, v0.16b, v1.16b}, [x1], #64 | x1 | v30 v31 v0 v1 x1 | 64 lw
        0dc29023 | ld1 {v3.s}[1], [x1], x2 | x1 x2 v3 | v3 x1 | 4 lw
        0d002423 | st3 {v3.b, v4.b, v5.b}[1], [x1] | x1 v3 v4 v5 | - | 3 s
        0d60c423 | ld2r {v3.4h, v4.4h}, [x1] | x1 | v3 v4 | 4 l
        9eaf0041 | fmov v1.d[1], x2 | v1 x2 | v1 | -
        9e670041 | fmov d1, x2 | x2 | v1 | -
        1e622020 | fcmp d1, d2 | v1 v2 | nzcv | -
        1e626c20 | fcsel d0, d1, d2, vs | v1 v2 v | v0 | -
        1e7e0020 | fjcvtzs w0, d1 | v1 | x0 nzcv | -
        1f420c20 | fmadd d0, d1, d2, d3 | v1 v2 v3 | v0 | -
        4e22cc20 | fmla v0.4s, v1.4s, v2.4s | v0 v1 v2 | v0 | -
        4e22d420 | fadd v0.4s, v1.4s, v2.4s | v1 v2 | v0 | -
        6e621c20 | bsl v0.16b, v1.16b, v2.16b | v0 v1 v2 | v0 | -
        6fa2e020 | udot v0.4s, v1.16b, v2.4b[1] | v0 v1 v2 | v0 | -
        0e628020 | smlal v0.4s, v1.4h, v2.4h | v0 v1 v2 | v0 | -
        0e62c020 | smull v0.4s, v1.4h, v2.4h | v1 v2 | v0 | -
        0e624020 | addhn v0.4h, v1.4s, v2.4s | v1 v2 | v0 | -
        4e624020 | addhn2 v0.8h, v1.4s, v2.4s | v0 v1 v2 | v0 | -
        0e612820 | xtn v0.4h, v1.4s | v1 | v0 | -
        4e612820 | xtn2 v0.8h, v1.4s | v0 v1 | v0 | -
        4f1d8420 | shrn2 v0.8h, v1.4s, #3 | v0 v1 | v0 | -
        4ea03820 | suqadd v0.4s, v1.4s | v0 v1 | v0 | -
        4ea06820 | sadalp v0.2d, v1.4s | v0 v1 | v0 | -
        6f7d1420 | usra v0.2d, v1.2d, #3 | v0 v1 | v0 | -
        6f435420 | sli v0.2d, v1.2d, #3 | v0 v1 | v0 | -
        6f7d0420 | ushr v0.2d, v1.2d, #3 | v1 | v0 | -
        6e0c4420 | mov v0.s[1], v1.s[2] | v0 v1 | v0 | -
        4e0c1c20 | mov v0.s[1], w1 | v0 x1 | v0 | -
        4e140420 | dup v0.4s, v1.s[2] | v1 | v0 | -
        4f000420 | movi v0.4s, #1 | - | v0 | -
        4f001420 | orr v0.4s, #1 | v0 | v0 | -
        4e0223e0 | tbl v0.16b, {v31.16b, v0.16b}, v2.16b | v31 v0 v2 | v0 | -
        4e0210a0 | tbx v0.16b, {v5.16b}, v2.16b | v0 v5 v2 | v0 | -
        4e284820 | aese v0.16b, v1.16b | v0 v1 | v0 | -
        4e286820 | aesmc v0.16b, v1.16b | v1 | v0 | -
        5e024020 | sha256h q0, q1, v2.4s | v0 v1 v2 | v0 | -
        cec08420 | sm4e v0.4s, v1.4s | v0 v1 | v0 | -
        ce020c20 | eor3 v0.16b, v1.16b, v2.16b, v3.16b | v1 v2 v3 | v0 | -
        ce628c20 | rax1 v0.2d, v1.2d, v2.2d | v1 v2 | v0 | -
        6e82cc20 | fcmla v0.4s, v1.4s, v2.4s, #90 | v0 v1 v2 | v0 | -
        6e82e420 | fcadd v0.4s, v1.4s, v2.4s, #90 | v1 v2 | v0 | -
    ";

    fn names(text: &str) -> impl Iterator<Item = &str> {
        text.split_whitespace().filter(|&name| name != "-")
    }

    /// `x1 sp v3 nz` as a mask, `-` as an empty one.
    fn mask(text: &str) -> Mask {
        names(text).fold(Mask::NONE, |all, name| {
            all | match (name, name.split_at(1)) {
                ("sp", _) => Mask::x(Reg::SP),
                (_, ("x", n)) if !n.is_empty() => Mask::x(Reg(n.parse().unwrap())),
                (_, ("v", n)) if !n.is_empty() => Mask::v(V(n.parse().unwrap())),
                _ => Mask::flags(
                    name.chars()
                        .fold(0, |all, flag| all | 8 >> "nzcv".find(flag).unwrap() as u8),
                ),
            }
        })
    }

    fn access(text: &str) -> Option<Access> {
        let (bytes, how) = text.split_once(' ')?;
        let has = |letter| how.contains(letter);
        Some(Access {
            bytes: bytes.parse().unwrap(),
            load: has('l'),
            store: has('s'),
            write_back: has('w'),
            ordered: has('o'),
            user: has('u'),
        })
    }

    #[test]
    fn the_facts_of_known_instructions_are_the_manuals() {
        for line in EXAMPLES.lines().filter(|line| line.contains('|')) {
            let mut columns = line.split('|').map(str::trim);
            let mut next = || columns.next().unwrap();
            let (word, _text) = (u32::from_str_radix(next(), 16).unwrap(), next());
            let inst = decode(word);
            assert_eq!(inst.uses(), mask(next()), "uses of {line}");
            assert_eq!(inst.defs(), mask(next()), "defs of {line}");
            assert_eq!(inst.access(), access(next()), "access of {line}");
        }
    }

    #[test]
    fn a_condition_reads_its_flags_and_always_reads_none() {
        // CSEL with HI, then with AL; ADC; ADD.
        assert_eq!(decode(0x9a82_8020).conditions(), 1 << Cond::Hi as u16);
        assert_eq!(decode(0x9a82_e020).conditions(), 0);
        assert_eq!(decode(0x9a02_0020).conditions(), 1 << Cond::Cs as u16);
        assert_eq!(decode(0x8b02_0020).conditions(), 0);
    }

    #[test]
    fn a_branch_says_where_it_goes() {
        assert_eq!(decode(0x1400_0002).flow(), Flow::Jump(8));
        assert_eq!(decode(0x97ff_ffff).flow(), Flow::Call(-4));
        assert_eq!(decode(0x5400_0040).flow(), Flow::Cond(8));
        // B.AL.
        assert_eq!(decode(0x5400_004e).flow(), Flow::Jump(8));
        assert_eq!(decode(0xd61f_0020).flow(), Flow::JumpReg);
        assert_eq!(decode(0xd63f_0020).flow(), Flow::CallReg);
        // RETAA.
        assert_eq!(decode(0xd65f_0bff).flow(), Flow::Ret);
        assert_eq!(decode(0xd400_0001).flow(), Flow::Exception);
        assert_eq!(decode(0x0000_0000).flow(), Flow::Exception);
        assert_eq!(decode(0xd503_201f).flow(), Flow::Next);
    }
}
