//! Whole functions: ARM code that a C compiler made, run through the translator and the runtime on this
//! CPU, against the same functions in Rust.
#![cfg(target_arch = "x86_64")]

use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::Tester;
use state::{Features, Plan};

/// The functions of `native`, below, written in C and compiled for ARMv8.0 with -O2 and
/// -mgeneral-regs-only, one after the other.
const CODE: &[u32] = &[
    0xa9be_7bfd,
    0xa901_4ff4,
    0xaa00_03f3,
    0xf100_081f,
    0x9100_03fd,
    0x5400_0062,
    0xaa1f_03f4,
    0x1400_0008,
    0xaa1f_03f4,
    0xd100_0660,
    0x97ff_fff6,
    0xd100_0a73,
    0x8b14_0014,
    0xf100_067f,
    0x54ff_ff68,
    0x8b14_0260,
    0xa941_4ff4,
    0xa8c2_7bfd,
    0xd65f_03c0,
    0xb400_00e1,
    0x9ac1_0809,
    0xaa01_03e8,
    0x9b01_8121,
    0xaa08_03e0,
    0xb5ff_ff81,
    0xaa08_03e0,
    0xd65f_03c0,
    0xf100_041f,
    0x5400_0061,
    0xaa1f_03e0,
    0xd65f_03c0,
    0xaa1f_03e8,
    0x8b00_0409,
    0xd341_fc0a,
    0xf240_001f,
    0x9100_0508,
    0x9a89_0540,
    0xf100_041f,
    0x54ff_ff41,
    0xaa08_03e0,
    0xd65f_03c0,
    0xd2e8_0008,
    0xaa08_03e9,
    0xd342_fd08,
    0xeb00_013f,
    0x54ff_ffa8,
    0xaa1f_03e8,
    0xb400_0169,
    0x8b08_012a,
    0xd342_fd2c,
    0xeb0a_001f,
    0x9a89_33eb,
    0x9a8a_33ea,
    0xf100_0d3f,
    0x8b48_0568,
    0xcb0a_0000,
    0xaa0c_03e9,
    0x54ff_fee8,
    0xaa08_03e0,
    0xd65f_03c0,
    0xb400_01c1,
    0x5289_cda9,
    0xaa00_03e8,
    0xaa1f_03e0,
    0x72a8_38c9,
    0x5286_072a,
    0x1b09_2842,
    0xf100_0421,
    0x5310_5c4c,
    0x5310_7c4b,
    0x8b0c_0000,
    0x3800_150b,
    0x54ff_ff41,
    0xd65f_03c0,
    0xaa1f_03e0,
    0xd65f_03c0,
    0xb400_0581,
    0x5290_6408,
    0x5298_8329,
    0x5291_064a,
    0x5282_0c8b,
    0x5284_190c,
    0x5288_320d,
    0x1280_000e,
    0x72bd_b708,
    0x72a0_eda9,
    0x72a1_db6a,
    0x72a3_b6eb,
    0x72a7_6dcc,
    0x72ae_db8d,
    0x3840_140f,
    0xf100_0421,
    0x4a0f_01ce,
    0x1300_01cf,
    0x5302_05d0,
    0x5303_09d1,
    0x5304_0dd2,
    0x5305_11c2,
    0x0a08_01ef,
    0x0a90_7d10,
    0x0a91_7d31,
    0x4a4e_05ef,
    0x5306_15ce,
    0x0a92_7d52,
    0x0a82_7d62,
    0x4a4f_0610,
    0x0a8e_7d8e,
    0x5306_15ef,
    0x4a12_0052,
    0x4a50_1a31,
    0x5306_1610,
    0x4a12_01ce,
    0x0a8f_7daf,
    0x4a11_01ce,
    0x0a90_7d10,
    0x4a0e_01ee,
    0x4a0e_020e,
    0x54ff_fca1,
    0x2a2e_03e0,
    0xd65f_03c0,
    0xaa1f_03e0,
    0xd65f_03c0,
    0xf100_083f,
    0x5400_02eb,
    0x9100_1008,
    0x5280_0029,
    0x5280_004a,
    0x1400_0008,
    0xaa1f_03ec,
    0x9100_0529,
    0x9100_054a,
    0x9100_1108,
    0xeb01_013f,
    0xb82c_780b,
    0x5400_0180,
    0xb869_780b,
    0xaa08_03ed,
    0xaa0a_03ec,
    0xb85f_c1ae,
    0xd100_058c,
    0x6b0b_01df,
    0x54ff_fe89,
    0xf100_059f,
    0xb81f_c5ae,
    0x54ff_ff4c,
    0x17ff_ffef,
    0xd65f_03c0,
    0xcac0_cc28,
    0xdac0_0c49,
    0xb240_006a,
    0xdac0_114a,
    0xd360_7c4b,
    0x9240_5c6c,
    0x8b08_0128,
    0xd28f_82a9,
    0xd347_404d,
    0xf2af_e949,
    0xca0a_a108,
    0x1200_1c2a,
    0xf2cf_3729,
    0x5102_014a,
    0xeb01_001f,
    0xf2f3_c6e9,
    0x1aca_0c0a,
    0x9b09_7d08,
    0x9bc0_7c69,
    0xca09_0108,
    0x9270_dd89,
    0x8b8b_8d08,
    0x8b0d_0129,
    0xda89_a129,
    0xeb03_001f,
    0xca08_0128,
    0xfa42_8024,
    0xd101_3509,
    0x9a89_0108,
    0x8b2a_c100,
    0xd65f_03c0,
    0xa9ba_7bfd,
    0xf900_0bfb,
    0x9100_03fd,
    0xa902_67fa,
    0xa903_5ff8,
    0xa904_57f6,
    0xa905_4ff4,
    0xb400_03c0,
    0xd297_9bfa,
    0xaa00_03f4,
    0xaa1f_03f3,
    0xf2af_135a,
    0xd2c0_2019,
    0x5280_003b,
    0xf2c6_8ada,
    0x5280_0795,
    0xd2c0_2017,
    0xf2e0_025a,
    0xaa1a_03f6,
    0xd345_fe63,
    0xaa16_03e0,
    0xaa13_03e1,
    0xaa17_03e2,
    0x97ff_ffca,
    0xaa00_03f8,
    0xaa15_03e0,
    0x5282_4181,
    0x97ff_ff46,
    0x9100_077b,
    0xca18_0008,
    0x9100_f2b5,
    0xeb14_037f,
    0x8b13_0113,
    0x8b19_02f7,
    0x8b1a_02d6,
    0x54ff_fe09,
    0x1400_0002,
    0xaa1f_03f3,
    0xaa13_03e0,
    0xa945_4ff4,
    0xa944_57f6,
    0xf940_0bfb,
    0xa943_5ff8,
    0xa942_67fa,
    0xa8c6_7bfd,
    0xd65f_03c0,
];
const FIB: u64 = 0x0;
const GCD: u64 = 0x4c;
const COLLATZ: u64 = 0x6c;
const ISQRT: u64 = 0xa4;
const FILL: u64 = 0xf0;
const CRC: u64 = 0x130;
const SORT: u64 = 0x1e8;
const MIX: u64 = 0x24c;
const CHAIN: u64 = 0x2c8;

