//! The few encodings that stubs are made of. The tests have the decoder read them back.

use a64::{Cond, Reg, Size, V};

/// A register field; SP and ZR are both 31.
pub(crate) const fn r(reg: Reg) -> u32 {
    if reg.0 > 31 { 31 } else { reg.0 as u32 }
}

const fn sf(wide: bool) -> u32 {
    (wide as u32) << 31
}

pub(crate) const NOP: u32 = 0xd503_201f;
/// Undefined on every CPU, for ever.
pub(crate) const UDF: u32 = 0;
pub(crate) const DMB_ISH: u32 = 0xd503_3bbf;
pub(crate) const DMB_ISHLD: u32 = 0xd503_39bf;
pub(crate) const DSB_NSH: u32 = 0xd503_379f;
pub(crate) const ISB: u32 = 0xd503_3fdf;

/// `B` by `offset` bytes; `None` where that is further than a branch reaches.
#[must_use]
pub const fn branch(offset: i64) -> Option<u32> {
    if offset % 4 != 0 || offset < -(1 << 27) || offset >= 1 << 27 {
        return None;
    }
    Some(0x1400_0000 | (offset >> 2) as u32 & 0x03ff_ffff)
}

/// `B` by a number of words, inside a stub.
pub(crate) const fn b(words: i32) -> u32 {
    0x1400_0000 | words as u32 & 0x03ff_ffff
}

pub(crate) const fn cbnz(wide: bool, rt: Reg, words: i32) -> u32 {
    sf(wide) | 0x3500_0000 | (words as u32 & 0x7_ffff) << 5 | r(rt)
}

/// `TBNZ` of a bit from 32 on.
pub(crate) const fn tbnz_high(rt: Reg, bit: u32, words: i32) -> u32 {
    0xb700_0000 | (bit & 31) << 19 | (words as u32 & 0x3fff) << 5 | r(rt)
}

/// `TBZ` of such a bit.
pub(crate) const fn tbz_high(rt: Reg, bit: u32, words: i32) -> u32 {
    tbnz_high(rt, bit, words) & !(1 << 24)
}

/// The same as [`tbnz_high`] for a bit below 32.
pub(crate) const fn tbnz_low(rt: Reg, bit: u32, words: i32) -> u32 {
    0x3700_0000 | (bit & 31) << 19 | (words as u32 & 0x3fff) << 5 | r(rt)
}

/// The branch `word`, conditional or not, by another number of words.
pub(crate) const fn branch_to(word: u32, words: i32) -> u32 {
    let (from, bits) = if word & 0x7c00_0000 == 0x1400_0000 {
        (0, 26)
    } else if word & 0x7e00_0000 == 0x3600_0000 {
        (5, 14)
    } else {
        (5, 19)
    };
    let field = (1 << bits) - 1;
    word & !(field << from) | (words as u32 & field) << from
}

/// `ADRP` from the page of `at` to that of `to`.
pub(crate) const fn adrp(rd: Reg, at: u64, to: u64) -> Option<u32> {
    let pages = (to >> 12).wrapping_sub(at >> 12) as i64;
    if pages < -(1 << 20) || pages >= 1 << 20 {
        return None;
    }
    let pages = pages as u32;
    Some(0x9000_0000 | (pages & 3) << 29 | (pages >> 2 & 0x7_ffff) << 5 | r(rd))
}

pub(crate) const fn mrs(rt: Reg, reg: a64::SysReg) -> u32 {
    0xd520_0000 | (reg.0 as u32) << 5 | r(rt)
}
pub(crate) const fn msr(reg: a64::SysReg, rt: Reg) -> u32 {
    0xd500_0000 | (reg.0 as u32) << 5 | r(rt)
}

pub(crate) const fn sys(op: a64::SysOp, rt: Reg) -> u32 {
    0xd508_0000 | (op.0 as u32) << 5 | r(rt)
}

pub(crate) const fn movz(rd: Reg, imm: u16) -> u32 {
    0xd280_0000 | (imm as u32) << 5 | r(rd)
}

