extern crate std;

use std::format;
use std::string::ToString;

use a64::decode;

use super::super::float::fpcr::{AHP, DN, FZ, FZ16};
use super::super::float::fpsr::{
    DIVISION_BY_ZERO, INEXACT, INPUT_DENORMAL, INVALID, OVERFLOW, UNDERFLOW,
};
use super::*;

const UP: u32 = 1 << 22;
const DOWN: u32 = 2 << 22;
const ZERO: u32 = 3 << 22;

/// What an ARM CPU made of an instruction.
struct Row {
    text: &'static str,
    word: u32,
    fpcr: u32,
    /// V0, V1 and V2; or X9, for an instruction that reads that.
    operands: [u64; 3],
    /// Of V3 or X10; 0 where it writes neither.
    result: u64,
    fpsr: u32,
    /// Zero before.
    nzcv: u8,
}

const fn row(
    text: &'static str,
    word: u32,
    fpcr: u32,
    operands: [u64; 3],
    result: u64,
    fpsr: u32,
    nzcv: u8,
) -> Row {
    Row {
        text,
        word,
        fpcr,
        operands,
        result,
        fpsr,
        nzcv,
    }
}

/// Asked of an Apple M3 Max.
#[rustfmt::skip]
const ROWS: &[Row] = &[
    // A signalling NaN comes before a quiet one, and the first before the second.
    row("fadd d3, d0, d1", 0x1e61_2803, 0, [0x7ff8_0000_0000_0001, 0xfff0_0000_0000_0004, 0], 0xfff8_0000_0000_0004, INVALID, 0),
    row("fadd d3, d0, d1", 0x1e61_2803, 0, [0x7ff8_0000_0000_0001, 0xfff8_0000_0000_0002, 0], 0x7ff8_0000_0000_0001, 0, 0),
    row("fadd d3, d0, d1", 0x1e61_2803, 0, [0x7ff0_0000_0000_0003, 0xfff0_0000_0000_0004, 0], 0x7ff8_0000_0000_0003, INVALID, 0),
    row("fadd d3, d0, d1", 0x1e61_2803, DN, [0x7ff8_0000_0000_0001, 0x3ff0_0000_0000_0000, 0], 0x7ff8_0000_0000_0000, 0, 0),
    row("fmadd d3, d0, d1, d2", 0x1f41_0803, 0, [0x7ff8_0000_0000_0001, 0xfff8_0000_0000_0002, 0x7ff8_0000_0000_0005], 0x7ff8_0000_0000_0005, 0, 0),
    row("fmadd d3, d0, d1, d2", 0x1f41_0803, 0, [0x7ff0_0000_0000_0003, 0xfff8_0000_0000_0002, 0x7ff8_0000_0000_0005], 0x7ff8_0000_0000_0003, INVALID, 0),
    // An operand is negated before the NaN is chosen, a result after.
    row("fmsub d3, d0, d1, d2", 0x1f41_8803, 0, [0x7ff8_0000_0000_0001, 0x3ff0_0000_0000_0000, 0x3ff0_0000_0000_0000], 0xfff8_0000_0000_0001, 0, 0),
    row("fsub d3, d0, d1", 0x1e61_3803, 0, [0x3ff0_0000_0000_0000, 0x7ff8_0000_0000_0001, 0], 0x7ff8_0000_0000_0001, 0, 0),
    row("fnmul d3, d0, d1", 0x1e61_8803, 0, [0x7ff8_0000_0000_0001, 0x3ff0_0000_0000_0000, 0], 0xfff8_0000_0000_0001, 0, 0),
    row("fnmul d3, d0, d1", 0x1e61_8803, 0, [0, 0x7ff0_0000_0000_0000, 0], 0xfff8_0000_0000_0000, INVALID, 0),
    row("fneg d3, d0", 0x1e61_4003, 0, [0x7ff0_0000_0000_0003, 0, 0], 0xfff0_0000_0000_0003, 0, 0),
    // Invalid operations give the positive default NaN.
    row("fadd d3, d0, d1", 0x1e61_2803, 0, [0x7ff0_0000_0000_0000, 0xfff0_0000_0000_0000, 0], 0x7ff8_0000_0000_0000, INVALID, 0),
    row("fmul d3, d0, d1", 0x1e61_0803, 0, [0x8000_0000_0000_0000, 0x7ff0_0000_0000_0000, 0], 0x7ff8_0000_0000_0000, INVALID, 0),
    row("fdiv d3, d0, d1", 0x1e61_1803, 0, [0, 0x8000_0000_0000_0000, 0], 0x7ff8_0000_0000_0000, INVALID, 0),
    row("fsqrt d3, d0", 0x1e61_c003, 0, [0xbff0_0000_0000_0000, 0, 0], 0x7ff8_0000_0000_0000, INVALID, 0),
    row("fmadd d3, d0, d1, d2", 0x1f41_0803, 0, [0, 0x7ff0_0000_0000_0000, 0x7ff8_0000_0000_0001], 0x7ff8_0000_0000_0000, INVALID, 0),
    row("fmadd d3, d0, d1, d2", 0x1f41_0803, 0, [0, 0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0003], 0x7ff8_0000_0000_0003, INVALID, 0),
    // Zeros and their signs.
    row("fadd d3, d0, d1", 0x1e61_2803, 0, [0x3ff0_0000_0000_0000, 0xbff0_0000_0000_0000, 0], 0, 0, 0),
    row("fadd d3, d0, d1", 0x1e61_2803, DOWN, [0x3ff0_0000_0000_0000, 0xbff0_0000_0000_0000, 0], 0x8000_0000_0000_0000, 0, 0),
    row("fsqrt d3, d0", 0x1e61_c003, 0, [0x8000_0000_0000_0000, 0, 0], 0x8000_0000_0000_0000, 0, 0),
    row("fdiv d3, d0, d1", 0x1e61_1803, 0, [0xbff0_0000_0000_0000, 0, 0], 0xfff0_0000_0000_0000, DIVISION_BY_ZERO, 0),
    row("fmax d3, d0, d1", 0x1e61_4803, 0, [0x8000_0000_0000_0000, 0, 0], 0, 0, 0),
    row("fmin d3, d0, d1", 0x1e61_5803, 0, [0, 0x8000_0000_0000_0000, 0], 0x8000_0000_0000_0000, 0, 0),
    // A quiet NaN gives way to a number in FMAXNM alone.
    row("fmax d3, d0, d1", 0x1e61_4803, 0, [0x7ff8_0000_0000_0001, 0x3ff0_0000_0000_0000, 0], 0x7ff8_0000_0000_0001, 0, 0),
    row("fmaxnm d3, d0, d1", 0x1e61_6803, 0, [0x7ff8_0000_0000_0001, 0x3ff0_0000_0000_0000, 0], 0x3ff0_0000_0000_0000, 0, 0),
    row("fminnm d3, d0, d1", 0x1e61_7803, 0, [0x3ff0_0000_0000_0000, 0x7ff8_0000_0000_0001, 0], 0x3ff0_0000_0000_0000, 0, 0),
    row("fmaxnm d3, d0, d1", 0x1e61_6803, 0, [0x7ff0_0000_0000_0003, 0x3ff0_0000_0000_0000, 0], 0x7ff8_0000_0000_0003, INVALID, 0),
    row("fmaxnm d3, d0, d1", 0x1e61_6803, 0, [0x7ff8_0000_0000_0001, 0xfff8_0000_0000_0002, 0], 0x7ff8_0000_0000_0001, 0, 0),
    // Underflow is told from the value before rounding:
    // the first three products are just below the least normal number.
    row("fmul d3, d0, d1", 0x1e61_0803, 0, [0x10_0000_0000_0001, 0x3fef_ffff_ffff_fffe, 0], 0x10_0000_0000_0000, UNDERFLOW | INEXACT, 0),
    row("fmul d3, d0, d1", 0x1e61_0803, FZ, [0x10_0000_0000_0001, 0x3fef_ffff_ffff_fffe, 0], 0, UNDERFLOW, 0),
    row("fmul s3, s0, s1", 0x1e21_0803, 0, [0x80_0001, 0x3f7f_fffe, 0], 0x80_0000, UNDERFLOW | INEXACT, 0),
    row("fmul d3, d0, d1", 0x1e61_0803, 0, [3, 0x3fe0_0000_0000_0000, 0], 2, UNDERFLOW | INEXACT, 0),
    row("fmul d3, d0, d1", 0x1e61_0803, 0, [2, 0x3fe0_0000_0000_0000, 0], 1, 0, 0),
    // Too large.
    row("fmul d3, d0, d1", 0x1e61_0803, 0, [0x7e37_e43c_8800_759c, 0x7e37_e43c_8800_759c, 0], 0x7ff0_0000_0000_0000, OVERFLOW | INEXACT, 0),
    row("fmul d3, d0, d1", 0x1e61_0803, ZERO, [0x7e37_e43c_8800_759c, 0x7e37_e43c_8800_759c, 0], 0x7fef_ffff_ffff_ffff, OVERFLOW | INEXACT, 0),
    row("fmul d3, d0, d1", 0x1e61_0803, UP, [0xfe37_e43c_8800_759c, 0x7e37_e43c_8800_759c, 0], 0xffef_ffff_ffff_ffff, OVERFLOW | INEXACT, 0),
    row("fcvt h3, s0", 0x1e23_c003, 0, [0x477f_ef00, 0, 0], 0x7bff, INEXACT, 0),
    row("fcvt h3, s0", 0x1e23_c003, 0, [0x477f_f000, 0, 0], 0x7c00, OVERFLOW | INEXACT, 0),
    // Denormal operands and results under FZ, and FZ16 for half precision.
    row("fadd d3, d0, d1", 0x1e61_2803, 0, [1, 0x3ff0_0000_0000_0000, 0], 0x3ff0_0000_0000_0000, INEXACT, 0),
    row("fadd d3, d0, d1", 0x1e61_2803, FZ, [1, 1, 0], 0, INPUT_DENORMAL, 0),
    row("fdiv d3, d0, d1", 0x1e61_1803, FZ, [1, 0, 0], 0x7ff8_0000_0000_0000, INVALID | INPUT_DENORMAL, 0),
    row("fsub d3, d0, d1", 0x1e61_3803, FZ, [0x10_0000_0000_0001, 0x10_0000_0000_0000, 0], 0, UNDERFLOW, 0),
    row("fcmp d0, d1", 0x1e61_2000, FZ, [1, 0, 0], 0, INPUT_DENORMAL, 6),
    row("fadd h3, h0, h1", 0x1ee1_2803, FZ, [1, 1, 0], 2, 0, 0),
    row("fadd h3, h0, h1", 0x1ee1_2803, FZ16, [1, 1, 0], 0, 0, 0),
    row("fcvt s3, h0", 0x1ee2_4003, FZ16, [1, 0, 0], 0x3380_0000, 0, 0),
    row("fcvtzs x10, d0", 0x9e78_000a, FZ, [1, 0, 0], 0, INPUT_DENORMAL, 0),
    row("fcvtzs x10, d0", 0x9e78_000a, 0, [1, 0, 0], 0, INEXACT, 0),
    // Between formats.
    row("fcvt s3, d0", 0x1e62_4003, 0, [0x7ff0_0500_0000_0003, 0, 0], 0x7fc0_2800, INVALID, 0),
    row("fcvt d3, s0", 0x1e22_c003, 0, [0xffc0_0001, 0, 0], 0xfff8_0000_2000_0000, 0, 0),
    row("fcvt h3, s0", 0x1e23_c003, 0, [0x7fc0_2000, 0, 0], 0x7e01, 0, 0),
    row("fcvt h3, s0", 0x1e23_c003, AHP, [0x477f_f000, 0, 0], 0x7c00, INEXACT, 0),
    row("fcvt h3, s0", 0x1e23_c003, AHP, [0x7f80_0000, 0, 0], 0x7fff, INVALID, 0),
    row("fcvt h3, s0", 0x1e23_c003, AHP, [0xffc0_0001, 0, 0], 0x8000, INVALID, 0),
    row("fcvt s3, h0", 0x1ee2_4003, AHP, [0x7c00, 0, 0], 0x4780_0000, 0, 0),
    row("fcvt h3, d0", 0x1e63_c003, 0, [0x3ff0_0200_0000_0001, 0, 0], 0x3c01, INEXACT, 0),
    row("bfcvt h3, s0", 0x1e63_4003, 0, [0x3f80_8000, 0, 0], 0x3f80, INEXACT, 0),
    row("bfcvt h3, s0", 0x1e63_4003, 0, [0x3f80_8001, 0, 0], 0x3f81, INEXACT, 0),
    // To an integer in floating point.
    row("frinta d3, d0", 0x1e66_4003, 0, [0x3fdf_ffff_ffff_ffff, 0, 0], 0, 0, 0),
    row("frinta d3, d0", 0x1e66_4003, 0, [0xc004_0000_0000_0000, 0, 0], 0xc008_0000_0000_0000, 0, 0),
    row("frintn d3, d0", 0x1e64_4003, 0, [0xc004_0000_0000_0000, 0, 0], 0xc000_0000_0000_0000, 0, 0),
    row("frintn d3, d0", 0x1e64_4003, 0, [0xbfe0_0000_0000_0000, 0, 0], 0x8000_0000_0000_0000, 0, 0),
    row("frintx d3, d0", 0x1e67_4003, UP, [0x3fd0_0000_0000_0000, 0, 0], 0x3ff0_0000_0000_0000, INEXACT, 0),
    row("frinti d3, d0", 0x1e67_c003, UP, [0x3fd0_0000_0000_0000, 0, 0], 0x3ff0_0000_0000_0000, 0, 0),
    row("frint32z d3, d0", 0x1e68_4003, 0, [0xbfe0_0000_0000_0000, 0, 0], 0x8000_0000_0000_0000, INEXACT, 0),
    row("frint32z d3, d0", 0x1e68_4003, 0, [0x41e0_0000_0000_0000, 0, 0], 0xc1e0_0000_0000_0000, INVALID, 0),
    row("frint32z d3, d0", 0x1e68_4003, 0, [0x7ff8_0000_0000_0001, 0, 0], 0xc1e0_0000_0000_0000, INVALID, 0),
    // To integers.
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0xbff8_0000_0000_0000, 0, 0], 0xffff_ffff, INEXACT, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0x41df_ffff_ffe0_0000, 0, 0], 0x7fff_ffff, INEXACT, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0x41e0_0000_0010_0000, 0, 0], 0x7fff_ffff, INVALID, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0xfff0_0000_0000_0000, 0, 0], 0x8000_0000, INVALID, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0x7ff8_0000_0000_0001, 0, 0], 0, INVALID, 0),
    row("fcvtzu w10, d0", 0x1e79_000a, 0, [0xbfe0_0000_0000_0000, 0, 0], 0, INEXACT, 0),
    row("fcvtzu w10, d0", 0x1e79_000a, 0, [0xbff0_0000_0000_0000, 0, 0], 0, INVALID, 0),
    row("fcvtzu x10, d0", 0x9e79_000a, 0, [0x43f0_0000_0000_0000, 0, 0], 0xffff_ffff_ffff_ffff, INVALID, 0),
    row("fcvtas w10, d0", 0x1e64_000a, 0, [0x4004_0000_0000_0000, 0, 0], 3, INEXACT, 0),
    row("fcvtns w10, d0", 0x1e60_000a, 0, [0x4004_0000_0000_0000, 0, 0], 2, INEXACT, 0),
    row("fcvtms w10, d0", 0x1e70_000a, 0, [0xc004_0000_0000_0000, 0, 0], 0xffff_fffd, INEXACT, 0),
    row("fcvtps w10, d0", 0x1e68_000a, 0, [0xc004_0000_0000_0000, 0, 0], 0xffff_fffe, INEXACT, 0),
    row("fcvtzs w10, d0, #16", 0x1e58_c00a, 0, [0x3ff8_0000_0000_0000, 0, 0], 0x1_8000, 0, 0),
    row("fcvtzs w10, d0, #16", 0x1e58_c00a, 0, [0x40e0_0000_0000_0000, 0, 0], 0x7fff_ffff, INVALID, 0),
    // At the ends of what an integer holds.
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0x41e0_0000_0000_0000, 0, 0], 0x7fff_ffff, INVALID, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0x41df_ffff_ffff_ffff, 0, 0], 0x7fff_ffff, INEXACT, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0xc1e0_0000_0000_0000, 0, 0], 0x8000_0000, 0, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0xc1df_ffff_ffff_ffff, 0, 0], 0x8000_0001, INEXACT, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0xc1e0_0000_0000_0001, 0, 0], 0x8000_0000, INEXACT, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0xc1e0_0000_0020_0000, 0, 0], 0x8000_0000, INVALID, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0xc1e0_0000_001f_ffff, 0, 0], 0x8000_0000, INEXACT, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0xfff8_0000_0000_0001, 0, 0], 0, INVALID, 0),
    row("fcvtzs w10, d0", 0x1e78_000a, 0, [0x7ff0_0000_0000_0001, 0, 0], 0, INVALID, 0),
    row("fcvtns w10, d0", 0x1e60_000a, 0, [0x41df_ffff_ffe0_0000, 0, 0], 0x7fff_ffff, INVALID, 0),
    row("fcvtns w10, d0", 0x1e60_000a, 0, [0xc1e0_0000_0010_0000, 0, 0], 0x8000_0000, INEXACT, 0),
    row("fcvtns w10, d0", 0x1e60_000a, 0, [0xc1e0_0000_0010_0001, 0, 0], 0x8000_0000, INVALID, 0),
    row("fcvtas w10, d0", 0x1e64_000a, 0, [0x41df_ffff_ffe0_0000, 0, 0], 0x7fff_ffff, INVALID, 0),
    row("fcvtas w10, d0", 0x1e64_000a, 0, [0xc1e0_0000_0010_0000, 0, 0], 0x8000_0000, INVALID, 0),
    row("fcvtps w10, d0", 0x1e68_000a, 0, [0x41df_ffff_ffe0_0000, 0, 0], 0x7fff_ffff, INVALID, 0),
    row("fcvtps w10, d0", 0x1e68_000a, 0, [0xc1e0_0000_0010_0000, 0, 0], 0x8000_0000, INEXACT, 0),
    row("fcvtms w10, d0", 0x1e70_000a, 0, [0xc1e0_0000_0010_0000, 0, 0], 0x8000_0000, INVALID, 0),
    row("fcvtzs x10, d0", 0x9e78_000a, 0, [0x43e0_0000_0000_0000, 0, 0], 0x7fff_ffff_ffff_ffff, INVALID, 0),
    row("fcvtzs x10, d0", 0x9e78_000a, 0, [0x43df_ffff_ffff_ffff, 0, 0], 0x7fff_ffff_ffff_fc00, 0, 0),
    row("fcvtzs x10, d0", 0x9e78_000a, 0, [0xc3e0_0000_0000_0000, 0, 0], 0x8000_0000_0000_0000, 0, 0),
    row("fcvtzs x10, d0", 0x9e78_000a, 0, [0xc3e0_0000_0000_0001, 0, 0], 0x8000_0000_0000_0000, INVALID, 0),
    row("fcvtzs x10, d0", 0x9e78_000a, 0, [0x7ff8_0000_0000_0001, 0, 0], 0, INVALID, 0),
    row("fcvtzu w10, d0", 0x1e79_000a, 0, [0x41f0_0000_0000_0000, 0, 0], 0xffff_ffff, INVALID, 0),
    row("fcvtzu w10, d0", 0x1e79_000a, 0, [0x41ef_ffff_ffff_ffff, 0, 0], 0xffff_ffff, INEXACT, 0),
    row("fcvtzu w10, d0", 0x1e79_000a, 0, [0xbfef_ffff_ffff_ffff, 0, 0], 0, INEXACT, 0),
    row("fcvtzu w10, d0", 0x1e79_000a, 0, [0x8000_0000_0000_0000, 0, 0], 0, 0, 0),
    row("fcvtzu w10, d0", 0x1e79_000a, 0, [0x7ff8_0000_0000_0001, 0, 0], 0, INVALID, 0),
    row("fcvtzu w10, d0", 0x1e79_000a, 0, [0xfff8_0000_0000_0001, 0, 0], 0, INVALID, 0),
    row("fcvtzu x10, d0", 0x9e79_000a, 0, [0x43e0_0000_0000_0000, 0, 0], 0x8000_0000_0000_0000, 0, 0),
    row("fcvtzu x10, d0", 0x9e79_000a, 0, [0x43ef_ffff_ffff_ffff, 0, 0], 0xffff_ffff_ffff_f800, 0, 0),
    row("fcvtzu x10, d0", 0x9e79_000a, 0, [0xbff0_0000_0000_0000, 0, 0], 0, INVALID, 0),
    row("fcvtzs w10, s0", 0x1e38_000a, 0, [0x4f00_0000, 0, 0], 0x7fff_ffff, INVALID, 0),
    row("fcvtzs w10, s0", 0x1e38_000a, 0, [0x4eff_ffff, 0, 0], 0x7fff_ff80, 0, 0),
    row("fcvtzs w10, s0", 0x1e38_000a, 0, [0xcf00_0000, 0, 0], 0x8000_0000, 0, 0),
    row("fcvtzs w10, s0", 0x1e38_000a, 0, [0xcf00_0001, 0, 0], 0x8000_0000, INVALID, 0),
    row("fcvtzs w10, s0", 0x1e38_000a, 0, [0x7fc0_0001, 0, 0], 0, INVALID, 0),
    row("fcvtzs w10, s0", 0x1e38_000a, 0, [0xffc0_0001, 0, 0], 0, INVALID, 0),
    row("fcvtzu w10, s0", 0x1e39_000a, 0, [0x4f00_0000, 0, 0], 0x8000_0000, 0, 0),
    row("fcvtzu w10, s0", 0x1e39_000a, 0, [0x4f7f_ffff, 0, 0], 0xffff_ff00, 0, 0),
    row("fcvtzu w10, s0", 0x1e39_000a, 0, [0x4f80_0000, 0, 0], 0xffff_ffff, INVALID, 0),
    row("fcvtzu w10, s0", 0x1e39_000a, 0, [0xbf80_0000, 0, 0], 0, INVALID, 0),
    row("fcvtzu w10, s0", 0x1e39_000a, 0, [0xbf7f_ffff, 0, 0], 0, INEXACT, 0),
    row("fcvtzs w10, h0", 0x1ef8_000a, 0, [0x7bff, 0, 0], 0xffe0, 0, 0),
    row("fcvtzs w10, h0", 0x1ef8_000a, 0, [0x7c00, 0, 0], 0x7fff_ffff, INVALID, 0),
    row("fcvtzs w10, h0", 0x1ef8_000a, 0, [0xfc00, 0, 0], 0x8000_0000, INVALID, 0),
    row("fcvtzs w10, h0", 0x1ef8_000a, 0, [0x7e01, 0, 0], 0, INVALID, 0),
    row("fcvtzs w10, d0, #16", 0x1e58_c00a, 0, [0x40df_ffff_ffff_ffff, 0, 0], 0x7fff_ffff, INEXACT, 0),
    row("fcvtzs w10, d0, #16", 0x1e58_c00a, 0, [0xc0e0_0000_0000_0000, 0, 0], 0x8000_0000, 0, 0),
    row("fcvtzs w10, d0, #16", 0x1e58_c00a, 0, [0xc0e0_0000_0000_0001, 0, 0], 0x8000_0000, INEXACT, 0),
    row("fcvtzu w10, d0, #16", 0x1e59_c00a, 0, [0x40f0_0000_0000_0000, 0, 0], 0xffff_ffff, INVALID, 0),
    row("fcvtzu w10, d0, #16", 0x1e59_c00a, 0, [0x40ef_ffff_ffff_ffff, 0, 0], 0xffff_ffff, INEXACT, 0),
    row("fcvtzu w10, d0, #16", 0x1e59_c00a, 0, [0xbef0_0000_0000_0000, 0, 0], 0, INVALID, 0),
    row("fcvtzu w10, d0, #16", 0x1e59_c00a, 0, [0xbeef_ffff_ffff_ffff, 0, 0], 0, INEXACT, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x41df_ffff_ffff_ffff, 0, 0], 0x7fff_ffff, INEXACT, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x41e0_0000_0000_0000, 0, 0], 0x8000_0000, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0xc1e0_0000_0020_0000, 0, 0], 0x7fff_ffff, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0xc1e0_0000_0000_0001, 0, 0], 0x8000_0000, INEXACT, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0xc1e0_0000_001f_ffff, 0, 0], 0x8000_0000, INEXACT, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x43e0_0000_0000_0000, 0, 0], 0, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x452f_ffff_ffff_ffff, 0, 0], 0x8000_0000, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0xc33f_ffff_ffff_ffff, 0, 0], 1, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x7ff8_0000_0000_0001, 0, 0], 0, INVALID, 0),
    // From integers.
    row("scvtf s3, w9", 0x1e22_0123, 0, [0x100_0001, 0, 0], 0x4b80_0000, INEXACT, 0),
    row("scvtf s3, w9", 0x1e22_0123, UP, [0x100_0001, 0, 0], 0x4b80_0001, INEXACT, 0),
    row("ucvtf d3, x9", 0x9e63_0123, 0, [0xffff_ffff_ffff_ffff, 0, 0], 0x43f0_0000_0000_0000, INEXACT, 0),
    row("scvtf d3, x9", 0x9e62_0123, 0, [0xffff_ffff_ffff_ffff, 0, 0], 0xbff0_0000_0000_0000, 0, 0),
    row("scvtf d3, w9, #16", 0x1e42_c123, 0, [0xffff_ffff, 0, 0], 0xbef0_0000_0000_0000, 0, 0),
    row("ucvtf h3, w9", 0x1ee3_0123, 0, [0xfff0, 0, 0], 0x7c00, OVERFLOW | INEXACT, 0),
    row("scvtf s3, w9", 0x1e22_0123, DOWN, [0, 0, 0], 0, 0, 0),
    // Comparisons.
    row("fcmp d0, d1", 0x1e61_2000, 0, [0x3ff0_0000_0000_0000, 0x4000_0000_0000_0000, 0], 0, 0, 8),
    row("fcmp d0, d1", 0x1e61_2000, 0, [0x8000_0000_0000_0000, 0, 0], 0, 0, 6),
    row("fcmp d0, d1", 0x1e61_2000, 0, [0x4000_0000_0000_0000, 0x3ff0_0000_0000_0000, 0], 0, 0, 2),
    row("fcmp d0, d1", 0x1e61_2000, 0, [0x7ff8_0000_0000_0001, 0x3ff0_0000_0000_0000, 0], 0, 0, 3),
    row("fcmpe d0, d1", 0x1e61_2010, 0, [0x7ff8_0000_0000_0001, 0x3ff0_0000_0000_0000, 0], 0, INVALID, 3),
    row("fcmp d0, d1", 0x1e61_2000, 0, [0x3ff0_0000_0000_0000, 0x7ff0_0000_0000_0003, 0], 0, INVALID, 3),
    row("fcmp d0, #0.0", 0x1e60_2008, 0, [0xbff0_0000_0000_0000, 0, 0], 0, 0, 8),
    // JavaScript's conversion: modulo 2^32, Z for an exact one.
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0xc014_0000_0000_0000, 0, 0], 0xffff_fffb, 0, 4),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x8000_0000_0000_0000, 0, 0], 0, 0, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x3ff8_0000_0000_0000, 0, 0], 1, INEXACT, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x41f0_0000_0078_0000, 0, 0], 7, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0xc1e0_0000_0000_0000, 0, 0], 0x8000_0000, 0, 4),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0xc200_0000_0018_0000, 0, 0], 0xffff_fffd, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x4630_0000_0000_0000, 0, 0], 0, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0x7ff0_0000_0000_0000, 0, 0], 0, INVALID, 0),
    row("fjcvtzs w10, d0", 0x1e7e_000a, 0, [0, 0, 0], 0, 0, 4),
];

