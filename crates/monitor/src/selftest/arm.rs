//! ARM words by hand, for the tests' programs.

use a64::SysReg;

pub(super) const RET: u32 = 0xd65f_03c0;
pub(super) const DSB_ISH: u32 = 0xd503_3b9f;
pub(super) const ISB: u32 = 0xd503_3fdf;
pub(super) const WFI: u32 = 0xd503_207f;
pub(super) const NOP: u32 = 0xd503_201f;
pub(super) const HVC: u32 = 0xd400_0002;
/// `msr PAN, #1` and `msr PAN, #0`
pub(super) const PAN_ON: u32 = 0xd500_419f;
pub(super) const PAN_OFF: u32 = 0xd500_409f;
pub(super) const CMP_X0_X1: u32 = 0xeb01_001f;
pub(super) const CSET_X3_EQ: u32 = 0x9a9f_17e3;
pub(super) const CSET_X4_EQ: u32 = 0x9a9f_17e4;
/// `msr DIT, #1`
pub(super) const MSR_DIT_1: u32 = 0xd503_415f;

// Each takes its register from the low bits.
pub(super) const TLBI_VMALLE1IS: u32 = 0xd508_8300;
pub(super) const TLBI_VAE1IS: u32 = 0xd508_8320;
pub(super) const TLBI_ASIDE1IS: u32 = 0xd508_8340;
pub(super) const TLBI_VAAE1IS: u32 = 0xd508_8360;
pub(super) const TLBI_RVAE1IS: u32 = 0xd508_8220;
pub(super) const TLBI_VMALLE1: u32 = 0xd508_8700;
pub(super) const TLBI_VAE1: u32 = 0xd508_8720;
pub(super) const TLBI_ASIDE1: u32 = 0xd508_8740;
pub(super) const TLBI_VAAE1: u32 = 0xd508_8760;
pub(super) const TLBI_VALE1: u32 = 0xd508_87a0;
pub(super) const TLBI_RVAE1: u32 = 0xd508_8620;

pub(super) const fn movz(d: u32, imm: u32, shift: u32) -> u32 {
    0xd280_0000 | (shift / 16) << 21 | imm << 5 | d
}
pub(super) const fn add(d: u32, n: u32, imm: u32) -> u32 {
    0x9100_0000 | imm << 10 | n << 5 | d
}
/// The same with a multiple of 4096.
pub(super) const fn add_high(d: u32, n: u32, pages: u32) -> u32 {
    add(d, n, pages) | 1 << 22
}
pub(super) const fn add_reg(d: u32, n: u32, m: u32) -> u32 {
    0x8b00_0000 | m << 16 | n << 5 | d
}
pub(super) const fn sub(d: u32, n: u32, imm: u32) -> u32 {
    0xd100_0000 | imm << 10 | n << 5 | d
}
pub(super) const fn sub_reg(d: u32, n: u32, m: u32) -> u32 {
    0xcb00_0000 | m << 16 | n << 5 | d
}
/// The sign as 0 or 1.
pub(super) const fn sign(d: u32, n: u32) -> u32 {
    0xd37f_fc00 | n << 5 | d
}
pub(super) const fn ldr(t: u32, n: u32, off: u32) -> u32 {
    0xf940_0000 | (off / 8) << 10 | n << 5 | t
}
pub(super) const fn ldr_w(t: u32, n: u32, off: u32) -> u32 {
    0xb940_0000 | (off / 4) << 10 | n << 5 | t
}
pub(super) const fn str(t: u32, n: u32, off: u32) -> u32 {
    0xf900_0000 | (off / 8) << 10 | n << 5 | t
}
/// Both go to `xN`, or come from there, and `xN` goes 16 on.
pub(super) const fn ldp_16(t: u32, t2: u32, n: u32) -> u32 {
    0xa8c1_0000 | t2 << 10 | n << 5 | t
}
pub(super) const fn stp_16(t: u32, t2: u32, n: u32) -> u32 {
    0xa881_0000 | t2 << 10 | n << 5 | t
}
/// So many words back unless `xT` is 0.
pub(super) const fn cbnz_back(t: u32, words: u32) -> u32 {
    0xb500_0000 | (words.wrapping_neg() & 0x7_ffff) << 5 | t
}
/// `xT` = what was at `xN`, to which `xS` is added.
pub(super) const fn ldadd(s: u32, t: u32, n: u32) -> u32 {
    0xf820_0000 | s << 16 | n << 5 | t
}
pub(super) const fn ldxr(t: u32, n: u32) -> u32 {
    0xc85f_7c00 | n << 5 | t
}
/// `wS` = 0 if it stored.
pub(super) const fn stxr(s: u32, t: u32, n: u32) -> u32 {
    0xc800_7c00 | s << 16 | n << 5 | t
}
pub(super) const fn str_w(t: u32, n: u32) -> u32 {
    0xb900_0000 | n << 5 | t
}
/// With EL0's rights.
pub(super) const fn ldtr(t: u32, n: u32, off: u32) -> u32 {
    0xf840_0800 | off << 12 | n << 5 | t
}
pub(super) const fn sttr(t: u32, n: u32, off: u32) -> u32 {
    0xf800_0800 | off << 12 | n << 5 | t
}
pub(super) const fn ic_ivau(t: u32) -> u32 {
    0xd50b_7520 | t
}
pub(super) const fn svc(imm: u32) -> u32 {
    0xd400_0001 | imm << 5
}
/// A call of the address in a register.
pub(super) const fn blr(n: u32) -> u32 {
    0xd63f_0000 | n << 5
}
pub(super) const fn msr(register: SysReg, t: u32) -> u32 {
    0xd500_0000 | (register.0 as u32) << 5 | t
}
pub(super) const fn mrs(t: u32, register: SysReg) -> u32 {
    1 << 21 | msr(register, t)
}
pub(super) const fn msr_spsel(imm: u32) -> u32 {
    0xd500_40bf | imm << 8
}
pub(super) const fn msr_daifset(imm: u32) -> u32 {
    0xd503_40df | imm << 8
}
pub(super) const fn msr_daifclr(imm: u32) -> u32 {
    0xd503_40ff | imm << 8
}
pub(super) const fn msr_ssbs(imm: u32) -> u32 {
    0xd503_403f | imm << 8
}
pub(super) const DC_CISW: u32 = 0xd508_7e40;
pub(super) const DC_IVAC: u32 = 0xd508_7620;
pub(super) const DC_CIVAC: u32 = 0xd50b_7e20;
pub(super) const DC_CVAC: u32 = 0xd50b_7a20;
pub(super) const DC_CVAU: u32 = 0xd50b_7b20;
pub(super) const fn xpacd(d: u32) -> u32 {
    0xdac1_47e0 | d
}
pub(super) const fn xpaci(d: u32) -> u32 {
    0xdac1_43e0 | d
}
/// Branches go `by` words on.
pub(super) const fn branch(by: i32) -> u32 {
    0x1400_0000 | by as u32 & 0x3ff_ffff
}
pub(super) const fn bl(by: i32) -> u32 {
    0x9400_0000 | by as u32 & 0x3ff_ffff
}
pub(super) const fn cbnz(t: u32, by: i32) -> u32 {
    0xb500_0000 | (by as u32 & 0x7_ffff) << 5 | t
}
pub(super) const fn cbz(t: u32, by: i32) -> u32 {
    0xb400_0000 | (by as u32 & 0x7_ffff) << 5 | t
}
