//! The typed instruction.
//!
//! Variants group instructions that mean the same but for an operation, a width or a signedness, so
//! aliases and forms that differ only in how an immediate is stored (`LDR` and `LDUR`, `MOVI`'s
//! shifts) come out alike. Immediates are resolved: a bitmask, an FP constant and a vector constant
//! to their bits, offsets to signed bytes. Offsets of branches, literals and ADR are relative to
//! the instruction's own address, ADRP's to that address with its low 12 bits cleared.

/// A general register: 0 to 30, [`Reg::SP`] or [`Reg::ZR`]. The operand itself says which of the
/// two number 31 is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Reg(pub u8);
impl Reg {
    /// The stack pointer.
    pub const SP: Reg = Reg(31);
    /// Reads as zero; a write goes nowhere.
    pub const ZR: Reg = Reg(32);
    /// The link register, x30.
    pub const LR: Reg = Reg(30);
}

/// A vector register, 0 to 31, whatever part of it the instruction uses.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct V(pub u8);

/// The size of an element, an FP value or a memory access.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(u8)]
pub enum Size {
    B,
    H,
    S,
    D,
    Q,
}
impl Size {
    /// The logarithm of its bytes.
    #[must_use]
    pub const fn log2(self) -> u32 {
        self as u32
    }
    /// 1 to 16.
    #[must_use]
    pub const fn bytes(self) -> u32 {
        1 << self as u32
    }
    /// 8 to 128.
    #[must_use]
    pub const fn bits(self) -> u32 {
        8 << self as u32
    }
    /// The size of two raised to `n` bytes, `n` at most 4.
    #[must_use]
    pub const fn of(n: u32) -> Size {
        match n {
            0 => Size::B,
            1 => Size::H,
            2 => Size::S,
            3 => Size::D,
            _ => Size::Q,
        }
    }
}

/// How much of the vector registers an operation covers. The rest of the destination becomes zero.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Lanes {
    /// The lowest element alone: the scalar forms.
    One,
    /// The low 64 bits.
    Low,
    /// All 128 bits.
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Shift {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

/// How a register operand is extended to 64 bits, as the encoding numbers it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Extend {
    Uxtb,
    Uxth,
    Uxtw,
    Uxtx,
    Sxtb,
    Sxth,
    Sxtw,
    Sxtx,
}

/// A condition, as the encoding numbers it. 14 and 15 are both "always".
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Cond {
    Eq,
    Ne,
    Cs,
    Cc,
    Mi,
    Pl,
    Vs,
    Vc,
    Hi,
    Ls,
    Ge,
    Lt,
    Gt,
    Le,
    Al,
    Nv,
}

/// A register's write-back: before the access, after it, or none.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Wb {
    No,
    Pre,
    Post,
}

/// The address of a single access.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Addr {
    /// `rn + off`. With `Wb::Post` the access is at `rn`, and `rn + off` is written back.
    Imm { rn: Reg, wb: Wb, off: i32 },
    /// `rn + (extend(rm) << shift)`; `ext` is one of `Uxtw`, `Uxtx`, `Sxtw`, `Sxtx`.
    Reg {
        rn: Reg,
        rm: Reg,
        ext: Extend,
        shift: u8,
    },
}

/// The write-back of a vector structure load or store.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Post {
    No,
    /// By the bytes transferred.
    Bytes,
    Reg(Reg),
}

/// What a load does to a value narrower than its register.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Fill {
    /// Zeroes up to bit 63.
    Zero,
    /// The sign up to bit 31, zeroes above.
    Sign32,
    /// The sign up to bit 63.
    Sign64,
}

/// The order a single load or store keeps with the accesses around it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Order {
    No,
    /// LDAR and STLR: acquire or release, and in one order with each other.
    Strong,
    /// LDAPR and LDAPUR: acquire. STLUR has `Strong`.
    Weak,
    /// LDLAR and STLLR, which name a region; without the regions they are LDAR and STLR.
    Region,
}

/// A pointer-authentication key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Key {
    Ia,
    Ib,
    Da,
    Db,
}

/// The authentication a branch does on its target first.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Auth {
    No,
    With { key: Key, modifier: Reg },
}

/// A system register as the encoding names it: op0:op1:CRn:CRm:op2, bits 20 to 5 of MRS and MSR,
/// bit 20 always set.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SysReg(pub u16);

/// The operation of SYS and SYSL: op1:CRn:CRm:op2, bits 18 to 5 of the encoding.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SysOp(pub u16);