mod native {
    pub(super) fn fib(n: u64) -> u64 {
        if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
    }
    pub(super) fn gcd(mut a: u64, mut b: u64) -> u64 {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    }
    pub(super) fn collatz(mut n: u64) -> u64 {
        let mut steps = 0;
        while n != 1 {
            n = if n & 1 != 0 {
                n.wrapping_mul(3).wrapping_add(1)
            } else {
                n >> 1
            };
            steps += 1;
        }
        steps
    }
    pub(super) fn fill(to: &mut [u8], mut seed: u32) -> u64 {
        for byte in to.iter_mut() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            *byte = (seed >> 16) as u8;
        }
        to.iter().copied().map(u64::from).sum()
    }
    pub(super) fn crc(bytes: &[u8]) -> u64 {
        let mut crc = u32::MAX;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = crc >> 1 ^ 0xedb8_8320 & (crc & 1).wrapping_neg();
            }
        }
        u64::from(!crc)
    }
    pub(super) fn mix(a: u64, b: u64, c: u64, d: u64) -> u64 {
        let mut r = a.rotate_left(13) ^ b;
        r = r.wrapping_add(c.swap_bytes());
        r ^= u64::from((d | 1).leading_zeros()) << 40;
        r = r.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        r ^= ((u128::from(a) * u128::from(d)) >> 64) as u64;
        r = r.wrapping_add((i64::from(c as i32) >> 3) as u64);
        r ^= (d & 0xff_00ff) + (c >> 7 & 0x3ff);
        if (a as i64) < b as i64 {
            r = !r;
        }
        if a > d && b != c {
            r = r.wrapping_sub(77);
        }
        // ARM gives 0 for a divisor of 0; in C the compiler may count on there being none.
        let by = (b & 0xff) as i32 - 128;
        let quotient = if by == 0 {
            0
        } else {
            (a as i32).wrapping_div(by)
        };
        r.wrapping_add(i64::from(quotient) as u64)
    }
    pub(super) fn chain(n: u64) -> u64 {
        (1..=n).fold(0u64, |s, i| {
            let a = i.wrapping_mul(0x0012_3456_789a_bcdf);
            s.wrapping_add(mix(a, s, i << 40, s >> 5) ^ gcd(i * 60, 4620))
        })
    }
}

/// Where the functions come back to: outside the code, so the run ends there.
const BACK: u64 = CODE_AT + 0x10_0000;

struct Arm {
    tester: Tester<Translator>,
    memory: Box<[u8; WINDOW_BYTES]>,
}

