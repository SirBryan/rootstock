//! Every instruction against what a real ARM chip did with it.
#![cfg(target_arch = "x86_64")]

use a64_tests::answers::{Group, recording};
use a64_tests::compare::{Score, compare};
use a64_tests::table::Table;
use run_user::Tester;
use state::{Features, Plan};
use xlate::Translator;

/// What is known to end otherwise than on the chip, and in how many cases.
///
/// An ordered access that is not aligned and crosses 16 bytes gets an alignment fault there. Here it is
/// done, in order but not at once, as other ARM CPUs may do too: a test at each such access would cost
/// every program something, and none counts on the fault.
///
/// The other two are bits of FPSR that docs/plan.md names: a product rounded up to the least normal
/// number, without its underflow; and a result flushed to zero, with an inexact result too many.
const ACCEPTED: [(&str, usize); 5] = [
    ("LDLAR_LR64_ldstord", 1),
    ("LDAPURSW_64_ldapstl_unscaled", 1),
    ("STLUR_64_ldapstl_unscaled", 1),
    ("FMUL_D_floatdp2", 1),
    ("FCVT_SD_floatdp1", 1),
];

/// How many cases of a group are translated, at least. What is not is `Undefined`, and never a guess.
fn translated(group: Group) -> usize {
    match group {
        Group::Integer => 4303,
        Group::Memory => 10403,
        Group::Float => 6697,
        Group::Vector => 0,
    }
}

#[test]
fn every_case_ends_as_on_the_chip_or_is_undefined() {
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let table = Table::new();
    let mut failed = false;
    for group in Group::ALL {
        let scores = compare(&mut tester, recording(group), &table, |_| true).unwrap();
        let sum = |of: fn(&Score) -> usize| scores.iter().map(of).sum::<usize>();
        let (cases, unknown, wrong) = (sum(|s| s.cases), sum(|s| s.unknown), sum(|s| s.wrong));
        let encodings = scores.len();
        println!(
            "{group:?}: {encodings} encodings, {cases} cases, {unknown} unknown, {wrong} wrong"
        );
        failed |= cases - unknown < translated(group);
        for score in scores {
            let accepted = ACCEPTED.iter().find(|(name, _)| *name == score.name);
            failed |= score.wrong != accepted.map_or(0, |(_, cases)| *cases);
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
    assert!(!failed, "see above");
}
