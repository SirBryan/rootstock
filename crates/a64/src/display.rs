//! Instructions as text: LLVM's syntax without its aliases, so that the two can be compared.
//!
//! What [`Inst`] does not tell apart prints alike too: `ldur` as `ldr`, the forms of `movi` as one
//! 64-bit constant.

use core::fmt::{Display, Formatter, Result};

use crate::inst::*;
use crate::sysreg::Numbered;

struct Gp(Reg, bool);
impl Display for Gp {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let Gp(Reg(n), wide) = *self;
        match (n, wide) {
            (31, true) => f.write_str("sp"),
            (31, false) => f.write_str("wsp"),
            (32, true) => f.write_str("xzr"),
            (32, false) => f.write_str("wzr"),
            (_, true) => write!(f, "x{n}"),
            (_, false) => write!(f, "w{n}"),
        }
    }
}

/// `x5`, `sp`, `xzr`.
impl Display for Reg {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        Gp(*self, true).fmt(f)
    }
}

fn letter(size: Size) -> char {
    match size {
        Size::B => 'b',
        Size::H => 'h',
        Size::S => 's',
        Size::D => 'd',
        Size::Q => 'q',
    }
}

/// A register by the size of its scalar.
struct Fp(V, Size);
impl Display for Fp {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}{}", letter(self.1), self.0.0)
    }
}

/// A register by its arrangement: `v3.8h`, `d3` for a scalar.
struct Vec(V, Size, Lanes);
impl Display for Vec {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let count = match self.2 {
            Lanes::One => return Fp(self.0, self.1).fmt(f),
            Lanes::Low => 8 >> self.1.log2(),
            Lanes::Full => 16 >> self.1.log2(),
        };
        write!(f, "v{}.{count}{}", self.0.0, letter(self.1))
    }
}

struct Elem(V, Size, u8);
impl Display for Elem {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "v{}.{}[{}]", self.0.0, letter(self.1), self.2)
    }
}

fn lanes(q: bool) -> Lanes {
    if q { Lanes::Full } else { Lanes::Low }
}
/// Whole registers where the operation reads or writes more than the low half.
fn whole(lanes: Lanes) -> Lanes {
    if lanes == Lanes::One {
        Lanes::One
    } else {
        Lanes::Full
    }
}
fn double(size: Size) -> Size {
    Size::of(size.log2() + 1)
}
fn quarter(size: Size) -> Size {
    Size::of(size.log2() - 2)
}
fn half(size: Size) -> Size {
    Size::of(size.log2() - 1)
}

impl Display for Cond {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(match self {
            Cond::Eq => "eq",
            Cond::Ne => "ne",
            Cond::Cs => "hs",
            Cond::Cc => "lo",
            Cond::Mi => "mi",
            Cond::Pl => "pl",
            Cond::Vs => "vs",
            Cond::Vc => "vc",
            Cond::Hi => "hi",
            Cond::Ls => "ls",
            Cond::Ge => "ge",
            Cond::Lt => "lt",
            Cond::Gt => "gt",
            Cond::Le => "le",
            Cond::Al => "al",
            Cond::Nv => "nv",
        })
    }
}

fn shift_name(shift: Shift) -> &'static str {
    match shift {
        Shift::Lsl => "lsl",
        Shift::Lsr => "lsr",
        Shift::Asr => "asr",
        Shift::Ror => "ror",
    }
}

fn extend_name(extend: Extend) -> &'static str {
    match extend {
        Extend::Uxtb => "uxtb",
        Extend::Uxth => "uxth",
        Extend::Uxtw => "uxtw",
        Extend::Uxtx => "uxtx",
        Extend::Sxtb => "sxtb",
        Extend::Sxth => "sxth",
        Extend::Sxtw => "sxtw",
        Extend::Sxtx => "sxtx",
    }
}

/// Whether the register behind an extension is read as 64 bits.
fn extends_x(extend: Extend) -> bool {
    matches!(extend, Extend::Uxtx | Extend::Sxtx)
}

/// `, lsr #3`, or nothing for no shift.
struct Shifted(Shift, u8);
impl Display for Shifted {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match *self {
            Shifted(Shift::Lsl, 0) => Ok(()),
            Shifted(shift, by) => write!(f, ", {} #{by}", shift_name(shift)),
        }
    }
}

/// `[x0]`, `[x0, #8]!`, `[x0], #8`.
fn base(f: &mut Formatter<'_>, rn: Reg, wb: Wb, off: i32) -> Result {
    match (wb, off) {
        (Wb::No, 0) => write!(f, "[{rn}]"),
        (Wb::No, _) => write!(f, "[{rn}, #{off}]"),
        (Wb::Pre, _) => write!(f, "[{rn}, #{off}]!"),
        (Wb::Post, _) => write!(f, "[{rn}], #{off}"),
    }
}

impl Display for Addr {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match *self {
            Addr::Imm { rn, wb, off } => base(f, rn, wb, off),
            Addr::Reg { rn, rm, ext, shift } => {
                write!(f, "[{rn}, {}", Gp(rm, extends_x(ext)))?;
                match (ext, shift) {
                    (Extend::Uxtx, 0) => {}
                    (Extend::Uxtx, _) => write!(f, ", lsl #{shift}")?,
                    (_, 0) => write!(f, ", {}", extend_name(ext))?,
                    _ => write!(f, ", {} #{shift}", extend_name(ext))?,
                }
                f.write_str("]")
            }
        }
    }
}

/// `{ v0.16b, v1.16b }`, the registers counted on from `first`.
fn list(f: &mut Formatter<'_>, first: V, regs: u8, one: impl Fn(V) -> VecOrElem) -> Result {
    f.write_str("{ ")?;
    for n in 0..regs {
        if n > 0 {
            f.write_str(", ")?;
        }
        match one(V((first.0 + n) % 32)) {
            VecOrElem::Vec(v) => v.fmt(f)?,
            VecOrElem::Elem(v, size) => write!(f, "v{}.{}", v.0, letter(size))?,
        }
    }
    f.write_str(" }")
}
enum VecOrElem {
    Vec(Vec),
    Elem(V, Size),
}

