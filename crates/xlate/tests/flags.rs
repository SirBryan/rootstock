//! Flags of one instruction as another one reads them.
#![cfg(target_arch = "x86_64")]

use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::Tester;
use state::{Features, Plan};

#[test]
fn the_carry_of_a_floating_point_comparison_is_added() {
    const FCMP_D0_D1: u32 = 0x1e61_2000;
    const NOP: u32 = 0xd503_201f;
    // x2 = x3 + x4, or x3 - x4.
    const ADC: u32 = 0x9a04_0062;
    const ADCS: u32 = 0xba04_0062;
    const SBC: u32 = 0xda04_0062;
    const SBCS: u32 = 0xfa04_0062;

    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let mut memory = Box::new([0; WINDOW_BYTES]);
    let numbers = [1.0, 2.0, f64::NAN];
    for (d0, d1) in numbers.into_iter().flat_map(|a| numbers.map(|b| (a, b))) {
        // C is clear for "less" alone.
        let carry = u64::from(!matches!(
            d0.partial_cmp(&d1),
            Some(std::cmp::Ordering::Less)
        ));
        for (word, sum) in [
            (ADC, 70 + carry),
            (ADCS, 70 + carry),
            (SBC, 29 + carry),
            (SBCS, 29 + carry),
        ] {
            // The comparison takes its operands in the order that suits what comes right behind it.
            for words in [&[FCMP_D0_D1, word][..], &[FCMP_D0_D1, NOP, word]] {
                let mut state = State {
                    x: [0; 31],
                    sp: 0,
                    pc: CODE_AT,
                    nzcv: 0,
                    v: [0; 32],
                    fpcr: 0,
                    fpsr: 0,
                };
                (state.x[3], state.x[4]) = (50, 20);
                (state.v[0], state.v[1]) = (d0.to_bits().into(), d1.to_bits().into());
                let mut window = Window {
                    at: WINDOW_AT,
                    bytes: &mut memory,
                };
                let outcome = tester.run(words, &mut state, &mut window);
                assert_eq!(outcome, Outcome::Done);
                assert_eq!(state.x[2], sum, "{words:08x?} on {d0} and {d1}");
            }
        }
    }
}

/// A comparison that traps for a NaN is begun with the flags that decide whether it is done.
#[test]
fn a_comparison_that_traps_is_done_if_its_condition_holds() {
    // x2 = x3 + x4, x3 - x4 and x3 & x4, and FCMP of d2 and d3.
    const BEFORE: [u32; 4] = [0xab04_0062, 0xeb04_0062, 0xea04_0062, 0x1e63_2040];
    // fccmp and fccmpe d0, d1, #7
    const FCCMP: [u32; 2] = [0x1e61_0407, 0x1e61_0417];
    const SIGNALING: u64 = 0x7ff0_0000_0000_0001;

    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let integers = [(0, 0), (1, u64::MAX), (2, u64::MAX), (u64::MAX, 1), (1, 2)];
    let floats: [(f64, f64); 4] = [(1.0, 2.0), (2.0, 1.0), (1.0, 1.0), (f64::NAN, 1.0)];
    for (before, fccmp) in BEFORE.iter().flat_map(|a| FCCMP.map(|b| (*a, b))) {
        for (cond, at) in (0..14).flat_map(|cond| (0..20).map(move |at| (cond, at))) {
            let words = [before, fccmp | cond << 12];
            let ((x3, x4), (d2, d3)) = (integers[at % 5], floats[at % 4]);
            let mut from = State {
                x: [0; 31],
                sp: 0,
                pc: CODE_AT,
                nzcv: 0,
                v: [0; 32],
                fpcr: 0,
                fpsr: 0,
            };
            (from.x[3], from.x[4]) = (x3, x4);
            from.v[1] = SIGNALING.into();
            (from.v[2], from.v[3]) = (d2.to_bits().into(), d3.to_bits().into());
            let mut run = |words: &[u32], mut state: State| {
                let mut window = Window {
                    at: WINDOW_AT,
                    bytes: &mut Box::new([0; WINDOW_BYTES]),
                };
                let outcome = tester.run(words, &mut state, &mut window);
                assert_eq!(outcome, Outcome::Done);
                state
            };
            let alone = run(&words[..1], from);
            let alone = run(&words[1..], alone);
            assert_eq!(run(&words, from), alone, "{words:08x?} from {from:x?}");
        }
    }
}