#[test]
fn an_instruction_does_what_an_arm_cpu_did() {
    for row in ROWS {
        let inst = decode(row.word);
        assert_eq!(inst.to_string(), row.text);
        let mut cpu = Cpu::RESET;
        cpu.fpcr = row.fpcr;
        // An instruction adds to the cumulative bits. This is one that none of these sets.
        cpu.fpsr = 1 << 27;
        cpu.flags = Flags::from_arm(0);
        for (v, operand) in cpu.v.iter_mut().zip(row.operands) {
            // What is above the operand must not matter.
            *v = [operand, !0];
        }
        cpu.x[9] = row.operands[0];
        cpu.v[3] = [0, !0];
        assert!(operate(&mut cpu, &inst), "{}", row.text);

        let context = || format!("{} on {:x?}, FPCR {:#x}", row.text, row.operands, row.fpcr);
        assert_eq!(cpu.v[3][0] | cpu.x[10], row.result, "{}", context());
        assert_eq!(cpu.fpsr, 1 << 27 | row.fpsr, "FPSR of {}", context());
        let nzcv = to_arm(FlagsAt::Saved, cpu.flags, 0) >> 28;
        assert_eq!(nzcv, row.nzcv.into(), "NZCV of {}", context());
        let writes_v3 = cpu.v[3] != [0, !0];
        assert!(!writes_v3 || cpu.v[3][1] == 0, "{}", context());
    }
}