fn after(f: &mut Formatter<'_>, post: Post, bytes: u32) -> Result {
    match post {
        Post::No => Ok(()),
        Post::Bytes => write!(f, ", #{bytes}"),
        Post::Reg(rm) => write!(f, ", {rm}"),
    }
}

/// The ending an access's size and extension give its mnemonic, and whether its register is an X.
fn suffix(size: Size, fill: Fill) -> (&'static str, bool) {
    match (size, fill) {
        (Size::B, Fill::Zero) => ("b", false),
        (Size::H, Fill::Zero) => ("h", false),
        (Size::B, _) => ("sb", fill == Fill::Sign64),
        (Size::H, _) => ("sh", fill == Fill::Sign64),
        (Size::S, Fill::Sign64) => ("sw", true),
        (Size::S, _) => ("", false),
        _ => ("", true),
    }
}

/// The ending of an atomic or exclusive: `alb`, `h`.
fn sized(size: Size) -> &'static str {
    suffix(size, Fill::Zero).0
}

fn key(key: Key) -> &'static str {
    match key {
        Key::Ia => "ia",
        Key::Ib => "ib",
        Key::Da => "da",
        Key::Db => "db",
    }
}

fn barrier(f: &mut Formatter<'_>, op: BarrierOp, option: u8) -> Result {
    const NAMES: [&str; 16] = [
        "", "oshld", "oshst", "osh", "", "nshld", "nshst", "nsh", "", "ishld", "ishst", "ish", "",
        "ld", "st", "sy",
    ];
    let name = NAMES[usize::from(option & 15)];
    match op {
        BarrierOp::Sb => f.write_str("sb"),
        BarrierOp::Isb | BarrierOp::Clrex if option == 15 => f.write_str(op.name()),
        BarrierOp::Isb | BarrierOp::Clrex => write!(f, "{} #{option}", op.name()),
        BarrierOp::DsbNxs => write!(f, "dsb {}nxs", NAMES[usize::from(option | 3)]),
        _ if name.is_empty() => write!(f, "{} #{option}", op.name()),
        _ => write!(f, "{} {name}", op.name()),
    }
}

