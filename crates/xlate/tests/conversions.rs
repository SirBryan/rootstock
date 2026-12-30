//! Numbers to integers, at the borders of these: FCVT to a general register, FRINT32, FRINT64 and FRINTA by Arm's words for them, FPSR included.
//! The recorded answers of a chip have few such numbers, and x86 has one answer for all that is out of reach.
#![cfg(target_arch = "x86_64")]

use std::error::Error;

use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::{Tester, features};
use state::{Features, Plan};

const INVALID: u32 = 1;
const INEXACT: u32 = 1 << 4;
const DENORMAL: u32 = 1 << 7;
const FLUSHES: u32 = 1 << 24;
const ONE_NAN: u32 = 1 << 25;

/// To the nearest, up, down, to zero, and to the nearest with ties away from zero, as FPCR and the instructions number them.
fn rounded(number: f64, how: u32) -> f64 {
    match how {
        0 => number.round_ties_even(),
        1 => number.ceil(),
        2 => number.floor(),
        3 => number.trunc(),
        _ => number.round(),
    }
}

/// The integer, of `bits` bits, in the lower ones, and what FPSR notes.
fn converted(number: f64, how: u32, signed: bool, bits: u32) -> (u64, u32) {
    let power = |by: u32| 2_f64.powi(by.cast_signed());
    let (least, end) = if signed {
        (-power(bits - 1), power(bits - 1))
    } else {
        (0.0, power(bits))
    };
    let integer = rounded(number, how);
    let ones = u64::MAX >> (64 - bits);
    if number.is_nan() {
        (0, INVALID)
    } else if integer < least {
        (if signed { 1 << (bits - 1) } else { 0 }, INVALID)
    } else if integer >= end {
        (if signed { ones >> 1 } else { ones }, INVALID)
    } else {
        let told = if integer == number { 0 } else { INEXACT };
        ((integer as i128) as u64 & ones, told)
    }
}

/// The numbers next to each border, on both sides, as doubles that a single also has, or not.
fn numbers(is_double: bool) -> Vec<u64> {
    let mut all = Vec::new();
    let mut add = |number: f64| {
        for number in [number, -number] {
            for step in -2..=2 {
                all.push(if is_double {
                    number.to_bits().wrapping_add_signed(step)
                } else {
                    (number as f32)
                        .to_bits()
                        .wrapping_add_signed(step as i32)
                        .into()
                });
            }
        }
    };
    let powers = [
        -32, -9, -1, 0, 1, 21, 22, 23, 24, 30, 31, 32, 33, 50, 51, 52, 53, 54, 55, 62, 63, 64, 65,
    ];
    for power in powers {
        let power = 2_f64.powi(power);
        for more in [-1.5, -1.0, -0.5, 0.0, 0.5, 1.0, 1.5] {
            add(power + more);
        }
    }
    let least = if is_double {
        f64::MIN_POSITIVE
    } else {
        f32::MIN_POSITIVE.into()
    };
    // Around infinity are the largest numbers and signaling NaNs.
    [0.3, least, f64::INFINITY, f64::NAN]
        .into_iter()
        .for_each(add);
    // Around zero alone there is none on the other side.
    all.extend([0, 1, 2, 3]);
    let sign = if is_double { 1 << 63 } else { 1 << 31 };
    all.extend([sign, sign + 1, sign + 2]);
    all.sort_unstable();
    all.dedup();
    all
}

struct Runs {
    tester: Tester<Translator>,
    memory: Box<[u8; WINDOW_BYTES]>,
}

impl Runs {
    fn new(features: Features) -> Result<Runs, Box<dyn Error>> {
        let plan = Plan::new(features);
        Ok(Runs {
            tester: Tester::new(Translator::new(plan.clone()), plan)?,
            memory: Box::new([0; WINDOW_BYTES]),
        })
    }

    /// Runs the instruction on `d1` and has its answer in `x0` or `d0`, and FPSR.
    fn hold(&mut self, word: u32, bits: u64, fpcr: u32, expected: (Option<u64>, Option<u64>, u32)) {
        let mut state = State {
            x: [0; 31],
            sp: 0,
            pc: CODE_AT,
            nzcv: 0,
            v: [u128::MAX; 32],
            fpcr,
            fpsr: 0,
        };
        state.v[1] = u128::from(bits) | (u128::MAX << 64);
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut self.memory,
        };
        let outcome = self.tester.run(&[word | 1 << 5], &mut state, &mut window);
        assert_eq!(outcome, Outcome::Done);
        let (x, v, fpsr) = expected;
        let found = (x.map(|_| state.x[0]), v.map(|_| state.v[0]), state.fpsr);
        assert_eq!(
            found,
            (x, v.map(u128::from), fpsr),
            "{word:08x} of {bits:#x}, FPCR {fpcr:#x}"
        );
    }
}

