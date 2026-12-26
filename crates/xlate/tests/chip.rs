//! Every instruction against what a real ARM chip did with it.
#![cfg(target_arch = "x86_64")]

use std::arch::x86_64::{__cpuid_count, _xgetbv};
use std::io;

use a64_tests::answers::{Group, recording};
use a64_tests::compare::{Score, compare};
use a64_tests::table::Table;
use a64_tests::{Machine, Outcome, State, Window};
use run_user::{Error, Tester};
use state::{Features, Plan};
use unit::{Ctx, Unit};
use xlate::{Request, Translator, translate};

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
        Group::Vector => 3319,
    }
}

/// A machine that runs each case again and again, interrupted after one more host instruction each time.
/// An interruption loses what [`runtime::Frame`] has no room for.
struct Interrupted(Tester<Translator>, usize);

/// One case in this many is interrupted, as it takes far longer.
const INTERRUPTED: usize = 8;

impl Machine for Interrupted {
    fn run(&mut self, words: &[u32], state: &mut State, memory: &mut Window<'_>) -> Outcome {
        let (from, bytes) = (*state, *memory.bytes);
        let expected = self.0.run(words, state, memory);
        self.1 += 1;
        if !self.1.is_multiple_of(INTERRUPTED) {
            return expected;
        }
        let (to, written) = (*state, *memory.bytes);
        for instructions in 1.. {
            (*state, *memory.bytes) = (from, bytes);
            self.0.interrupt_after(instructions);
            let outcome = self.0.run(words, state, memory);
            // The first that ends otherwise is the one to show.
            if (outcome, *state, *memory.bytes) != (expected, to, written)
                || !self.0.was_interrupted()
            {
                return outcome;
            }
        }
        expected
    }
}

/// What this host has beyond the least.
fn features() -> Features {
    let leaf = __cpuid_count(7, 0);
    // SAFETY: every host with AVX has the instruction, and the translator asks for AVX2.
    let registers = unsafe { _xgetbv(0) };
    Features::of(leaf.ebx, leaf.ecx, registers as u32)
}

/// Translates each case for 32 vector registers too, for the assembler to object to an instruction that
/// has no form for them, and runs it with 16.
struct Wide(Tester<Translator>);

impl Machine for Wide {
    fn run(&mut self, words: &[u32], state: &mut State, memory: &mut Window<'_>) -> Outcome {
        let plan = Plan::new(Features::AVX512.with(Features::SHA).with(Features::GFNI));
        let request = Request {
            words,
            entry: 0,
            ctx: Ctx::default(),
            plan: &plan,
            limit: words.len() as u32,
        };
        translate(&request, &mut Unit::default());
        self.0.run(words, state, memory)
    }
}

/// With 16 vector registers, and what the host's features allow inside one ARM instruction.
fn tester(features: Features) -> Result<Tester<Translator>, Error> {
    let plan = Plan::new(Features::default());
    let inside = Plan {
        features,
        ..plan.clone()
    };
    Tester::new(Translator::new(inside), plan)
}

/// How a machine did, printed: whether as well as is known.
fn judge(machine: &mut dyn Machine, groups: &[Group]) -> io::Result<bool> {
    let table = Table::new();
    let mut good = true;
    for &group in groups {
        let scores = compare(machine, recording(group), &table, |_| true)?;
        let sum = |of: fn(&Score) -> usize| scores.iter().map(of).sum::<usize>();
        let (cases, unknown, wrong) = (sum(|s| s.cases), sum(|s| s.unknown), sum(|s| s.wrong));
        let encodings = scores.len();
        println!(
            "{group:?}: {encodings} encodings, {cases} cases, {unknown} unknown, {wrong} wrong"
        );
        good &= cases - unknown >= translated(group);
        for score in scores {
            let accepted = ACCEPTED.iter().find(|(name, _)| *name == score.name);
            good &= score.wrong == accepted.map_or(0, |(_, cases)| *cases);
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
    Ok(good)
}

/// One test, as a process has room for one tester.
#[test]
fn every_case_ends_as_on_the_chip_or_is_undefined() {
    let vectors = [Group::Memory, Group::Vector];
    let plain = Features::default();
    assert!(
        judge(&mut tester(plain).unwrap(), &Group::ALL).unwrap(),
        "see above"
    );
    println!("With {:?}:", features());
    let wide = |features| Wide(tester(features).unwrap());
    assert!(judge(&mut wide(features()), &vectors).unwrap(), "see above");
    println!("Interrupted after each host instruction:");
    let interrupted = |features| Interrupted(tester(features).unwrap(), 0);
    for features in [plain, features()] {
        assert!(
            judge(&mut interrupted(features), &vectors).unwrap(),
            "see above"
        );
    }
}