impl Display for Inst {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let two = |lanes| if lanes == Lanes::Full { "2" } else { "" };
        let s_suffix = |s| if s { "s" } else { "" };
        match *self {
            Inst::Undefined(w) => write!(f, "undefined {w:#010x}"),
            Inst::Sve(w) => write!(f, "sve {w:#010x}"),
            Inst::Sme(w) => write!(f, "sme {w:#010x}"),
            Inst::Amx(w) => write!(f, "amx {w:#010x}"),

            Inst::Adr { rd, off } => write!(f, "adr {rd}, #{off}"),
            Inst::Adrp { rd, off } => write!(f, "adrp {rd}, #{off}"),
            Inst::AddSubImm {
                sf,
                sub,
                s,
                rd,
                rn,
                imm,
            } => {
                let op = if sub { "sub" } else { "add" };
                write!(f, "{op}{} {}, {}, #", s_suffix(s), Gp(rd, sf), Gp(rn, sf))?;
                // Which of the two forms of a zero it was is not kept.
                if imm >= 4096 {
                    write!(f, "{}, lsl #12", imm >> 12)
                } else {
                    write!(f, "{imm}")
                }
            }
            Inst::AddSubReg {
                sf,
                sub,
                s,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let op = if sub { "sub" } else { "add" };
                write!(f, "{op}{} {}, {}, ", s_suffix(s), Gp(rd, sf), Gp(rn, sf))?;
                write!(f, "{}{}", Gp(rm, sf), Shifted(shift, amount))
            }
            Inst::AddSubExt {
                sf,
                sub,
                s,
                rd,
                rn,
                rm,
                ext,
                amount,
            } => {
                let op = if sub { "sub" } else { "add" };
                write!(f, "{op}{} {}, {}, ", s_suffix(s), Gp(rd, sf), Gp(rn, sf))?;
                write!(f, "{}", Gp(rm, sf && extends_x(ext)))?;
                // Beside SP, the extension that changes nothing is written as a shift.
                let natural = if sf { Extend::Uxtx } else { Extend::Uxtw };
                if ext == natural && (rd == Reg::SP || rn == Reg::SP) {
                    return write!(f, "{}", Shifted(Shift::Lsl, amount));
                }
                write!(f, ", {}", extend_name(ext))?;
                if amount != 0 {
                    write!(f, " #{amount}")
                } else {
                    Ok(())
                }
            }
            Inst::AddSubCarry {
                sf,
                sub,
                s,
                rd,
                rn,
                rm,
            } => {
                let op = if sub { "sbc" } else { "adc" };
                write!(f, "{op}{} ", s_suffix(s))?;
                write!(f, "{}, {}, {}", Gp(rd, sf), Gp(rn, sf), Gp(rm, sf))
            }
            Inst::LogicImm {
                sf,
                op,
                rd,
                rn,
                imm,
            } => {
                write!(f, "{} {}, {}, #{imm:#x}", op.name(), Gp(rd, sf), Gp(rn, sf))
            }
            Inst::LogicReg {
                sf,
                op,
                invert,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let name = match (op, invert) {
                    (LogicOp::And, true) => "bic",
                    (LogicOp::Orr, true) => "orn",
                    (LogicOp::Eor, true) => "eon",
                    (LogicOp::Ands, true) => "bics",
                    _ => op.name(),
                };
                write!(f, "{name} {}, {}, ", Gp(rd, sf), Gp(rn, sf))?;
                write!(f, "{}{}", Gp(rm, sf), Shifted(shift, amount))
            }
            Inst::MovWide {
                sf,
                op,
                rd,
                imm,
                shift,
            } => {
                let shift = Shifted(Shift::Lsl, shift);
                write!(f, "{} {}, #{imm}{shift}", op.name(), Gp(rd, sf))
            }
            Inst::Bitfield {
                sf,
                op,
                rd,
                rn,
                immr,
                imms,
            } => {
                write!(
                    f,
                    "{} {}, {}, #{immr}, #{imms}",
                    op.name(),
                    Gp(rd, sf),
                    Gp(rn, sf)
                )
            }
            Inst::Extr {
                sf,
                rd,
                rn,
                rm,
                lsb,
            } => {
                write!(
                    f,
                    "extr {}, {}, {}, #{lsb}",
                    Gp(rd, sf),
                    Gp(rn, sf),
                    Gp(rm, sf)
                )
            }
            Inst::ShiftReg { sf, op, rd, rn, rm } => {
                let op = shift_name(op);
                write!(f, "{op} {}, {}, {}", Gp(rd, sf), Gp(rn, sf), Gp(rm, sf))
            }
            Inst::Div {
                sf,
                signed,
                rd,
                rn,
                rm,
            } => {
                let op = if signed { "sdiv" } else { "udiv" };
                write!(f, "{op} {}, {}, {}", Gp(rd, sf), Gp(rn, sf), Gp(rm, sf))
            }
            Inst::Crc32 {
                c,
                size,
                rd,
                rn,
                rm,
            } => {
                let c = if c { "c" } else { "" };
                let letter = ['b', 'h', 'w', 'x'][size.log2() as usize & 3];
                let (rd, rn, rm) = (Gp(rd, false), Gp(rn, false), Gp(rm, size == Size::D));
                write!(f, "crc32{c}{letter} {rd}, {rn}, {rm}")
            }
            Inst::MulAdd {
                sf,
                sub,
                rd,
                rn,
                rm,
                ra,
            } => {
                let op = if sub { "msub" } else { "madd" };
                write!(
                    f,
                    "{op} {}, {}, {}, {}",
                    Gp(rd, sf),
                    Gp(rn, sf),
                    Gp(rm, sf),
                    Gp(ra, sf)
                )
            }
            Inst::MulAddLong {
                signed,
                sub,
                rd,
                rn,
                rm,
                ra,
            } => {
                let sign = if signed { 's' } else { 'u' };
                let op = if sub { "msubl" } else { "maddl" };
                write!(
                    f,
                    "{sign}{op} {rd}, {}, {}, {ra}",
                    Gp(rn, false),
                    Gp(rm, false)
                )
            }
            Inst::MulHigh { signed, rd, rn, rm } => {
                write!(
                    f,
                    "{} {rd}, {rn}, {rm}",
                    if signed { "smulh" } else { "umulh" }
                )
            }
            Inst::Unary { sf, op, rd, rn } => {
                write!(f, "{} {}, {}", op.name(), Gp(rd, sf), Gp(rn, sf))
            }
            Inst::MinMax { sf, op, rd, rn, rm } => {
                write!(
                    f,
                    "{} {}, {}, {}",
                    op.name(),
                    Gp(rd, sf),
                    Gp(rn, sf),
                    Gp(rm, sf)
                )
            }
            Inst::MinMaxImm {
                sf,
                op,
                rd,
                rn,
                imm,
            } => {
                write!(f, "{} {}, {}, #{imm}", op.name(), Gp(rd, sf), Gp(rn, sf))
            }
            Inst::CondSel {
                sf,
                op,
                rd,
                rn,
                rm,
                cond,
            } => {
                write!(f, "{} {}, {}, ", op.name(), Gp(rd, sf), Gp(rn, sf))?;
                write!(f, "{}, {cond}", Gp(rm, sf))
            }
            Inst::CondCmpReg {
                sf,
                sub,
                rn,
                rm,
                nzcv,
                cond,
            } => {
                let op = if sub { "ccmp" } else { "ccmn" };
                write!(f, "{op} {}, {}, #{nzcv}, {cond}", Gp(rn, sf), Gp(rm, sf))
            }
            Inst::CondCmpImm {
                sf,
                sub,
                rn,
                imm,
                nzcv,
                cond,
            } => {
                let op = if sub { "ccmp" } else { "ccmn" };
                write!(f, "{op} {}, #{imm}, #{nzcv}, {cond}", Gp(rn, sf))
            }
            Inst::Rmif { rn, rotate, mask } => write!(f, "rmif {rn}, #{rotate}, #{mask}"),
            Inst::Setf { size, rn } => write!(f, "setf{} {}", size.bits(), Gp(rn, false)),
            Inst::Flag { op } => f.write_str(op.name()),

            Inst::Pac {
                auth,
                key: k,
                rd,
                modifier,
                hint,
            } => {
                let (op, k) = (if auth { "aut" } else { "pac" }, key(k));
                match (hint, modifier) {
                    (true, Reg::SP) => write!(f, "{op}{k}sp"),
                    (true, Reg::ZR) => write!(f, "{op}{k}z"),
                    (true, _) => write!(f, "{op}{k}1716"),
                    // xzr is a modifier only of the forms that have none to name.
                    (false, Reg::ZR) => write!(f, "{op}{}z{} {rd}", &k[..1], &k[1..]),
                    (false, _) => write!(f, "{op}{k} {rd}, {modifier}"),
                }
            }
            Inst::Xpac { hint: true, .. } => f.write_str("xpaclri"),
            Inst::Xpac { data, rd, .. } => write!(f, "xpac{} {rd}", if data { 'd' } else { 'i' }),
            Inst::Pacga { rd, rn, rm } => write!(f, "pacga {rd}, {rn}, {rm}"),
            Inst::AddTag {
                sub,
                rd,
                rn,
                off,
                tag,
            } => {
                write!(
                    f,
                    "{} {rd}, {rn}, #{off}, #{tag}",
                    if sub { "subg" } else { "addg" }
                )
            }
            Inst::SubPtr { s, rd, rn, rm } => {
                write!(f, "subp{} {rd}, {rn}, {rm}", s_suffix(s))
            }
            Inst::Irg { rd, rn, rm } => write!(f, "irg {rd}, {rn}, {rm}"),
            Inst::Gmi { rd, rn, rm } => write!(f, "gmi {rd}, {rn}, {rm}"),
            Inst::StoreTag {
                zero,
                pair,
                rt,
                rn,
                wb,
                off,
            } => {
                let (z, two) = (if zero { "z" } else { "" }, if pair { "2" } else { "" });
                write!(f, "st{z}{two}g {rt}, ")?;
                base(f, rn, wb, off)
            }
            Inst::LoadTag { rt, rn, off } => {
                write!(f, "ldg {rt}, ")?;
                base(f, rn, Wb::No, off)
            }
            Inst::TagBulk { op, rt, rn } => write!(f, "{} {rt}, [{rn}]", op.name()),
            Inst::StoreTagPair {
                rt,
                rt2,
                rn,
                wb,
                off,
            } => {
                write!(f, "stgp {rt}, {rt2}, ")?;
                base(f, rn, wb, off)
            }

            Inst::B { off } => write!(f, "b #{off}"),
            Inst::Bl { off } => write!(f, "bl #{off}"),
            Inst::BCond { cond, hinted, off } => {
                write!(f, "b{}.{cond} #{off}", if hinted { "c" } else { "" })
            }
            Inst::Cbz { sf, nz, rt, off } => {
                write!(f, "cb{}z {}, #{off}", if nz { "n" } else { "" }, Gp(rt, sf))
            }
            Inst::Tbz { nz, rt, bit, off } => {
                write!(
                    f,
                    "tb{}z {}, ",
                    if nz { "n" } else { "" },
                    Gp(rt, bit >= 32)
                )?;
                write!(f, "#{bit}, #{off}")
            }
            Inst::BranchReg { op, rn, auth } => match (op, auth) {
                (BranchOp::Ret, Auth::With { key, .. }) => {
                    f.write_str(if key == Key::Ia { "retaa" } else { "retab" })
                }
                (_, Auth::No) => write!(f, "{} {rn}", op.name()),
                (_, Auth::With { key, modifier }) => {
                    write!(
                        f,
                        "{}a{}",
                        op.name(),
                        if key == Key::Ia { 'a' } else { 'b' }
                    )?;
                    match modifier {
                        Reg::ZR => write!(f, "z {rn}"),
                        _ => write!(f, " {rn}, {modifier}"),
                    }
                }
            },
            Inst::Eret { key } => f.write_str(match key {
                None => "eret",
                Some(Key::Ia) => "eretaa",
                Some(_) => "eretab",
            }),
            Inst::Drps => f.write_str("drps"),
            Inst::Exc { op, imm } => write!(f, "{} #{imm:#x}", op.name()),

            Inst::Hint {
                op: HintOp::Other,
                imm,
            } => write!(f, "hint #{imm}"),
            Inst::Hint { op, .. } => f.write_str(op.name()),
            Inst::WaitUntil { irq, rt } => write!(f, "{} {rt}", if irq { "wfit" } else { "wfet" }),
            Inst::Barrier { op, option } => barrier(f, op, option),
            Inst::MsrImm { field, imm } => write!(f, "msr {}, #{imm}", field.name()),
            Inst::Msr { reg, rt } => match reg.name(true) {
                Some(name) => write!(f, "msr {name}, {rt}"),
                None => write!(f, "msr {}, {rt}", Numbered(reg)),
            },
            Inst::Mrs { rt, reg } => match reg.name(false) {
                Some(name) => write!(f, "mrs {rt}, {name}"),
                None => write!(f, "mrs {rt}, {}", Numbered(reg)),
            },
            Inst::Sys { op, rt } => match (op.name(), rt) {
                (Some(name), Reg::ZR) => f.write_str(name),
                (Some(name), _) => {
                    let comma = if name.contains(' ') { "," } else { "" };
                    write!(f, "{name}{comma} {rt}")
                }
                (None, Reg::ZR) => write!(f, "sys {op}"),
                (None, _) => write!(f, "sys {op}, {rt}"),
            },
            Inst::Sysl { rt, op } => {
                let (op1, crn, crm, op2) = (op.op1(), op.crn(), op.crm(), op.op2());
                write!(f, "sysl {rt}, #{op1}, c{crn}, c{crm}, #{op2}")
            }

            Inst::Load {
                size,
                fill,
                order,
                user,
                rt,
                addr,
            } => {
                let name = match (order, user) {
                    (_, true) => "ldtr",
                    (Order::No, _) => "ldr",
                    (Order::Strong, _) => "ldar",
                    (Order::Weak, _) => "ldapr",
                    (Order::Region, _) => "ldlar",
                };
                let (suffix, wide) = suffix(size, fill);
                write!(f, "{name}{suffix} {}, {addr}", Gp(rt, wide))
            }
            Inst::Store {
                size,
                order,
                user,
                rt,
                addr,
            } => {
                let name = match (order, user) {
                    (_, true) => "sttr",
                    (Order::No, _) => "str",
                    (Order::Region, _) => "stllr",
                    _ => "stlr",
                };
                let (suffix, wide) = suffix(size, Fill::Zero);
                write!(f, "{name}{suffix} {}, {addr}", Gp(rt, wide))
            }
            Inst::LoadLit {
                size,
                fill,
                rt,
                off,
            } => {
                let (suffix, wide) = suffix(size, fill);
                write!(f, "ldr{suffix} {}, #{off}", Gp(rt, wide))
            }
            Inst::LoadPair {
                size,
                fill,
                nt,
                rt,
                rt2,
                rn,
                wb,
                off,
            } => {
                let (suffix, wide) = suffix(size, fill);
                let nt = if nt { "n" } else { "" };
                write!(f, "ld{nt}p{suffix} {}, {}, ", Gp(rt, wide), Gp(rt2, wide))?;
                base(f, rn, wb, off)
            }
            Inst::StorePair {
                size,
                nt,
                rt,
                rt2,
                rn,
                wb,
                off,
            } => {
                let (nt, wide) = (if nt { "n" } else { "" }, size == Size::D);
                write!(f, "st{nt}p {}, {}, ", Gp(rt, wide), Gp(rt2, wide))?;
                base(f, rn, wb, off)
            }
            Inst::LoadAuth {
                key,
                rt,
                rn,
                wb,
                off,
            } => {
                write!(f, "ldra{} {rt}, ", if key == Key::Da { 'a' } else { 'b' })?;
                base(f, rn, wb, off)
            }
            Inst::LoadEx {
                size,
                acquire,
                rt,
                rn,
            } => {
                let a = if acquire { "a" } else { "" };
                write!(
                    f,
                    "ld{a}xr{} {}, [{rn}]",
                    sized(size),
                    Gp(rt, size == Size::D)
                )
            }
            Inst::StoreEx {
                size,
                release,
                rs,
                rt,
                rn,
            } => {
                let l = if release { "l" } else { "" };
                write!(f, "st{l}xr{} {}, ", sized(size), Gp(rs, false))?;
                write!(f, "{}, [{rn}]", Gp(rt, size == Size::D))
            }
            Inst::LoadExPair {
                size,
                acquire,
                rt,
                rt2,
                rn,
            } => {
                let (a, wide) = (if acquire { "a" } else { "" }, size == Size::D);
                write!(f, "ld{a}xp {}, {}, [{rn}]", Gp(rt, wide), Gp(rt2, wide))
            }
            Inst::StoreExPair {
                size,
                release,
                rs,
                rt,
                rt2,
                rn,
            } => {
                let (l, wide) = (if release { "l" } else { "" }, size == Size::D);
                write!(f, "st{l}xp {}, ", Gp(rs, false))?;
                write!(f, "{}, {}, [{rn}]", Gp(rt, wide), Gp(rt2, wide))
            }
            Inst::Cas {
                size,
                acquire,
                release,
                rs,
                rt,
                rn,
            } => {
                write!(f, "cas{}{} ", ordered(acquire, release), sized(size))?;
                write!(
                    f,
                    "{}, {}, [{rn}]",
                    Gp(rs, size == Size::D),
                    Gp(rt, size == Size::D)
                )
            }
            Inst::CasPair {
                size,
                acquire,
                release,
                rs,
                rt,
                rn,
            } => {
                let gp = |r: Reg, n| {
                    Gp(
                        if r.0 + n == 31 { Reg::ZR } else { Reg(r.0 + n) },
                        size == Size::D,
                    )
                };
                write!(f, "casp{} {}, ", ordered(acquire, release), gp(rs, 0))?;
                write!(f, "{}, {}, {}, [{rn}]", gp(rs, 1), gp(rt, 0), gp(rt, 1))
            }
            Inst::Atomic {
                op,
                size,
                acquire,
                release,
                rs,
                rt,
                rn,
            } => {
                write!(
                    f,
                    "{}{}{} ",
                    op.name(),
                    ordered(acquire, release),
                    sized(size)
                )?;
                write!(
                    f,
                    "{}, {}, [{rn}]",
                    Gp(rs, size == Size::D),
                    Gp(rt, size == Size::D)
                )
            }
            Inst::Prefetch { op, addr } => {
                f.write_str("prfm ")?;
                prefetch(f, op)?;
                write!(f, ", {addr}")
            }
            Inst::PrefetchLit { op, off } => {
                f.write_str("prfm ")?;
                prefetch(f, op)?;
                write!(f, ", #{off}")
            }
            Inst::Load64 { rt, rn } => write!(f, "ld64b {rt}, [{rn}]"),
            Inst::Store64 { rt, rn } => write!(f, "st64b {rt}, [{rn}]"),
            Inst::Store64Status { el0, rs, rt, rn } => {
                write!(f, "st64bv{} {rs}, {rt}, [{rn}]", if el0 { "0" } else { "" })
            }

            Inst::VLoad { size, vt, addr } => write!(f, "ldr {}, {addr}", Fp(vt, size)),
            Inst::VStore { size, vt, addr } => write!(f, "str {}, {addr}", Fp(vt, size)),
            Inst::VLoadLit { size, vt, off } => write!(f, "ldr {}, #{off}", Fp(vt, size)),
            Inst::VLoadPair {
                size,
                nt,
                vt,
                vt2,
                rn,
                wb,
                off,
            } => {
                let nt = if nt { "n" } else { "" };
                write!(f, "ld{nt}p {}, {}, ", Fp(vt, size), Fp(vt2, size))?;
                base(f, rn, wb, off)
            }
            Inst::VStorePair {
                size,
                nt,
                vt,
                vt2,
                rn,
                wb,
                off,
            } => {
                let nt = if nt { "n" } else { "" };
                write!(f, "st{nt}p {}, {}, ", Fp(vt, size), Fp(vt2, size))?;
                base(f, rn, wb, off)
            }
            Inst::VMulti {
                load,
                esz,
                q,
                regs,
                interleave,
                vt,
                rn,
                post,
            } => {
                let n = if interleave { regs } else { 1 };
                write!(f, "{}{n} ", if load { "ld" } else { "st" })?;
                list(f, vt, regs, |v| VecOrElem::Vec(Vec(v, esz, lanes(q))))?;
                write!(f, ", [{rn}]")?;
                after(f, post, if q { 16 } else { 8 } * u32::from(regs))
            }
            Inst::VLane {
                load,
                esz,
                lane,
                regs,
                vt,
                rn,
                post,
            } => {
                write!(f, "{}{regs} ", if load { "ld" } else { "st" })?;
                list(f, vt, regs, |v| VecOrElem::Elem(v, esz))?;
                write!(f, "[{lane}], [{rn}]")?;
                after(f, post, esz.bytes() * u32::from(regs))
            }
            Inst::VLoadDup {
                esz,
                q,
                regs,
                vt,
                rn,
                post,
            } => {
                write!(f, "ld{regs}r ")?;
                list(f, vt, regs, |v| VecOrElem::Vec(Vec(v, esz, lanes(q))))?;
                write!(f, ", [{rn}]")?;
                after(f, post, esz.bytes() * u32::from(regs))
            }

            Inst::FmovToGp {
                top: true, rd, vn, ..
            } => write!(f, "fmov {rd}, v{}.d[1]", vn.0),
            Inst::FmovToGp {
                sf, size, rd, vn, ..
            } => {
                write!(f, "fmov {}, {}", Gp(rd, sf), Fp(vn, size))
            }
            Inst::FmovFromGp {
                top: true, vd, rn, ..
            } => write!(f, "fmov v{}.d[1], {rn}", vd.0),
            Inst::FmovFromGp {
                sf, size, vd, rn, ..
            } => {
                write!(f, "fmov {}, {}", Fp(vd, size), Gp(rn, sf))
            }
            Inst::FpToInt {
                sf,
                signed,
                round,
                size,
                fbits,
                rd,
                vn,
            } => {
                let sign = if signed { 's' } else { 'u' };
                write!(
                    f,
                    "fcvt{}{sign} {}, {}",
                    round.name(),
                    Gp(rd, sf),
                    Fp(vn, size)
                )?;
                fraction(f, fbits)
            }
            Inst::IntToFp {
                sf,
                signed,
                size,
                fbits,
                vd,
                rn,
            } => {
                let sign = if signed { 's' } else { 'u' };
                write!(f, "{sign}cvtf {}, {}", Fp(vd, size), Gp(rn, sf))?;
                fraction(f, fbits)
            }
            Inst::Fjcvtzs { rd, vn } => {
                write!(f, "fjcvtzs {}, {}", Gp(rd, false), Fp(vn, Size::D))
            }
            Inst::Fp1 { op, size, vd, vn } => {
                write!(f, "{} {}, {}", op.name(), Fp(vd, size), Fp(vn, size))
            }
            Inst::Fp2 {
                op,
                size,
                vd,
                vn,
                vm,
            } => {
                write!(
                    f,
                    "{} {}, {}, {}",
                    op.name(),
                    Fp(vd, size),
                    Fp(vn, size),
                    Fp(vm, size)
                )
            }
            Inst::Fp3 {
                op,
                size,
                vd,
                vn,
                vm,
                va,
            } => {
                write!(f, "{} {}, {}, ", op.name(), Fp(vd, size), Fp(vn, size))?;
                write!(f, "{}, {}", Fp(vm, size), Fp(va, size))
            }
            Inst::Fcvt { from, to, vd, vn } => {
                write!(f, "fcvt {}, {}", Fp(vd, to), Fp(vn, from))
            }
            Inst::Bfcvt { vd, vn } => write!(f, "bfcvt {}, {}", Fp(vd, Size::H), Fp(vn, Size::S)),
            Inst::Fcmp {
                signal,
                size,
                vn,
                vm,
            } => {
                let e = if signal { "e" } else { "" };
                write!(f, "fcmp{e} {}, {}", Fp(vn, size), Fp(vm, size))
            }
            Inst::FcmpZero { signal, size, vn } => {
                write!(
                    f,
                    "fcmp{} {}, #0.0",
                    if signal { "e" } else { "" },
                    Fp(vn, size)
                )
            }
            Inst::Fccmp {
                signal,
                size,
                vn,
                vm,
                nzcv,
                cond,
            } => {
                let e = if signal { "e" } else { "" };
                write!(
                    f,
                    "fccmp{e} {}, {}, #{nzcv}, {cond}",
                    Fp(vn, size),
                    Fp(vm, size)
                )
            }
            Inst::Fcsel {
                size,
                vd,
                vn,
                vm,
                cond,
            } => {
                write!(
                    f,
                    "fcsel {}, {}, {}, {cond}",
                    Fp(vd, size),
                    Fp(vn, size),
                    Fp(vm, size)
                )
            }
            Inst::FmovImm { size, vd, bits } => {
                write!(f, "fmov {}, #{:.8}", Fp(vd, size), number(bits, size))
            }

            Inst::V3 {
                op,
                esz,
                lanes,
                vd,
                vn,
                vm,
            } => {
                let (vn, vm) = (Source(vn, op, esz, lanes), Source(vm, op, esz, lanes));
                write!(f, "{} {}, {vn}, {vm}", op.name(), Vec(vd, esz, lanes))
            }
            Inst::VElem {
                op,
                esz,
                lanes,
                vd,
                vn,
                vm,
                idx,
            } => {
                use V3Op::*;
                let vn = Source(vn, op, esz, lanes);
                write!(f, "{} {}, {vn}, ", op.name(), Vec(vd, esz, lanes))?;
                match op {
                    Sdot | Udot | Usdot | Sudot => write!(f, "v{}.4b[{idx}]", vm.0),
                    Bfdot => write!(f, "v{}.2h[{idx}]", vm.0),
                    _ => write!(f, "{}", Elem(vm, source(op, esz), idx)),
                }
            }
            Inst::V3Long {
                op,
                esz,
                lanes,
                vd,
                vn,
                vm,
            } => {
                let [d, n, m] = long(op, esz, lanes);
                let (vd, vn, vm) = (Vec(vd, d.0, d.1), Vec(vn, n.0, n.1), Vec(vm, m.0, m.1));
                write!(f, "{}{} {vd}, {vn}, {vm}", op.name(), two(lanes))
            }
            Inst::VElemLong {
                op,
                esz,
                lanes,
                vd,
                vn,
                vm,
                idx,
            } => {
                let (vd, vn) = (Vec(vd, double(esz), whole(lanes)), Vec(vn, esz, lanes));
                write!(
                    f,
                    "{}{} {vd}, {vn}, {}",
                    op.name(),
                    two(lanes),
                    Elem(vm, esz, idx)
                )
            }
            Inst::V2 {
                op,
                esz,
                lanes,
                vd,
                vn,
            } => {
                use V2Op::*;
                let long = matches!(op, Saddlp | Uaddlp | Sadalp | Uadalp);
                let to = if long { double(esz) } else { esz };
                write!(
                    f,
                    "{} {}, {}",
                    op.name(),
                    Vec(vd, to, lanes),
                    Vec(vn, esz, lanes)
                )?;
                match op {
                    Cmgt | Cmge | Cmeq | Cmle | Cmlt => f.write_str(", #0"),
                    Fcmgt | Fcmge | Fcmeq | Fcmle | Fcmlt => f.write_str(", #0.0"),
                    _ => Ok(()),
                }
            }
            Inst::VNarrow {
                op,
                esz,
                lanes,
                vd,
                vn,
            } => {
                let vn = Vec(vn, double(esz), whole(lanes));
                write!(
                    f,
                    "{}{} {}, {vn}",
                    op.name(),
                    two(lanes),
                    Vec(vd, esz, lanes)
                )
            }
            Inst::Fcvtl { esz, q, vd, vn } => {
                let vd = Vec(vd, double(esz), Lanes::Full);
                write!(f, "fcvtl{} {vd}, {}", two(lanes(q)), Vec(vn, esz, lanes(q)))
            }
            Inst::Shll { esz, q, vd, vn } => {
                let (vd, vn) = (Vec(vd, double(esz), Lanes::Full), Vec(vn, esz, lanes(q)));
                write!(f, "shll{} {vd}, {vn}, #{}", two(lanes(q)), esz.bits())
            }
            Inst::VAcross { op, esz, q, vd, vn } => {
                let long = matches!(op, VAcrossOp::Saddlv | VAcrossOp::Uaddlv);
                let to = if long { double(esz) } else { esz };
                write!(
                    f,
                    "{} {}, {}",
                    op.name(),
                    Fp(vd, to),
                    Vec(vn, esz, lanes(q))
                )
            }
            Inst::VPair { op, esz, vd, vn } => {
                write!(
                    f,
                    "{} {}, v{}.2{}",
                    op.name(),
                    Fp(vd, esz),
                    vn.0,
                    letter(esz)
                )
            }
            Inst::VShift {
                op,
                esz,
                lanes,
                vd,
                vn,
                amount,
            } => {
                let (vd, vn) = (Vec(vd, esz, lanes), Vec(vn, esz, lanes));
                write!(f, "{} {vd}, {vn}, #{amount}", op.name())
            }
            Inst::VShiftNarrow {
                op,
                esz,
                lanes,
                vd,
                vn,
                amount,
            } => {
                let (vd, vn) = (Vec(vd, esz, lanes), Vec(vn, double(esz), whole(lanes)));
                write!(f, "{}{} {vd}, {vn}, #{amount}", op.name(), two(lanes))
            }
            Inst::VShiftLong {
                signed,
                esz,
                q,
                vd,
                vn,
                amount,
            } => {
                let sign = if signed { 's' } else { 'u' };
                let (vd, vn) = (Vec(vd, double(esz), Lanes::Full), Vec(vn, esz, lanes(q)));
                write!(f, "{sign}shll{} {vd}, {vn}, #{amount}", two(lanes(q)))
            }
            Inst::VFixed {
                to_int,
                signed,
                esz,
                lanes,
                vd,
                vn,
                fbits,
            } => {
                let op = match (to_int, signed) {
                    (true, true) => "fcvtzs",
                    (true, false) => "fcvtzu",
                    (false, true) => "scvtf",
                    (false, false) => "ucvtf",
                };
                write!(
                    f,
                    "{op} {}, {}, #{fbits}",
                    Vec(vd, esz, lanes),
                    Vec(vn, esz, lanes)
                )
            }
            Inst::VDup {
                esz,
                lanes,
                vd,
                vn,
                idx,
            } => {
                let op = if lanes == Lanes::One { "mov" } else { "dup" };
                write!(f, "{op} {}, {}", Vec(vd, esz, lanes), Elem(vn, esz, idx))
            }
            Inst::VDupGp { esz, q, vd, rn } => {
                write!(
                    f,
                    "dup {}, {}",
                    Vec(vd, esz, lanes(q)),
                    Gp(rn, esz == Size::D)
                )
            }
            Inst::VIns {
                esz,
                vd,
                idx,
                vn,
                from,
            } => {
                write!(f, "mov {}, {}", Elem(vd, esz, idx), Elem(vn, esz, from))
            }
            Inst::VInsGp { esz, vd, idx, rn } => {
                write!(f, "mov {}, {}", Elem(vd, esz, idx), Gp(rn, esz == Size::D))
            }
            Inst::VToGp {
                sf,
                signed,
                esz,
                rd,
                vn,
                idx,
            } => {
                let op = if signed { "smov" } else { "umov" };
                write!(f, "{op} {}, {}", Gp(rd, sf), Elem(vn, esz, idx))
            }
            Inst::VImm { op, q, vd, imm } => {
                write!(
                    f,
                    "{} v{}.{}d, #{imm:#x}",
                    op.name(),
                    vd.0,
                    if q { 2 } else { 1 }
                )
            }
            Inst::VExt { q, vd, vn, vm, idx } => {
                let v = |v| Vec(v, Size::B, lanes(q));
                write!(f, "ext {}, {}, {}, #{idx}", v(vd), v(vn), v(vm))
            }
            Inst::VTable {
                keep,
                q,
                regs,
                vd,
                vn,
                vm,
            } => {
                let v = |v| Vec(v, Size::B, lanes(q));
                write!(f, "{} {}, ", if keep { "tbx" } else { "tbl" }, v(vd))?;
                list(f, vn, regs, |v| {
                    VecOrElem::Vec(Vec(v, Size::B, Lanes::Full))
                })?;
                write!(f, ", {}", v(vm))
            }
            Inst::Fcmla {
                rot,
                esz,
                q,
                vd,
                vn,
                vm,
            } => {
                let v = |v| Vec(v, esz, lanes(q));
                write!(
                    f,
                    "fcmla {}, {}, {}, #{}",
                    v(vd),
                    v(vn),
                    v(vm),
                    u32::from(rot) * 90
                )
            }
            Inst::FcmlaElem {
                rot,
                esz,
                q,
                vd,
                vn,
                vm,
                idx,
            } => {
                let v = |v| Vec(v, esz, lanes(q));
                write!(f, "fcmla {}, {}, {}, ", v(vd), v(vn), Elem(vm, esz, idx))?;
                write!(f, "#{}", u32::from(rot) * 90)
            }
            Inst::Fcadd {
                rot,
                esz,
                q,
                vd,
                vn,
                vm,
            } => {
                let v = |v| Vec(v, esz, lanes(q));
                write!(
                    f,
                    "fcadd {}, {}, {}, #{}",
                    v(vd),
                    v(vn),
                    v(vm),
                    u32::from(rot) * 90
                )
            }
            Inst::Crypto2 { op, vd, vn } => {
                use Crypto2Op::*;
                if op == Sha1h {
                    return write!(f, "sha1h {}, {}", Fp(vd, Size::S), Fp(vn, Size::S));
                }
                let esz = match op {
                    Aese | Aesd | Aesmc | Aesimc => Size::B,
                    Sha512su0 => Size::D,
                    _ => Size::S,
                };
                let v = |v| Vec(v, esz, Lanes::Full);
                write!(f, "{} {}, {}", op.name(), v(vd), v(vn))
            }
            Inst::Crypto3 { op, vd, vn, vm } => {
                use Crypto3Op::*;
                let esz = match op {
                    Sha512h | Sha512h2 | Sha512su1 | Rax1 => Size::D,
                    _ => Size::S,
                };
                let v = |v| Vec(v, esz, Lanes::Full);
                let q = |v| Fp(v, Size::Q);
                match op {
                    Sha1c | Sha1p | Sha1m => {
                        write!(f, "{} {}, {}, {}", op.name(), q(vd), Fp(vn, Size::S), v(vm))
                    }
                    Sha256h | Sha256h2 | Sha512h | Sha512h2 => {
                        write!(f, "{} {}, {}, {}", op.name(), q(vd), q(vn), v(vm))
                    }
                    _ => write!(f, "{} {}, {}, {}", op.name(), v(vd), v(vn), v(vm)),
                }
            }
            Inst::Crypto4 { op, vd, vn, vm, va } => {
                let esz = if op == Crypto4Op::Sm3ss1 {
                    Size::S
                } else {
                    Size::B
                };
                let v = |v| Vec(v, esz, Lanes::Full);
                write!(
                    f,
                    "{} {}, {}, {}, {}",
                    op.name(),
                    v(vd),
                    v(vn),
                    v(vm),
                    v(va)
                )
            }
            Inst::Xar { vd, vn, vm, rotate } => {
                let v = |v| Vec(v, Size::D, Lanes::Full);
                write!(f, "xar {}, {}, {}, #{rotate}", v(vd), v(vn), v(vm))
            }
            Inst::Sm3tt {
                op,
                vd,
                vn,
                vm,
                idx,
            } => {
                let v = |v| Vec(v, Size::S, Lanes::Full);
                write!(
                    f,
                    "{} {}, {}, {}",
                    op.name(),
                    v(vd),
                    v(vn),
                    Elem(vm, Size::S, idx)
                )
            }
        }
    }
}

