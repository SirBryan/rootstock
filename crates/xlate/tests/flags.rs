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