impl Arm {
    /// Calls a function as a C program does, and checks what every function has to keep.
    fn call(&mut self, function: u64, arguments: &[u64]) -> u64 {
        let mut before = State {
            x: std::array::from_fn(|i| 0x1111_1111_1111_1111 * (i as u64 % 15 + 1)),
            sp: WINDOW_AT + WINDOW_BYTES as u64,
            pc: CODE_AT,
            nzcv: 0,
            v: [0; 32],
            fpcr: 0,
            fpsr: 0,
        };
        before.x[..arguments.len()].copy_from_slice(arguments);
        before.x[30] = BACK;
        // The words start at `pc`, so a branch goes to the function first.
        let words: Vec<u32> = std::iter::once(0x1400_0001 + (function / 4) as u32)
            .chain(CODE.iter().copied())
            .collect();
        let mut after = before;
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut self.memory,
        };
        let outcome = self.tester.run(&words, &mut after, &mut window);
        assert_eq!(
            (outcome, after.pc),
            (Outcome::Done, BACK),
            "{function:#x}{arguments:x?}"
        );
        assert_eq!(after.sp, before.sp);
        assert_eq!(
            after.x[19..30],
            before.x[19..30],
            "registers that calls keep"
        );
        after.x[0]
    }
}

/// One test, as a process has room for one tester.
#[test]
fn compiled_functions_give_what_they_give_natively() {
    let plan = Plan::new(Features::default());
    let mut arm = Arm {
        tester: Tester::new(Translator::new(plan.clone()), plan).unwrap(),
        memory: Box::new([0; WINDOW_BYTES]),
    };
    for n in [0, 1, 2, 3, 10, 20] {
        assert_eq!(arm.call(FIB, &[n]), native::fib(n), "fib({n})");
    }
    for (a, b) in [(1071, 462), (0, 5), (5, 0), (u64::MAX, 2), (1 << 63, 6)] {
        assert_eq!(arm.call(GCD, &[a, b]), native::gcd(a, b), "gcd({a}, {b})");
    }
    for n in [1, 2, 27, 97, 871, 6171] {
        assert_eq!(arm.call(COLLATZ, &[n]), native::collatz(n), "collatz({n})");
    }
    for n in [0, 1, 2, 99, 100, 1 << 40, u64::MAX] {
        assert_eq!(arm.call(ISQRT, &[n]), n.isqrt(), "isqrt({n})");
    }
    for size in [0, 1, 7, 1000] {
        let mut expected = vec![0; size];
        let sum = native::fill(&mut expected, 42);
        let bytes = [WINDOW_AT, size as u64, 42];
        assert_eq!(arm.call(FILL, &bytes), sum);
        assert_eq!(arm.memory[..size], expected);
        assert_eq!(arm.call(CRC, &bytes[..2]), native::crc(&expected));
    }
    let mut numbers: Vec<u32> = (0..200u32).map(|i| i.wrapping_mul(0x9e37_79b9)).collect();
    for (to, number) in arm.memory.as_chunks_mut::<4>().0.iter_mut().zip(&numbers) {
        *to = number.to_le_bytes();
    }
    arm.call(SORT, &[WINDOW_AT, 200]);
    numbers.sort_unstable();
    let sorted = arm.memory[..800].as_chunks::<4>().0.iter().copied();
    assert!(sorted.eq(numbers.iter().map(|number| number.to_le_bytes())));

    let mut seed = 1u64;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..500 {
        let [a, b, c, d] = std::array::from_fn(|_| random() >> (random() % 64));
        if b & 0xff == 128 {
            continue;
        }
        assert_eq!(
            arm.call(MIX, &[a, b, c, d]),
            native::mix(a, b, c, d),
            "mix({a}, {b}, {c}, {d})"
        );
    }
    assert_eq!(arm.call(CHAIN, &[40]), native::chain(40));
}

/// A row takes one byte, and a number behind it at times, if its form is one of the most frequent ones in `image`'s table, two if it is one of the
/// others there, and five if not.
/// The rows were two thirds of all that is kept of units, and twice as large as they need be, for two days in which the translator had
/// changed and the table hadn't.
///
/// Of macOS's rows 94.6 % are in a new table. These functions are few, and do more that is rare. A table gets old by itself as the translator changes,
/// which is no fault of whoever changes it. So this fails only for one that is read wrong, or that was counted over something else.
///
/// A unit's code is another one if it counts.
#[test]
#[cfg(not(any(feature = "count", feature = "work")))]
fn most_rows_have_a_form_that_takes_one_byte() {
    use runtime::{Hints, Translate};
    use unit::{Ctx, Unit};

    let mut translator = Translator::new(Plan::for_macos(Features::default()));
    let (mut frequent, mut all) = (0, 0);
    for function in [FIB, GCD, COLLATZ, ISQRT, FILL, CRC, SORT, MIX, CHAIN] {
        let mut unit = Unit::default();
        let entry = (function / 4) as u32;
        let peek = &mut |_: i64, _: &mut [u8]| false;
        assert!(translator.translate(CODE, entry, Ctx(0), &Hints::NONE, peek, &mut unit));
        let image = image::Image::new(&unit, CODE).unwrap();
        let side = image.view().notes().side;
        frequent += side.forms().filter(|&(_, bytes)| bytes == 1).count();
        all += side.count();
    }
    let share = frequent as f64 * 100.0 / all as f64;
    println!("{frequent} of {all} rows: {share:.1} %");
    assert!(
        share > 58.0,
        "{share:.1} % of these rows are in the table, for 84.1 % when it was made: crates/cache/README.md"
    );
}