/// The fields of an immediate of 32 bits with `count` ones from bit `from` on, around the end if they reach it.
/// `count` is 1 to 31.
const fn run(from: u32, count: u32) -> u32 {
    ((32 - from % 32) % 32) << 16 | (count - 1) << 10
}
/// `AND` of 32 bits with `count` ones from bit `from` on.
pub(crate) const fn and_bits(rd: Reg, rn: Reg, from: u32, count: u32) -> u32 {
    0x1200_0000 | run(from, count) | r(rn) << 5 | r(rd)
}
/// `AND` with ones everywhere else.
pub(crate) const fn and_but_bits(rd: Reg, rn: Reg, from: u32, count: u32) -> u32 {
    and_bits(rd, rn, from + count, 32 - count)
}
/// `ORR` with them.
pub(crate) const fn orr_bits(rd: Reg, rn: Reg, from: u32, count: u32) -> u32 {
    0x3200_0000 | run(from, count) | r(rn) << 5 | r(rd)
}

/// The register forms without a shift: `base` has the operation.
const fn three(base: u32, wide: bool, rd: Reg, rn: Reg, rm: Reg) -> u32 {
    sf(wide) | base | r(rm) << 16 | r(rn) << 5 | r(rd)
}
pub(crate) const fn add(wide: bool, rd: Reg, rn: Reg, rm: Reg) -> u32 {
    three(0x0b00_0000, wide, rd, rn, rm)
}
pub(crate) const fn bic(wide: bool, rd: Reg, rn: Reg, rm: Reg) -> u32 {
    three(0x0a20_0000, wide, rd, rn, rm)
}
pub(crate) const fn orr(wide: bool, rd: Reg, rn: Reg, rm: Reg) -> u32 {
    three(0x2a00_0000, wide, rd, rn, rm)
}
pub(crate) const fn eor(wide: bool, rd: Reg, rn: Reg, rm: Reg) -> u32 {
    three(0x4a00_0000, wide, rd, rn, rm)
}
pub(crate) const fn mov(wide: bool, rd: Reg, rm: Reg) -> u32 {
    orr(wide, rd, Reg::ZR, rm)
}
pub(crate) const fn csel(wide: bool, rd: Reg, rn: Reg, rm: Reg, cond: Cond) -> u32 {
    three(0x1a80_0000, wide, rd, rn, rm) | (cond as u32) << 12
}
/// `CRC32CX`: the checksum of `rm`'s 8 bytes, from `rn` on.
pub(crate) const fn crc32cx(rd: Reg, rn: Reg, rm: Reg) -> u32 {
    three(0x1ac0_5c00, true, rd, rn, rm)
}

/// `CMP rn, rm`, `rm` extended from `size`; `rn` is no SP here.
pub(crate) const fn cmp(size: Size, signed: bool, rn: Reg, rm: Reg) -> u32 {
    match size {
        Size::B | Size::H => {
            let extend = size as u32 | (signed as u32) << 2;
            0x6b20_001f | r(rm) << 16 | extend << 13 | r(rn) << 5
        }
        _ => three(0x6b00_0000, size as u32 == 3, Reg::ZR, rn, rm),
    }
}

/// `SXTB` or `SXTH` with `signed`, else `UXTB` or `UXTH`, to 32 bits.
pub(crate) const fn extend(size: Size, signed: bool, rd: Reg, rn: Reg) -> u32 {
    let top = size.bits() - 1;
    (if signed { 0x1300_0000 } else { 0x5300_0000 }) | top << 10 | r(rn) << 5 | r(rd)
}

/// `ADD` or `SUB` of up to 12 bits, 64 bits wide. 31 is SP in both registers.
pub(crate) const fn add_imm(rd: Reg, rn: Reg, imm: i32) -> u32 {
    let base = if imm < 0 { 0xd100_0000 } else { 0x9100_0000 };
    base | (imm.unsigned_abs() & 0xfff) << 10 | r(rn) << 5 | r(rd)
}

/// `LSL Xd, Xn, #32`.
pub(crate) const fn lsl_32(rd: Reg, rn: Reg) -> u32 {
    0xd360_7c00 | r(rn) << 5 | r(rd)
}
/// `AND` with the low 47 bits.
pub(crate) const fn and_low_47(rd: Reg, rn: Reg) -> u32 {
    0x9240_0000 | 46 << 10 | r(rn) << 5 | r(rd)
}
/// `AND` with all but bits 47 to 54, which a tagged pointer has free.
pub(crate) const fn and_but_47_to_54(rd: Reg, rn: Reg) -> u32 {
    0x9240_0000 | 9 << 16 | 55 << 10 | r(rn) << 5 | r(rd)
}
/// `ORR` with bits 47 to 63.
pub(crate) const fn orr_from_47(rd: Reg, rn: Reg) -> u32 {
    0xb240_0000 | 17 << 16 | 16 << 10 | r(rn) << 5 | r(rd)
}
/// `ORR` with bits 47 to 54.
pub(crate) const fn orr_47_to_54(rd: Reg, rn: Reg) -> u32 {
    0xb240_0000 | 17 << 16 | 7 << 10 | r(rn) << 5 | r(rd)
}
/// `EOR` with bit 29, the carry in NZCV.
pub(crate) const fn eor_carry(rd: Reg, rn: Reg) -> u32 {
    0xd240_0000 | 35 << 16 | r(rn) << 5 | r(rd)
}