fn ordered(acquire: bool, release: bool) -> &'static str {
    match (acquire, release) {
        (false, false) => "",
        (true, false) => "a",
        (false, true) => "l",
        (true, true) => "al",
    }
}

fn fraction(f: &mut Formatter<'_>, bits: u8) -> Result {
    if bits == 0 {
        Ok(())
    } else {
        write!(f, ", #{bits}")
    }
}

fn prefetch(f: &mut Formatter<'_>, op: u8) -> Result {
    let (kind, level, stream) = (op >> 3, op >> 1 & 3, op & 1 != 0);
    match (kind, level) {
        (0..=2, 0..=2) => {
            let kind = ["pld", "pli", "pst"][usize::from(kind)];
            write!(
                f,
                "{kind}l{}{}",
                level + 1,
                if stream { "strm" } else { "keep" }
            )
        }
        _ => write!(f, "#{op}"),
    }
}

/// The value an FP constant's bits stand for. The constants of FMOV fit any format.
fn number(bits: u64, size: Size) -> f64 {
    match size {
        Size::D => f64::from_bits(bits),
        Size::S => f64::from(f32::from_bits(bits as u32)),
        // No constant is zero or subnormal, so the exponent only needs its new bias.
        _ => {
            let magnitude = (bits & 0x7fff) << 42;
            f64::from_bits((bits & 0x8000) << 48 | (magnitude + ((1023 - 15) << 52)))
        }
    }
}