/// Whatever condition reads the flags of an FCCMP finds what its own constant or its comparison says, though EFLAGS may have others for
/// those that nobody reads, and so does whoever a branch behind it leads to.
#[test]
fn each_condition_finds_its_flags_behind_a_conditional_comparison() {
    const FCMP_D2_D3: u32 = 0x1e63_2040;
    const FCCMP_D0_D1: u32 = 0x1e61_0400;
    // cset x2, whose field has the other condition
    const CSET_X2: u32 = 0x9a9f_07e2;
    const CMP_X3_X4: u32 = 0xeb04_007f;
    // b.eq over the next two
    const B_COND: u32 = 0x5400_0060;
    const ADD_X2_1: u32 = 0x9100_0442;
    const NOP: u32 = 0xd503_201f;
    let holds = |cond: u32, nzcv: u32| {
        let [n, z, c, v] = [8, 4, 2, 1].map(|flag| nzcv & flag != 0);
        let holds = match cond / 2 {
            0 => z,
            1 => c,
            2 => n,
            3 => v,
            4 => c && !z,
            5 => n == v,
            _ => n == v && !z,
        };
        holds != (cond % 2 != 0)
    };
    let compared = |(a, b): (f64, f64)| match a.partial_cmp(&b) {
        Some(std::cmp::Ordering::Less) => 0b1000,
        Some(std::cmp::Ordering::Equal) => 0b0110,
        Some(std::cmp::Ordering::Greater) => 0b0010,
        None => 0b0011,
    };
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let mut run = |words: &[u32], (first, second): ((f64, f64), (f64, f64))| {
        let mut state = State {
            x: [0; 31],
            sp: 0,
            pc: CODE_AT,
            nzcv: 0,
            v: [0; 32],
            fpcr: 0,
            fpsr: 0,
        };
        let numbers = [second.0, second.1, first.0, first.1];
        for (register, number) in state.v.iter_mut().zip(numbers) {
            *register = number.to_bits().into();
        }
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut Box::new([0; WINDOW_BYTES]),
        };
        let outcome = tester.run(words, &mut state, &mut window);
        assert_eq!(outcome, Outcome::Done);
        (state.x[2], state.nzcv >> 28)
    };
    let pairs = [(1.0, 2.0), (2.0, 1.0), (1.0, 1.0), (f64::NAN, 1.0)];
    for (cond, nzcv) in (0..14).flat_map(|cond| (0..16).map(move |nzcv| (cond, nzcv))) {
        for (read, at) in (0..14).flat_map(|read| (0..16).map(move |at| (read, at))) {
            let numbers = (pairs[at % 4], pairs[at / 4]);
            let flags = if holds(cond, compared(numbers.0)) {
                compared(numbers.1)
            } else {
                nzcv
            };
            let is_so = holds(read, flags);
            let compare = [FCMP_D2_D3, FCCMP_D0_D1 | cond << 12 | nzcv];
            // The last one overwrites them.
            let words = [&compare[..], &[CSET_X2 | (read ^ 1) << 12, CMP_X3_X4]].concat();
            let expected = (is_so.into(), 0b0110);
            assert_eq!(run(&words, numbers), expected, "{words:08x?} {numbers:?}");
            // Somebody may read them where the branch leads, and on the other way or not.
            for (on, its) in [(CMP_X3_X4, 0b0110), (NOP, flags)] {
                let words = [&compare[..], &[B_COND | read, ADD_X2_1, on]].concat();
                let expected = if is_so { (0, flags) } else { (1, its) };
                assert_eq!(run(&words, numbers), expected, "{words:08x?} {numbers:?}");
            }
        }
    }
}

/// A product and a sum go straight into the register of a factor if that has nothing above its number, and give what they give elsewhere.
#[test]
fn a_product_and_a_sum_are_the_same_in_the_register_of_a_factor() {
    // fmov d0, x0, which leaves zeros above, and the same for the others
    const FMOV: u32 = 0x9e67_0000;
    // fmadd, fmsub, fnmadd and fnmsub
    const FUSED: [u32; 4] = [0x1f40_0000, 0x1f40_8000, 0x1f60_0000, 0x1f60_8000];
    const NUMBERS: [u64; 9] = [
        0,
        1 << 63,
        0x3ff8_0000_0000_0000,
        0xc00c_0000_0000_0000,
        0x7ff0_0000_0000_0000,
        0xfff0_0000_0000_0000,
        0x7ff8_0000_0000_0123,
        0xfff8_0000_0000_0456,
        0x7ff0_0000_0000_0789,
    ];
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let mut run = |words: &[u32], x: [u64; 3]| {
        let mut state = State {
            x: [0; 31],
            sp: 0,
            pc: CODE_AT,
            nzcv: 0,
            v: [u128::MAX; 32],
            fpcr: 0,
            fpsr: 0,
        };
        state.x[..3].copy_from_slice(&x);
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut Box::new([0; WINDOW_BYTES]),
        };
        let outcome = tester.run(words, &mut state, &mut window);
        assert_eq!(outcome, Outcome::Done);
        (state.v, state.fpsr)
    };
    let [set_0, set_1, set_2] = [0, 1, 2].map(|at: u32| FMOV | at << 5 | at);
    for (op, at) in FUSED
        .into_iter()
        .flat_map(|op| (0..729).map(move |at| (op, at)))
    {
        let x = [at % 9, at / 9 % 9, at / 81].map(|at: usize| NUMBERS[at]);
        // d3, or the register of a factor, = d0, d1 and d2.
        let fused = |to: u32| [set_0, set_1, set_2, op | 1 << 16 | 2 << 10 | to];
        let (elsewhere, flags) = run(&fused(3), x);
        for to in [0, 1] {
            let (here, its) = run(&fused(to), x);
            let words = fused(to);
            assert_eq!(
                (here[to as usize], its),
                (elsewhere[3], flags),
                "{words:08x?} on {x:016x?}"
            );
        }
    }
}
