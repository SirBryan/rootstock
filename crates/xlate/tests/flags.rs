//! Flags of one instruction as another one reads them.
#![cfg(target_arch = "x86_64")]

use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use run_user::Tester;
use state::{Features, Plan};
use xlate::Translator;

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