#[test]
fn a_conditional_comparison_gives_its_own_flags_where_the_condition_fails() {
    let inst = decode(0x1e61_0402); // fccmp d0, d1, #2, eq
    assert_eq!(inst.to_string(), "fccmp d0, d1, #2, eq");
    for (before, after) in [(0b0100, 0b0110), (0b1011, 0b0010)] {
        let mut cpu = Cpu::RESET;
        cpu.flags = Flags::from_arm(before << 28);
        assert!(operate(&mut cpu, &inst));
        assert_eq!(to_arm(FlagsAt::Saved, cpu.flags, 0) >> 28, after);
    }
}

#[test]
fn a_condition_and_its_inverse_never_agree() {
    let pairs = [
        (Cond::Eq, Cond::Ne),
        (Cond::Cs, Cond::Cc),
        (Cond::Mi, Cond::Pl),
        (Cond::Vs, Cond::Vc),
        (Cond::Hi, Cond::Ls),
        (Cond::Ge, Cond::Lt),
        (Cond::Gt, Cond::Le),
    ];
    for nzcv in 0..16 {
        for (cond, inverse) in pairs {
            assert_ne!(
                holds(cond, nzcv << 28),
                holds(inverse, nzcv << 28),
                "{cond:?}"
            );
        }
    }
}

#[test]
fn an_instruction_of_another_kind_changes_nothing() {
    let mut cpu = Cpu::RESET;
    assert!(!operate(&mut cpu, &decode(0xd503_201f)));
    assert_eq!((cpu.x, cpu.v, cpu.fpsr), (Cpu::RESET.x, Cpu::RESET.v, 0));
}