/// `EOR` with the bit of the other view.
pub(crate) const fn eor_other(rd: Reg, rn: Reg) -> u32 {
    0xd240_0000 | (64 - crate::OTHER.ilog2()) << 16 | r(rn) << 5 | r(rd)
}

/// `ADD` that gives the address of `word`, a load at the sum of two registers, `shift` places apart.
pub(crate) const fn add_as(rd: Reg, word: u32, shift: u8) -> u32 {
    const OPERANDS: u32 = 0x1f << 16 | 7 << 13 | 0x1f << 5;
    0x8b20_0000 | word & OPERANDS | (shift as u32) << 10 | r(rd)
}
/// The same load at `rn` alone.
pub(crate) const fn load_at(word: u32, rn: Reg) -> u32 {
    const KEPT: u32 = 0xffc0_001f;
    word & KEPT | 1 << 24 | r(rn) << 5
}
/// For `word`, a load at a distance from itself, the same at `rn`.
pub(crate) const fn literal_at(word: u32, rn: Reg) -> u32 {
    let base = match (word >> 26 & 1, word >> 30) {
        (0, 0) => 0xb940_0000,
        (0, 1) => 0xf940_0000,
        (0, _) => 0xb980_0000,
        (_, 0) => 0xbd40_0000,
        (_, 1) => 0xfd40_0000,
        _ => 0x3dc0_0000,
    };
    base | r(rn) << 5 | word & 0x1f
}

pub(crate) const fn load_exclusive(size: Size, acquire: bool, rt: Reg, rn: Reg) -> u32 {
    (size as u32) << 30 | 0x085f_7c00 | (acquire as u32) << 15 | r(rn) << 5 | r(rt)
}
pub(crate) const fn store_exclusive(size: Size, release: bool, rs: Reg, rt: Reg, rn: Reg) -> u32 {
    (size as u32) << 30 | 0x0800_7c00 | r(rs) << 16 | (release as u32) << 15 | r(rn) << 5 | r(rt)
}
/// A pair of 4 or 8 bytes each.
pub(crate) const fn load_exclusive_pair(
    size: Size,
    acquire: bool,
    rt: Reg,
    rt2: Reg,
    rn: Reg,
) -> u32 {
    (size as u32 & 1) << 30
        | 0x887f_0000
        | (acquire as u32) << 15
        | r(rt2) << 10
        | r(rn) << 5
        | r(rt)
}
pub(crate) const fn store_exclusive_pair(
    size: Size,
    release: bool,
    rs: Reg,
    rt: Reg,
    rt2: Reg,
    rn: Reg,
) -> u32 {
    (size as u32 & 1) << 30
        | 0x8820_0000
        | r(rs) << 16
        | (release as u32) << 15
        | r(rt2) << 10
        | r(rn) << 5
        | r(rt)
}

