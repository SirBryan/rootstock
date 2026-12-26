//! ARM words for the tests, by hand.

/// `add xD, xN, #immediate`
pub(crate) const fn add(d: u32, n: u32, immediate: u32) -> u32 {
    0x9100_0000 | immediate << 10 | n << 5 | d
}
/// `ldr xT, [xN]`
pub(crate) const fn ldr(t: u32, n: u32) -> u32 {
    0xf940_0000 | n << 5 | t
}
/// `str xT, [xN]`
pub(crate) const fn str(t: u32, n: u32) -> u32 {
    0xf900_0000 | n << 5 | t
}
/// `ldrh wT, [xN]`.
pub(crate) const fn ldrh(t: u32, n: u32) -> u32 {
    0x7940_0000 | n << 5 | t
}
/// `subs xD, xN, #0`.
pub(crate) const fn subs(d: u32, n: u32) -> u32 {
    0xf100_0000 | n << 5 | d
}
/// `b`, by so many words.
pub(crate) const fn b(words: i32) -> u32 {
    0x1400_0000 | words as u32 & 0x03ff_ffff
}
