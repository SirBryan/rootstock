//! With the feature `work`, units count the ARM instructions that they do.
#![cfg(all(target_arch = "x86_64", feature = "work"))]

use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::Tester;
use state::{Features, Plan, Work};

/// What a program counts, with 3 in X2. The run ends at the word behind it, which is undefined: one that is come to counts,
/// whether or not it does anything.
fn work(words: &[u32]) -> Option<Work> {
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).ok()?;
    let mut memory = Box::new([0; WINDOW_BYTES]);
    let mut state = State {
        x: [1; 31],
        sp: 0,
        pc: CODE_AT,
        nzcv: 0,
        v: [0; 32],
        fpcr: 0,
        fpsr: 0,
    };
    state.x[2] = 3;
    let mut window = Window {
        at: WINDOW_AT,
        bytes: &mut memory,
    };
    assert_eq!(tester.run(words, &mut state, &mut window), Outcome::Done);
    Some(tester.work())
}

#[test]
fn only_the_side_of_a_branch_that_runs_is_counted() {
    let done = work(&[
        0xd100_0442, // sub x2, x2, #1
        0x3600_0042, // tbz x2, #0, to the last
        0x9100_0484, // add x4, x4, #1
        0xb5ff_ffa2, // cbnz x2 to the first
    ]);
    // Three rounds, and one of them doesn't leave the third instruction out.
    let (words, stretches) = (3 * 3 + 1 + 1, 3 * 2 + 1 + 1);
    assert_eq!(done, Some(Work { words, stretches }));
}

#[test]
fn a_function_and_what_it_comes_back_to_are_counted() {
    let done = work(&[
        0x9400_0003, // bl to the last
        0x9100_0484, // add x4, x4, #1
        0x1400_0002, // b behind all
        0xd65f_03c0, // ret
    ]);
    let (words, stretches) = (4 + 1, 3 + 1);
    assert_eq!(done, Some(Work { words, stretches }));
}