/// The element of a three-register operation's sources.
fn source(op: V3Op, esz: Size) -> Size {
    use V3Op::*;
    match op {
        Sdot | Udot | Usdot | Sudot | Smmla | Ummla | Usmmla => quarter(esz),
        Bfdot | Bfmmla | Bfmlalb | Bfmlalt | Fmlal | Fmlal2 | Fmlsl | Fmlsl2 => half(esz),
        _ => esz,
    }
}

/// A source of a three-register operation. FMLAL and its kin read half as many bits as they write,
/// which gives the arrangement `2h` a use.
struct Source(V, V3Op, Size, Lanes);
impl Display for Source {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        use V3Op::*;
        let Source(v, op, esz, lanes) = *self;
        match op {
            Fmlal | Fmlal2 | Fmlsl | Fmlsl2 => {
                write!(f, "v{}.{}h", v.0, if lanes == Lanes::Full { 4 } else { 2 })
            }
            _ => Vec(v, source(op, esz), lanes).fmt(f),
        }
    }
}

/// The arrangements of a widening or narrowing operation's three registers.
fn long(op: V3LongOp, esz: Size, lanes: Lanes) -> [(Size, Lanes); 3] {
    use V3LongOp::*;
    let (narrow, wide) = ((esz, lanes), (double(esz), whole(lanes)));
    match op {
        Saddw | Uaddw | Ssubw | Usubw => [wide, wide, narrow],
        Addhn | Raddhn | Subhn | Rsubhn => [narrow, wide, wide],
        _ => [wide, narrow, narrow],
    }
}
