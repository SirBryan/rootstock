//! Every instruction on an arm64 host with its words replaced, against what a real Apple chip did. The
//! same is asked of the translator in `xlate`'s test of this name.
#![cfg(all(target_arch = "aarch64", target_os = "linux"))]

use a64_tests::answers::{Group, recording};
use a64_tests::compare::{Score, compare};
use a64_tests::table::Table;
use run_user::Tester;

/// What is known to end otherwise than on the chip, and in how many cases: an ordered access that is not
/// aligned and crosses 16 bytes gets an alignment fault there, and is done here, in order but not at
/// once. `xlate` has the same (docs/plan.md, section 6).
const ACCEPTED: [(&str, usize); 2] = [
    ("LDAPURSW_64_ldapstl_unscaled", 1),
    ("STLUR_64_ldapstl_unscaled", 1),
];

fn accepted(score: &Score) -> bool {
    let known = ACCEPTED.iter().find(|(name, _)| *name == score.name);
    score.wrong == known.map_or(0, |(_, cases)| *cases)
}

/// Every word of every stub gets its turn as the place where the guest is interrupted. A stub that is
/// left there and gone into again must end as the chip did, and so must one that is finished.
#[test]
#[ignore = "with the other one; both need /dev/kvm"]
fn a_stub_can_be_left_at_every_word() {
    let mut tester = Tester::new().unwrap();
    let table = Table::new();
    let mut wrong = 0;
    for index in 0.. {
        tester.stop_in_stubs(Some(index));
        for group in Group::ALL {
            let scores = compare(&mut tester, recording(group), &table, |_| true).unwrap();
            for score in scores.iter().filter(|score| !accepted(score)) {
                wrong += score.wrong;
                let example = score.example.as_deref().unwrap_or_default();
                println!(
                    "at {index}: {}: {} wrong\n{example}",
                    score.name, score.wrong
                );
            }
        }
        if !tester.has_stopped() {
            println!("no stub has a word {index}");
            assert!(index > 10, "stubs are longer than that");
            break;
        }
    }
    assert_eq!(wrong, 0, "see above");
}

#[test]
#[ignore = "it needs /dev/kvm"]
fn every_case_ends_as_on_the_chip_or_is_undefined() {
    let mut tester = Tester::new().unwrap();
    let table = Table::new();
    let mut wrong = 0;
    for group in Group::ALL {
        let scores = compare(&mut tester, recording(group), &table, |_| true).unwrap();
        let sum = |of: fn(&Score) -> usize| scores.iter().map(of).sum::<usize>();
        println!(
            "{group:?}: {} encodings, {} cases, {} unknown, {} wrong",
            scores.len(),
            sum(|s| s.cases),
            sum(|s| s.unknown),
            sum(|s| s.wrong)
        );
        wrong += scores.iter().filter(|score| !accepted(score)).count();
        for score in scores {
            if let Some(example) = &score.example {
                println!(
                    "{}: {} of {} wrong\n{example}",
                    score.name, score.wrong, score.cases
                );
            }
            if score.unknown != 0 {
                println!(
                    "{}: {} of {} unknown",
                    score.name, score.unknown, score.cases
                );
            }
        }
    }
    assert_eq!(wrong, 0, "see above");
}
