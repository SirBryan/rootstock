//! ARM words by hand, for the tests' programs.

pub(super) const RET: u32 = 0xd65f_03c0;
pub(super) const DSB_ISH: u32 = 0xd503_3b9f;
pub(super) const ISB: u32 = 0xd503_3fdf;
pub(super) const WFI: u32 = 0xd503_207f;
pub(super) const HVC: u32 = 0xd400_0002;

pub(super) const fn movz(d: u32, imm: u32, shift: u32) -> u32 {
    0xd280_0000 | (shift / 16) << 21 | imm << 5 | d
}
pub(super) const fn add(d: u32, n: u32, imm: u32) -> u32 {
    0x9100_0000 | imm << 10 | n << 5 | d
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
pub(super) const fn str(t: u32, n: u32, off: u32) -> u32 {
    0xf900_0000 | (off / 8) << 10 | n << 5 | t
}
pub(super) const fn str_w(t: u32, n: u32) -> u32 {
    0xb900_0000 | n << 5 | t
}
pub(super) const fn ic_ivau(t: u32) -> u32 {
    0xd50b_7520 | t
}
pub(super) const fn svc(imm: u32) -> u32 {
    0xd400_0001 | imm << 5
}
/// Branches go `by` words on.
pub(super) const fn bl(by: i32) -> u32 {
    0x9400_0000 | by as u32 & 0x3ff_ffff
}
pub(super) const fn cbnz(t: u32, by: i32) -> u32 {
    0xb500_0000 | (by as u32 & 0x7_ffff) << 5 | t
}
pub(super) const fn cbz(t: u32, by: i32) -> u32 {
    0xb400_0000 | (by as u32 & 0x7_ffff) << 5 | t
}