/// The number, zero for a denormal one that FPCR has flushed, and whether it was.
fn read(bits: u64, is_double: bool, fpcr: u32) -> (f64, bool) {
    let (number, is_denormal) = if is_double {
        (f64::from_bits(bits), f64::from_bits(bits).is_subnormal())
    } else {
        let number = f32::from_bits(bits as u32);
        (number.into(), number.is_subnormal())
    };
    let is_flushed = is_denormal && fpcr & FLUSHES != 0;
    let number = if is_flushed {
        0_f64.copysign(number)
    } else {
        number
    };
    (number, is_flushed)
}

#[test]
fn numbers_become_the_integers_that_arm_says() -> Result<(), Box<dyn Error>> {
    all_become_integers(Features::default())?;
    all_become_integers(features())
}

fn all_become_integers(features: Features) -> Result<(), Box<dyn Error>> {
    let mut runs = Runs::new(features)?;
    for is_double in [false, true] {
        let form = 0x1e20_0000 | u32::from(is_double) << 22;
        let mut all = Vec::new();
        for (wide, unsigned) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            let bits = 32 << wide;
            for how in 0..5 {
                let (rmode, opcode) = if how == 4 { (0, 4) } else { (how, 0) };
                let word = form | wide << 31 | rmode << 19 | (opcode | unsigned) << 16;
                all.push((word, how, unsigned == 0, bits, 0));
            }
            for behind in [1, 9, 31, 32, 63, 64] {
                if behind <= bits {
                    let form = form & !(1 << 21) | 3 << 19 | (64 - behind) << 10;
                    let word = form | wide << 31 | unsigned << 16;
                    all.push((word, 3, unsigned == 0, bits, behind));
                }
            }
        }
        for bits in numbers(is_double) {
            for fpcr in [0, FLUSHES, ONE_NAN] {
                let (number, is_flushed) = read(bits, is_double, fpcr);
                for &(word, how, signed, width, behind) in &all {
                    let number = number * 2_f64.powi(behind.cast_signed());
                    let (integer, told) = converted(number, how, signed, width);
                    let told = told | if is_flushed { DENORMAL } else { 0 };
                    runs.hold(word, bits, fpcr, (Some(integer), None, told));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn numbers_are_rounded_to_the_integers_that_arm_says() -> Result<(), Box<dyn Error>> {
    all_are_rounded(Features::default())?;
    all_are_rounded(features())
}

fn all_are_rounded(features: Features) -> Result<(), Box<dyn Error>> {
    let mut runs = Runs::new(features)?;
    for is_double in [false, true] {
        let form = 0x1e20_4000 | u32::from(is_double) << 22;
        let back = |number: f64| {
            if is_double {
                number.to_bits()
            } else {
                (number as f32).to_bits().into()
            }
        };
        for bits in numbers(is_double) {
            for mode in 0..4 {
                for fpcr in [0, FLUSHES, ONE_NAN].map(|other| other | mode << 22) {
                    let (number, is_flushed) = read(bits, is_double, fpcr);
                    let flushed = if is_flushed { DENORMAL } else { 0 };
                    // FRINT32Z, FRINT32X, FRINT64Z, FRINT64X
                    for (at, width) in [(0x10, 32), (0x11, 32), (0x12, 64), (0x13, 64)] {
                        let how = if at & 1 == 0 { 3 } else { mode };
                        let (_, told) = converted(number, how, true, width);
                        let result = if told & INVALID != 0 {
                            -(2_f64.powi(width.cast_signed() - 1))
                        } else {
                            rounded(number, how)
                        };
                        let word = form | at << 15;
                        runs.hold(word, bits, fpcr, (None, Some(back(result)), told | flushed));
                    }
                    // FRINTA, which tells of nothing but a signaling NaN and what is flushed.
                    let quiet = if is_double { 1 << 51 } else { 1 << 22 };
                    let (result, told) = if !number.is_nan() {
                        (back(rounded(number, 4)), 0)
                    } else if fpcr & ONE_NAN != 0 {
                        (
                            if is_double {
                                0x7ff8_0000_0000_0000
                            } else {
                                0x7fc0_0000
                            },
                            0,
                        )
                    } else {
                        (bits | quiet, 0)
                    };
                    let is_signaling = number.is_nan() && bits & quiet == 0;
                    let told = told | flushed | if is_signaling { INVALID } else { 0 };
                    runs.hold(form | 0xc << 15, bits, fpcr, (None, Some(result), told));
                }
            }
        }
    }
    Ok(())
}