/// `LDAR`, or with `load` false `STLR`.
pub(crate) const fn ordered(size: Size, load: bool, rt: Reg, rn: Reg) -> u32 {
    (size as u32) << 30 | 0x089f_fc00 | (load as u32) << 22 | r(rn) << 5 | r(rt)
}
/// The forms with a signed offset of 9 bits: `opc` is 0 to store, 1 to load, 2 and 3 to load with the
/// sign to 64 and to 32 bits. `mode` is 0 for the plain one, 3 for the one that writes back first.
pub(crate) const fn unscaled(size: Size, opc: u32, mode: u32, rt: Reg, rn: Reg, off: i32) -> u32 {
    (size as u32) << 30
        | 0x3800_0000
        | opc << 22
        | (off as u32 & 0x1ff) << 12
        | mode << 10
        | r(rn) << 5
        | r(rt)
}
/// `LDR Xt, [Xn, #off]`, `off` a multiple of 8 below 32 KiB; or `STR`.
pub(crate) const fn x_at(load: bool, rt: Reg, rn: Reg, off: u32) -> u32 {
    0xf900_0000 | (load as u32) << 22 | (off / 8) << 10 | r(rn) << 5 | r(rt)
}
/// `LDR Wt, [Xn, #off]`, `off` a multiple of 4 below 16 KiB; or `STR`.
pub(crate) const fn w_at(load: bool, rt: Reg, rn: Reg, off: u32) -> u32 {
    0xb900_0000 | (load as u32) << 22 | (off / 4) << 10 | r(rn) << 5 | r(rt)
}
/// `LDP Xt, Xt2, [Xn, #off]`, `off` a multiple of 8 below 512; or `STP`.
pub(crate) const fn x_pair_at(load: bool, rt: Reg, rt2: Reg, rn: Reg, off: u32) -> u32 {
    0xa900_0000 | (load as u32) << 22 | (off / 8) << 15 | r(rt2) << 10 | r(rn) << 5 | r(rt)
}
/// `LDP Qt, Qt2, [Xn, #off]`, `off` a multiple of 16 below 1024; or `STP`.
pub(crate) const fn q_pair_at(load: bool, vt: V, vt2: V, rn: Reg, off: u32) -> u32 {
    0xad00_0000
        | (load as u32) << 22
        | (off / 16) << 15
        | (vt2.0 as u32) << 10
        | r(rn) << 5
        | vt.0 as u32
}

/// `ADR rd` of what is so many words from here.
pub(crate) const fn adr(rd: Reg, words: u32) -> u32 {
    0x1000_0000 | (words & 0x7_ffff) << 5 | r(rd)
}

/// `BR`, `BLR` or `RET`.
pub(crate) const fn branch_register(op: a64::BranchOp, rn: Reg) -> u32 {
    let op = match op {
        a64::BranchOp::Br => 0,
        a64::BranchOp::Blr => 1,
        a64::BranchOp::Ret => 2,
    };
    0xd61f_0000 | op << 21 | r(rn) << 5
}

/// Vector operations, by their bits without registers and Q.
const fn vector(base: u32, full: bool, vd: V, vn: V, vm: V) -> u32 {
    (full as u32) << 30 | base | (vm.0 as u32) << 16 | (vn.0 as u32) << 5 | vd.0 as u32
}
/// `SMULL` or `UMULL` of bytes, and with `high` `SMULL2` or `UMULL2`.
pub(crate) const fn mull_bytes(signed: bool, high: bool, vd: V, vn: V, vm: V) -> u32 {
    vector(0x0e20_c000 | (!signed as u32) << 29, high, vd, vn, vm)
}
/// `SADDLP` or `UADDLP` of 8 halfwords to 4 words.
pub(crate) const fn addlp_halves(signed: bool, vd: V, vn: V) -> u32 {
    vector(0x0e60_2800 | (!signed as u32) << 29, true, vd, vn, V(0))
}
/// `ADDP` of words, 4 of them.
pub(crate) const fn addp_words(vd: V, vn: V, vm: V) -> u32 {
    vector(0x0ea0_bc00, true, vd, vn, vm)
}
pub(crate) const fn add_words(full: bool, vd: V, vn: V, vm: V) -> u32 {
    vector(0x0ea0_8400, full, vd, vn, vm)
}
/// `DUP Vd.4S, Vn.S[lane]`.
pub(crate) const fn dup_word(vd: V, vn: V, lane: u8) -> u32 {
    vector(0x0e00_0400, true, vd, vn, V(lane << 3 | 4))
}
pub(crate) const fn eor_vectors(vd: V, vn: V, vm: V) -> u32 {
    vector(0x2e20_1c00, true, vd, vn, vm)
}
/// `vn & !vm`.
pub(crate) const fn bic_vectors(vd: V, vn: V, vm: V) -> u32 {
    vector(0x0e60_1c00, true, vd, vn, vm)
}
pub(crate) const fn orr_vectors(vd: V, vn: V, vm: V) -> u32 {
    vector(0x0ea0_1c00, true, vd, vn, vm)
}
/// `SHL` of two doublewords, by 0 to 63.
pub(crate) const fn shl_doubles(vd: V, vn: V, by: u8) -> u32 {
    vector(0x0f40_5400 | (by as u32) << 16, true, vd, vn, V(0))
}
/// `SRI` of two doublewords, by 1 to 64: the bits shifted out of `vn` leave those of `vd` alone.
pub(crate) const fn sri_doubles(vd: V, vn: V, by: u8) -> u32 {
    vector(0x2f40_4400 | (64 - by as u32) << 16, true, vd, vn, V(0))
}
