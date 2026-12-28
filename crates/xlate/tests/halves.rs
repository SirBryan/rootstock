//! Fused sums of halves against an exact model of them, which a recording of a real chip vouches for (`a64_tests::halves`), in the cases
//! where a sum is halfway between two numbers or next to it, denormal, too large, or gone.
//!
//! The recordings of `chip.rs` and `forms.rs` have some hundred cases of each encoding. Here any number of them can be asked for:
//!
//! ```sh
//! HALVES=20000000 cargo nextest run --profile long --release -p xlate --test halves
//! ```
#![cfg(target_arch = "x86_64")]

use std::env;
use std::error::Error;

use a64_tests::halves::Case;
use a64_tests::{Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::{Tester, features};
use state::{Features, Plan};

/// How many cases a test takes of its own.
fn count(usual: u32) -> Result<u32, Box<dyn Error>> {
    Ok(match env::var("HALVES") {
        Ok(count) => count.parse()?,
        Err(_) => usual,
    })
}

/// What every CPU has, and all that this one has.
fn plans() -> [Plan; 2] {
    [Features::default(), features()].map(Plan::for_macos)
}

/// One at a time: each maps the same window.
fn tester(plan: Plan) -> Result<Tester<Translator>, Box<dyn Error>> {
    Ok(Tester::new(Translator::new(plan.clone()), plan)?)
}

/// Runs words that touch no memory.
fn run(tester: &mut Tester<Translator>, words: &[u32], from: &State) -> (Outcome, State) {
    let mut state = *from;
    let mut memory = Window {
        at: WINDOW_AT,
        bytes: &mut [0; WINDOW_BYTES],
    };
    let outcome = tester.run(words, &mut state, &mut memory);
    (outcome, state)
}

/// UFC may be missing where a sum is rounded up to the least normal half: docs/plan.md.
const UFC: u32 = 1 << 3;

/// One after the other, by each way that a CPU's features give, and by those where the runtime does the hard ones.
#[test]
fn sums_of_halves_are_exact_and_rounded_once() -> Result<(), Box<dyn Error>> {
    for plan in plans() {
        let mut tester = tester(plan)?;
        let (mut wrong, mut nearly) = (0, 0);
        for number in 0..count(60_000)? {
            let case = Case::new(number);
            let (outcome, state) = run(&mut tester, &[case.word], &case.state);
            let right = case.answer();
            if (outcome, state) == (Outcome::Done, right) {
                continue;
            }
            let without = State {
                fpsr: state.fpsr | UFC,
                ..state
            };
            if (outcome, without) == (Outcome::Done, right) {
                nearly += 1;
                continue;
            }
            wrong += 1;
            if wrong <= 10 {
                println!("{number}, {outcome:?}: {}", case.tell(&state));
            }
        }
        println!("{wrong} wrong, {nearly} without UFC");
        assert_eq!(wrong, 0, "see above");
    }
    Ok(())
}

/// Several in one unit, which share what they have of the host's registers, and one's sum is often the next one's factor.
#[test]
fn sums_of_halves_in_one_unit_are_those_of_each_alone() -> Result<(), Box<dyn Error>> {
    const TOGETHER: u32 = 6;
    for plan in plans() {
        let mut tester = tester(plan)?;
        for number in 0..count(120_000)? / TOGETHER {
            let cases: Vec<Case> = (0..TOGETHER)
                .map(|i| Case::new((1 << 31) | (number * TOGETHER + i)))
                .collect();
            let first = cases[0].state;
            let mut right = first;
            for case in &cases {
                right = case.behind(&right);
            }
            let words: Vec<u32> = cases.iter().map(|case| case.word).collect();
            let (outcome, state) = run(&mut tester, &words, &first);
            let state = State {
                fpsr: state.fpsr | right.fpsr & UFC,
                ..state
            };
            let listing = || -> String {
                let lines = words
                    .iter()
                    .map(|&word| format!("\n{word:08x} {}", a64::decode(word)));
                lines.collect()
            };
            assert_eq!(
                (outcome, state),
                (Outcome::Done, right),
                "{number}: from {first:x?}{}",
                listing()
            );
        }
    }
    Ok(())
}

/// An interrupt may come at any host instruction, and what the code has in registers that no frame saves is lost.
#[test]
fn sums_of_halves_can_be_interrupted_anywhere() -> Result<(), Box<dyn Error>> {
    for plan in plans() {
        let mut tester = tester(plan)?;
        for number in 0..count(3_000)? {
            let case = Case::new((1 << 30) | number);
            let expected = run(&mut tester, &[case.word], &case.state);
            for instructions in 1.. {
                tester.interrupt_after(instructions);
                let interrupted = run(&mut tester, &[case.word], &case.state);
                assert_eq!(
                    interrupted,
                    expected,
                    "{number} after {instructions}: {}",
                    case.tell(&interrupted.1)
                );
                if !tester.was_interrupted() {
                    break;
                }
            }
        }
    }
    Ok(())
}