/// Enums of operations, each with the mnemonic Arm gives it.
macro_rules! ops {
    ($($(#[$m:meta])* $n:ident { $($(#[$v:meta])* $op:ident = $s:literal),* $(,)? })*) => {$(
        $(#[$m])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        #[repr(u8)]
        pub enum $n { $(#[doc = concat!("`", $s, "`")] $(#[$v])* $op),* }
        impl $n {
            /// Every operation, in order.
            pub const ALL: &[$n] = &[$($n::$op),*];
            /// The mnemonic.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $($n::$op => $s),* }
            }
        }
    )*};
}

ops! {
    LogicOp { And = "and", Orr = "orr", Eor = "eor", Ands = "ands" }
    /// The bitfield moves: the bits outside the field become its sign, stay, or become zero.
    BitfieldOp { Sbfm = "sbfm", Bfm = "bfm", Ubfm = "ubfm" }
    MovOp { Movn = "movn", Movz = "movz", Movk = "movk" }
    SelOp { Csel = "csel", Csinc = "csinc", Csinv = "csinv", Csneg = "csneg" }
    MinMaxOp { Smax = "smax", Umax = "umax", Smin = "smin", Umin = "umin" }
    /// Operations on one general register. `Rev` reverses all bytes of the register, `Rev32` those
    /// of each word.
    UnaryOp {
        Rbit = "rbit", Rev16 = "rev16", Rev32 = "rev32", Rev = "rev", Clz = "clz", Cls = "cls",
        Ctz = "ctz", Cnt = "cnt", Abs = "abs",
    }
    BranchOp { Br = "br", Blr = "blr", Ret = "ret" }
    ExcOp { Svc = "svc", Hvc = "hvc", Smc = "smc", Brk = "brk", Hlt = "hlt", Dcps1 = "dcps1", Dcps2 = "dcps2", Dcps3 = "dcps3" }
    /// Hints: every one may be taken for `Nop`, but the waiting ones, which would then spin.
    HintOp {
        Nop = "nop", Yield = "yield", Wfe = "wfe", Wfi = "wfi", Sev = "sev", Sevl = "sevl", Dgh = "dgh", Esb = "esb",
        Psb = "psb csync", Tsb = "tsb csync", Csdb = "csdb", Clrbhb = "clrbhb",
        Bti = "bti", BtiC = "bti c", BtiJ = "bti j", BtiJc = "bti jc", Other = "hint",
    }
    BarrierOp { Dsb = "dsb", DsbNxs = "dsbnxs", Dmb = "dmb", Isb = "isb", Sb = "sb", Clrex = "clrex" }
    /// The fields of PSTATE that MSR writes from an immediate.
    PstateField {
        Uao = "UAO", Pan = "PAN", SpSel = "SPSel", AllInt = "ALLINT", Ssbs = "SSBS", Dit = "DIT", Tco = "TCO",
        DaifSet = "DAIFSet", DaifClr = "DAIFClr",
    }
    FlagOp { Cfinv = "cfinv", Xaflag = "xaflag", Axflag = "axflag" }
    /// What an atomic writes back, from what it read and `rs`. `Clr` is and-not.
    AtomicOp {
        Add = "ldadd", Clr = "ldclr", Eor = "ldeor", Set = "ldset", Smax = "ldsmax", Smin = "ldsmin",
        Umax = "ldumax", Umin = "ldumin", Swp = "swp",
    }
    TagBulkOp { Ldgm = "ldgm", Stgm = "stgm", Stzgm = "stzgm" }
    /// Rounding of a conversion to an integer: to nearest with ties to even, up, down, to zero,
    /// ties away from zero.
    Round { N = "n", P = "p", M = "m", Z = "z", A = "a" }
    Fp1Op {
        Mov = "fmov", Abs = "fabs", Neg = "fneg", Sqrt = "fsqrt",
        RintN = "frintn", RintP = "frintp", RintM = "frintm", RintZ = "frintz", RintA = "frinta",
        /// As FPCR rounds, telling of an inexact result.
        RintX = "frintx",
        RintI = "frinti",
        Rint32Z = "frint32z", Rint32X = "frint32x", Rint64Z = "frint64z", Rint64X = "frint64x",
    }
    Fp2Op {
        Mul = "fmul", Div = "fdiv", Add = "fadd", Sub = "fsub", Max = "fmax", Min = "fmin", MaxNm = "fmaxnm",
        MinNm = "fminnm", Nmul = "fnmul",
    }
    /// `a + n*m`, `a - n*m`, `-a - n*m`, `-a + n*m`, each rounded once.
    Fp3Op { Madd = "fmadd", Msub = "fmsub", Nmadd = "fnmadd", Nmsub = "fnmsub" }
    /// Two vectors in, one out, each element from the elements at its place unless the operation
    /// says otherwise. The destination is read too by those [`V3Op::accumulates`] names.
    V3Op {
        Shadd = "shadd", Uhadd = "uhadd", Srhadd = "srhadd", Urhadd = "urhadd", Shsub = "shsub", Uhsub = "uhsub",
        Sqadd = "sqadd", Uqadd = "uqadd", Sqsub = "sqsub", Uqsub = "uqsub",
        Cmgt = "cmgt", Cmhi = "cmhi", Cmge = "cmge", Cmhs = "cmhs", Cmeq = "cmeq", Cmtst = "cmtst",
        Sshl = "sshl", Ushl = "ushl", Sqshl = "sqshl", Uqshl = "uqshl", Srshl = "srshl", Urshl = "urshl",
        Sqrshl = "sqrshl", Uqrshl = "uqrshl",
        Smax = "smax", Umax = "umax", Smin = "smin", Umin = "umin", Sabd = "sabd", Uabd = "uabd", Saba = "saba",
        Uaba = "uaba",
        Add = "add", Sub = "sub", Mla = "mla", Mls = "mls", Mul = "mul", Pmul = "pmul",
        Smaxp = "smaxp", Umaxp = "umaxp", Sminp = "sminp", Uminp = "uminp", Addp = "addp",
        Sqdmulh = "sqdmulh", Sqrdmulh = "sqrdmulh", Sqrdmlah = "sqrdmlah", Sqrdmlsh = "sqrdmlsh",
        And = "and", Bic = "bic", Orr = "orr", Orn = "orn", Eor = "eor", Bsl = "bsl", Bit = "bit", Bif = "bif",
        Fmaxnm = "fmaxnm", Fminnm = "fminnm", Fmaxnmp = "fmaxnmp", Fminnmp = "fminnmp", Fmla = "fmla", Fmls = "fmls",
        Fadd = "fadd", Fsub = "fsub", Faddp = "faddp", Fabd = "fabd", Fmulx = "fmulx", Fmul = "fmul", Fdiv = "fdiv",
        Fcmeq = "fcmeq", Fcmge = "fcmge", Fcmgt = "fcmgt", Facge = "facge", Facgt = "facgt",
        Fmax = "fmax", Fmin = "fmin", Fmaxp = "fmaxp", Fminp = "fminp", Frecps = "frecps", Frsqrts = "frsqrts",
        Uzp1 = "uzp1", Uzp2 = "uzp2", Trn1 = "trn1", Trn2 = "trn2", Zip1 = "zip1", Zip2 = "zip2",
        /// From here on `esz` is the destination's element; the sources' are a quarter, or a half
        /// of it.
        Sdot = "sdot", Udot = "udot", Usdot = "usdot", Sudot = "sudot", Smmla = "smmla", Ummla = "ummla",
        Usmmla = "usmmla", Bfdot = "bfdot", Bfmmla = "bfmmla", Bfmlalb = "bfmlalb", Bfmlalt = "bfmlalt",
        Fmlal = "fmlal", Fmlal2 = "fmlal2", Fmlsl = "fmlsl", Fmlsl2 = "fmlsl2",
    }
    /// Two vectors in, one out, with sources and destination of different widths. `esz` is the
    /// narrow element.
    V3LongOp {
        Saddl = "saddl", Uaddl = "uaddl", Saddw = "saddw", Uaddw = "uaddw", Ssubl = "ssubl", Usubl = "usubl",
        Ssubw = "ssubw", Usubw = "usubw", Addhn = "addhn", Raddhn = "raddhn", Subhn = "subhn", Rsubhn = "rsubhn",
        Sabal = "sabal", Uabal = "uabal", Sabdl = "sabdl", Uabdl = "uabdl", Smlal = "smlal", Umlal = "umlal",
        Smlsl = "smlsl", Umlsl = "umlsl", Smull = "smull", Umull = "umull", Pmull = "pmull",
        Sqdmlal = "sqdmlal", Sqdmlsl = "sqdmlsl", Sqdmull = "sqdmull",
    }
    /// One vector in, one out. `esz` is the element of both, but for the pairwise long and
    /// accumulating ones, where it is the source's.
    V2Op {
        Rev64 = "rev64", Rev32 = "rev32", Rev16 = "rev16", Saddlp = "saddlp", Uaddlp = "uaddlp", Sadalp = "sadalp",
        Uadalp = "uadalp", Suqadd = "suqadd", Usqadd = "usqadd", Cls = "cls", Clz = "clz", Cnt = "cnt", Not = "not",
        Rbit = "rbit", Sqabs = "sqabs", Sqneg = "sqneg", Abs = "abs", Neg = "neg",
        /// Compared with zero.
        Cmgt = "cmgt", Cmge = "cmge", Cmeq = "cmeq", Cmle = "cmle", Cmlt = "cmlt",
        Fcmgt = "fcmgt", Fcmge = "fcmge", Fcmeq = "fcmeq", Fcmle = "fcmle", Fcmlt = "fcmlt",
        Fabs = "fabs", Fneg = "fneg", Fsqrt = "fsqrt",
        Frintn = "frintn", Frintm = "frintm", Frintp = "frintp", Frintz = "frintz", Frinta = "frinta",
        Frintx = "frintx", Frinti = "frinti",
        Frint32z = "frint32z", Frint32x = "frint32x", Frint64z = "frint64z", Frint64x = "frint64x",
        Fcvtns = "fcvtns", Fcvtnu = "fcvtnu", Fcvtms = "fcvtms", Fcvtmu = "fcvtmu", Fcvtps = "fcvtps",
        Fcvtpu = "fcvtpu", Fcvtzs = "fcvtzs", Fcvtzu = "fcvtzu", Fcvtas = "fcvtas", Fcvtau = "fcvtau",
        Scvtf = "scvtf", Ucvtf = "ucvtf",
        Urecpe = "urecpe", Ursqrte = "ursqrte", Frecpe = "frecpe", Frsqrte = "frsqrte", Frecpx = "frecpx",
    }
    /// One vector in, one of half its element width out (`esz` is the destination's). With
    /// `Lanes::Full` the result goes into the upper half and the lower stays.
    VNarrowOp {
        Xtn = "xtn", Sqxtn = "sqxtn", Uqxtn = "uqxtn", Sqxtun = "sqxtun", Fcvtn = "fcvtn", Fcvtxn = "fcvtxn",
        Bfcvtn = "bfcvtn",
    }
    /// All elements of a vector to one. The long sums' result is twice as wide as `esz`.
    VAcrossOp {
        Saddlv = "saddlv", Uaddlv = "uaddlv", Smaxv = "smaxv", Umaxv = "umaxv", Sminv = "sminv", Uminv = "uminv",
        Addv = "addv", Fmaxnmv = "fmaxnmv", Fminnmv = "fminnmv", Fmaxv = "fmaxv", Fminv = "fminv",
    }
    /// The two elements of a vector to one.
    VPairOp { Addp = "addp", Fmaxnmp = "fmaxnmp", Fminnmp = "fminnmp", Faddp = "faddp", Fmaxp = "fmaxp", Fminp = "fminp" }
    /// Shifts by an immediate, each element to one as wide. `Sri` and `Sli` keep the destination's
    /// bits they do not write; the `sra` ones add to it.
    VShiftOp {
        Sshr = "sshr", Ushr = "ushr", Ssra = "ssra", Usra = "usra", Srshr = "srshr", Urshr = "urshr",
        Srsra = "srsra", Ursra = "ursra", Sri = "sri", Shl = "shl", Sli = "sli", Sqshlu = "sqshlu", Sqshl = "sqshl",
        Uqshl = "uqshl",
    }
    /// Shifts right by an immediate into elements half as wide.
    VShiftNarrowOp {
        Shrn = "shrn", Rshrn = "rshrn", Sqshrn = "sqshrn", Uqshrn = "uqshrn", Sqrshrn = "sqrshrn",
        Uqrshrn = "uqrshrn", Sqshrun = "sqshrun", Sqrshrun = "sqrshrun",
    }
    VImmOp { Mov = "movi", Orr = "orr", Bic = "bic" }
    Crypto2Op {
        Aese = "aese", Aesd = "aesd", Aesmc = "aesmc", Aesimc = "aesimc", Sha1h = "sha1h", Sha1su1 = "sha1su1",
        Sha256su0 = "sha256su0", Sha512su0 = "sha512su0", Sm4e = "sm4e",
    }
    Crypto3Op {
        Sha1c = "sha1c", Sha1p = "sha1p", Sha1m = "sha1m", Sha1su0 = "sha1su0", Sha256h = "sha256h",
        Sha256h2 = "sha256h2", Sha256su1 = "sha256su1", Sha512h = "sha512h", Sha512h2 = "sha512h2",
        Sha512su1 = "sha512su1", Rax1 = "rax1", Sm3partw1 = "sm3partw1", Sm3partw2 = "sm3partw2", Sm4ekey = "sm4ekey",
    }
    Crypto4Op { Eor3 = "eor3", Bcax = "bcax", Sm3ss1 = "sm3ss1" }
    Sm3ttOp { Tt1a = "sm3tt1a", Tt1b = "sm3tt1b", Tt2a = "sm3tt2a", Tt2b = "sm3tt2b" }
}

/// One instruction. `sf` is true for the 64-bit form; the 32-bit form reads the low halves and
/// clears the upper half of its destination.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Inst {
    /// No instruction of the architecture, or one that is reserved. Running it is an Undefined
    /// Instruction exception.
    Undefined(u32),
    /// Some word of SVE, SME or Apple's AMX. Not looked into: whether it is allocated is not said.
    Sve(u32),
    Sme(u32),
    Amx(u32),

    // Integers.
    Adr {
        rd: Reg,
        off: i32,
    },
    Adrp {
        rd: Reg,
        off: i64,
    },
    AddSubImm {
        sf: bool,
        sub: bool,
        s: bool,
        rd: Reg,
        rn: Reg,
        imm: u32,
    },
    AddSubReg {
        sf: bool,
        sub: bool,
        s: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        shift: Shift,
        amount: u8,
    },
    AddSubExt {
        sf: bool,
        sub: bool,
        s: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        ext: Extend,
        amount: u8,
    },
    /// ADC and SBC, which adds the inverse of `rm`.
    AddSubCarry {
        sf: bool,
        sub: bool,
        s: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    LogicImm {
        sf: bool,
        op: LogicOp,
        rd: Reg,
        rn: Reg,
        imm: u64,
    },
    /// `invert`: with the inverse of the shifted `rm` (BIC, ORN, EON, BICS).
    LogicReg {
        sf: bool,
        op: LogicOp,
        invert: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        shift: Shift,
        amount: u8,
    },
    MovWide {
        sf: bool,
        op: MovOp,
        rd: Reg,
        imm: u16,
        shift: u8,
    },
    Bitfield {
        sf: bool,
        op: BitfieldOp,
        rd: Reg,
        rn: Reg,
        immr: u8,
        imms: u8,
    },
    Extr {
        sf: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        lsb: u8,
    },
    ShiftReg {
        sf: bool,
        op: Shift,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    Div {
        sf: bool,
        signed: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    /// `c`: the Castagnoli polynomial. `rm` is read in `size`.
    Crc32 {
        c: bool,
        size: Size,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    MulAdd {
        sf: bool,
        sub: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        ra: Reg,
    },
    /// 64 bits plus or minus 32 by 32 bits.
    MulAddLong {
        signed: bool,
        sub: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        ra: Reg,
    },
    MulHigh {
        signed: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    Unary {
        sf: bool,
        op: UnaryOp,
        rd: Reg,
        rn: Reg,
    },
    MinMax {
        sf: bool,
        op: MinMaxOp,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    /// `imm` is sign-extended for SMAX and SMIN, zero-extended for the others.
    MinMaxImm {
        sf: bool,
        op: MinMaxOp,
        rd: Reg,
        rn: Reg,
        imm: i16,
    },
    CondSel {
        sf: bool,
        op: SelOp,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        cond: Cond,
    },
    /// Compares (`sub`: CMP, else CMN) where `cond` holds, else sets the flags to `nzcv`.
    CondCmpReg {
        sf: bool,
        sub: bool,
        rn: Reg,
        rm: Reg,
        nzcv: u8,
        cond: Cond,
    },
    CondCmpImm {
        sf: bool,
        sub: bool,
        rn: Reg,
        imm: u8,
        nzcv: u8,
        cond: Cond,
    },
    /// Rotates `rn` right and takes the flags in `mask` from its low four bits.
    Rmif {
        rn: Reg,
        rotate: u8,
        mask: u8,
    },
    /// N, Z and V of an 8- or 16-bit value; C stays.
    Setf {
        size: Size,
        rn: Reg,
    },
    Flag {
        op: FlagOp,
    },

    // Pointer authentication and memory tags.
    /// PAC* signs, AUT* authenticates `rd` in place. `hint`: a form that is a NOP on a CPU without
    /// the feature.
    Pac {
        auth: bool,
        key: Key,
        rd: Reg,
        modifier: Reg,
        hint: bool,
    },
    Xpac {
        data: bool,
        rd: Reg,
        hint: bool,
    },
    Pacga {
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    AddTag {
        sub: bool,
        rd: Reg,
        rn: Reg,
        off: u16,
        tag: u8,
    },
    SubPtr {
        s: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    Irg {
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    Gmi {
        rd: Reg,
        rn: Reg,
        rm: Reg,
    },
    /// STG, ST2G (`pair`), STZG and STZ2G (`zero`).
    StoreTag {
        zero: bool,
        pair: bool,
        rt: Reg,
        rn: Reg,
        wb: Wb,
        off: i32,
    },
    LoadTag {
        rt: Reg,
        rn: Reg,
        off: i32,
    },
    TagBulk {
        op: TagBulkOp,
        rt: Reg,
        rn: Reg,
    },
    StoreTagPair {
        rt: Reg,
        rt2: Reg,
        rn: Reg,
        wb: Wb,
        off: i32,
    },

    // Control.
    B {
        off: i32,
    },
    Bl {
        off: i32,
    },
    /// `hinted`: BC.cond, a hint that the branch goes the same way each time.
    BCond {
        cond: Cond,
        hinted: bool,
        off: i32,
    },
    Cbz {
        sf: bool,
        nz: bool,
        rt: Reg,
        off: i32,
    },
    Tbz {
        nz: bool,
        rt: Reg,
        bit: u8,
        off: i32,
    },
    BranchReg {
        op: BranchOp,
        rn: Reg,
        auth: Auth,
    },
    /// The key of ERETAA and ERETAB, whose modifier is SP.
    Eret {
        key: Option<Key>,
    },
    Drps,
    Exc {
        op: ExcOp,
        imm: u16,
    },

    // System.
    /// `imm` is the hint's number, CRm:op2.
    Hint {
        op: HintOp,
        imm: u8,
    },
    /// WFET and WFIT (`irq`): wait until an event, or the counter passes `rt`.
    WaitUntil {
        irq: bool,
        rt: Reg,
    },
    /// `option` is CRm: for DMB and DSB the domain and the accesses.
    Barrier {
        op: BarrierOp,
        option: u8,
    },
    MsrImm {
        field: PstateField,
        imm: u8,
    },
    Msr {
        reg: SysReg,
        rt: Reg,
    },
    Mrs {
        rt: Reg,
        reg: SysReg,
    },
    Sys {
        op: SysOp,
        rt: Reg,
    },
    Sysl {
        rt: Reg,
        op: SysOp,
    },

    // Memory, general registers.
    /// `user`: checked as an EL0 access (LDTR).
    Load {
        size: Size,
        fill: Fill,
        order: Order,
        user: bool,
        rt: Reg,
        addr: Addr,
    },
    Store {
        size: Size,
        order: Order,
        user: bool,
        rt: Reg,
        addr: Addr,
    },
    LoadLit {
        size: Size,
        fill: Fill,
        rt: Reg,
        off: i32,
    },
    /// Two registers of `size` each. LDPSW has `Fill::Sign64`. `nt`: the non-temporal form, a hint.
    LoadPair {
        size: Size,
        fill: Fill,
        nt: bool,
        rt: Reg,
        rt2: Reg,
        rn: Reg,
        wb: Wb,
        off: i32,
    },
    StorePair {
        size: Size,
        nt: bool,
        rt: Reg,
        rt2: Reg,
        rn: Reg,
        wb: Wb,
        off: i32,
    },
    /// LDRAA and LDRAB: the base is authenticated with a zero modifier first. `wb`: `No` or `Pre`.
    LoadAuth {
        key: Key,
        rt: Reg,
        rn: Reg,
        wb: Wb,
        off: i32,
    },
    LoadEx {
        size: Size,
        acquire: bool,
        rt: Reg,
        rn: Reg,
    },
    StoreEx {
        size: Size,
        release: bool,
        rs: Reg,
        rt: Reg,
        rn: Reg,
    },
    LoadExPair {
        size: Size,
        acquire: bool,
        rt: Reg,
        rt2: Reg,
        rn: Reg,
    },
    StoreExPair {
        size: Size,
        release: bool,
        rs: Reg,
        rt: Reg,
        rt2: Reg,
        rn: Reg,
    },
    /// `rs` is compared with, and receives, what was in memory; `rt` is stored where they were
    /// equal.
    Cas {
        size: Size,
        acquire: bool,
        release: bool,
        rs: Reg,
        rt: Reg,
        rn: Reg,
    },
    /// The same on `rs` and its next, `rt` and its next, each of `size`.
    CasPair {
        size: Size,
        acquire: bool,
        release: bool,
        rs: Reg,
        rt: Reg,
        rn: Reg,
    },
    /// `rt` receives what was in memory; ZR there is the store form.
    Atomic {
        op: AtomicOp,
        size: Size,
        acquire: bool,
        release: bool,
        rs: Reg,
        rt: Reg,
        rn: Reg,
    },
    /// PRFM and PRFUM; `op` is the operation as the encoding numbers it. Never faults.
    Prefetch {
        op: u8,
        addr: Addr,
    },
    PrefetchLit {
        op: u8,
        off: i32,
    },
    /// 64 bytes in one access, `rt` to `rt + 7`.
    Load64 {
        rt: Reg,
        rn: Reg,
    },
    Store64 {
        rt: Reg,
        rn: Reg,
    },
    /// ST64BV and ST64BV0 (`el0`): with a status in `rs`.
    Store64Status {
        el0: bool,
        rs: Reg,
        rt: Reg,
        rn: Reg,
    },

    // Memory, vector registers.
    VLoad {
        size: Size,
        vt: V,
        addr: Addr,
    },
    VStore {
        size: Size,
        vt: V,
        addr: Addr,
    },
    VLoadLit {
        size: Size,
        vt: V,
        off: i32,
    },
    VLoadPair {
        size: Size,
        nt: bool,
        vt: V,
        vt2: V,
        rn: Reg,
        wb: Wb,
        off: i32,
    },
    VStorePair {
        size: Size,
        nt: bool,
        vt: V,
        vt2: V,
        rn: Reg,
        wb: Wb,
        off: i32,
    },
    /// LD1 to LD4 and ST1 to ST4 on whole registers, `vt` and the `regs - 1` after it (31 is
    /// followed by 0). `interleave`: element by element (LD2, LD3, LD4), else register after
    /// register (LD1).
    VMulti {
        load: bool,
        esz: Size,
        q: bool,
        regs: u8,
        interleave: bool,
        vt: V,
        rn: Reg,
        post: Post,
    },
    /// One structure of `regs` elements, to or from lane `lane` of each register.
    VLane {
        load: bool,
        esz: Size,
        lane: u8,
        regs: u8,
        vt: V,
        rn: Reg,
        post: Post,
    },
    /// LD1R to LD4R: one structure, each element to all lanes of its register.
    VLoadDup {
        esz: Size,
        q: bool,
        regs: u8,
        vt: V,
        rn: Reg,
        post: Post,
    },

    // FP scalars. The rest of the destination register becomes zero.
    /// FMOV to a general register; `top`: from bits 64 to 127. Zero-extended, `sf` or not.
    FmovToGp {
        sf: bool,
        size: Size,
        top: bool,
        rd: Reg,
        vn: V,
    },
    /// FMOV from a general register; `top`: into bits 64 to 127, the low half stays.
    FmovFromGp {
        sf: bool,
        size: Size,
        top: bool,
        vd: V,
        rn: Reg,
    },
    /// `fbits` fraction bits, 0 in the plain integer form.
    FpToInt {
        sf: bool,
        signed: bool,
        round: Round,
        size: Size,
        fbits: u8,
        rd: Reg,
        vn: V,
    },
    IntToFp {
        sf: bool,
        signed: bool,
        size: Size,
        fbits: u8,
        vd: V,
        rn: Reg,
    },
    /// JavaScript's conversion: modulo 2 to the 32, Z set where it was exact, N, C and V cleared.
    Fjcvtzs {
        rd: Reg,
        vn: V,
    },
    Fp1 {
        op: Fp1Op,
        size: Size,
        vd: V,
        vn: V,
    },
    Fp2 {
        op: Fp2Op,
        size: Size,
        vd: V,
        vn: V,
        vm: V,
    },
    Fp3 {
        op: Fp3Op,
        size: Size,
        vd: V,
        vn: V,
        vm: V,
        va: V,
    },
    Fcvt {
        from: Size,
        to: Size,
        vd: V,
        vn: V,
    },
    /// Single to BFloat16.
    Bfcvt {
        vd: V,
        vn: V,
    },
    /// `signal`: FCMPE, which raises Invalid Operation for a quiet NaN too.
    Fcmp {
        signal: bool,
        size: Size,
        vn: V,
        vm: V,
    },
    FcmpZero {
        signal: bool,
        size: Size,
        vn: V,
    },
    Fccmp {
        signal: bool,
        size: Size,
        vn: V,
        vm: V,
        nzcv: u8,
        cond: Cond,
    },
    Fcsel {
        size: Size,
        vd: V,
        vn: V,
        vm: V,
        cond: Cond,
    },
    FmovImm {
        size: Size,
        vd: V,
        bits: u64,
    },

    // Vectors.
    V3 {
        op: V3Op,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
        vm: V,
    },
    /// The same operations with one element of `vm` in the place of all. For the dot products and
    /// widening multiplies the element is a group as wide as they take for one result.
    VElem {
        op: V3Op,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
        vm: V,
        idx: u8,
    },
    /// `Lanes::Full` takes the narrow sources from, or puts the narrow result into, the upper
    /// halves; `Low` the lower.
    V3Long {
        op: V3LongOp,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
        vm: V,
    },
    VElemLong {
        op: V3LongOp,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
        vm: V,
        idx: u8,
    },
    V2 {
        op: V2Op,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
    },
    VNarrow {
        op: VNarrowOp,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
    },
    /// FCVTL and FCVTL2 (`q`): `esz` is the source's element.
    Fcvtl {
        esz: Size,
        q: bool,
        vd: V,
        vn: V,
    },
    /// SHLL: each element of `esz`, shifted left by its own width into one twice as wide.
    Shll {
        esz: Size,
        q: bool,
        vd: V,
        vn: V,
    },
    VAcross {
        op: VAcrossOp,
        esz: Size,
        q: bool,
        vd: V,
        vn: V,
    },
    VPair {
        op: VPairOp,
        esz: Size,
        vd: V,
        vn: V,
    },
    /// Right shifts by 1 to the element's width, left shifts by 0 to one less.
    VShift {
        op: VShiftOp,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
        amount: u8,
    },
    /// `esz` is the destination's element.
    VShiftNarrow {
        op: VShiftNarrowOp,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
        amount: u8,
    },
    /// SSHLL and USHLL: `esz` is the source's element. By 0 they are SXTL and UXTL.
    VShiftLong {
        signed: bool,
        esz: Size,
        q: bool,
        vd: V,
        vn: V,
        amount: u8,
    },
    /// Conversion with `fbits` fraction bits, to an integer (rounding to zero) or from one.
    VFixed {
        to_int: bool,
        signed: bool,
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
        fbits: u8,
    },
    VDup {
        esz: Size,
        lanes: Lanes,
        vd: V,
        vn: V,
        idx: u8,
    },
    VDupGp {
        esz: Size,
        q: bool,
        vd: V,
        rn: Reg,
    },
    VIns {
        esz: Size,
        vd: V,
        idx: u8,
        vn: V,
        from: u8,
    },
    VInsGp {
        esz: Size,
        vd: V,
        idx: u8,
        rn: Reg,
    },
    /// SMOV and UMOV.
    VToGp {
        sf: bool,
        signed: bool,
        esz: Size,
        rd: Reg,
        vn: V,
        idx: u8,
    },
    /// `imm` is the constant of each 64 bits: MVNI's is inverted already, FMOV's in its FP format,
    /// ORR's and BIC's as shifted.
    VImm {
        op: VImmOp,
        q: bool,
        vd: V,
        imm: u64,
    },
    /// Bytes `idx` and on of `vn` followed by `vm`.
    VExt {
        q: bool,
        vd: V,
        vn: V,
        vm: V,
        idx: u8,
    },
    /// TBL, and TBX (`keep`), which keeps the destination's byte where the index is outside the
    /// `regs` registers.
    VTable {
        keep: bool,
        q: bool,
        regs: u8,
        vd: V,
        vn: V,
        vm: V,
    },
    /// `rot` in quarter turns.
    Fcmla {
        rot: u8,
        esz: Size,
        q: bool,
        vd: V,
        vn: V,
        vm: V,
    },
    FcmlaElem {
        rot: u8,
        esz: Size,
        q: bool,
        vd: V,
        vn: V,
        vm: V,
        idx: u8,
    },
    /// `rot` in quarter turns, 1 or 3.
    Fcadd {
        rot: u8,
        esz: Size,
        q: bool,
        vd: V,
        vn: V,
        vm: V,
    },
    Crypto2 {
        op: Crypto2Op,
        vd: V,
        vn: V,
    },
    Crypto3 {
        op: Crypto3Op,
        vd: V,
        vn: V,
        vm: V,
    },
    Crypto4 {
        op: Crypto4Op,
        vd: V,
        vn: V,
        vm: V,
        va: V,
    },
    Xar {
        vd: V,
        vn: V,
        vm: V,
        rotate: u8,
    },
    Sm3tt {
        op: Sm3ttOp,
        vd: V,
        vn: V,
        vm: V,
        idx: u8,
    },
}

const _: () = assert!(size_of::<Inst>() == 16);
