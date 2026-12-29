//! What `soft` makes of floating-point instructions against what an ARM chip did.
extern crate std;

use a64_tests::answers::{Group, recording};
use a64_tests::compare::compare;
use a64_tests::table::Table;
use a64_tests::{Machine, Outcome, State, Window};
use state::{Cpu, Flags, to_arm};
use std::println;
use unit::FlagsAt;

use crate::soft;

/// `soft` as a machine that has no other instructions.
struct Soft;

impl Machine for Soft {
    fn run(&mut self, words: &[u32], state: &mut State, _: &mut Window<'_>) -> Outcome {
        let mut cpu = Cpu::RESET;
        cpu.x = state.x;
        cpu.v = state.v.map(|v| [v as u64, (v >> 64) as u64]);
        cpu.flags = Flags::from_arm(state.nzcv);
        cpu.fpcr = state.fpcr;
        cpu.set_fpsr(state.fpsr);
        if !words.iter().all(|&word| soft::operate(&mut cpu, 0, word)) {
            return Outcome::Undefined;
        }
        *state = State {
            x: cpu.x,
            pc: state.pc + 4 * words.len() as u64,
            nzcv: to_arm(FlagsAt::Saved, cpu.flags, 0),
            v: cpu.v.map(|[a, b]| u128::from(b) << 64 | u128::from(a)),
            fpsr: cpu.fpsr(),
            ..*state
        };
        Outcome::Done
    }
}

#[test]
fn every_floating_point_instruction_does_what_it_did_on_the_chip() {
    let table = Table::new();
    let mut wrong = false;
    for group in [Group::Float, Group::Vector] {
        let float =
            |name: &str| name.starts_with('F') || name.contains("CVTF") || name.starts_with("BF");
        for score in compare(&mut Soft, recording(group), &table, float).unwrap() {
            if let Some(example) = &score.example {
                println!(
                    "{}: {} of {}\n{example}",
                    score.name, score.wrong, score.cases
                );
                wrong = true;
            }
            if score.unknown != 0 {
                println!("{}: {} unknown", score.name, score.unknown);
            }
        }
    }
    assert!(!wrong, "see above");
}

/// Every form of every floating-point instruction, on numbers of all kinds.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn random_cases_do_what_they_do_on_this_chip() {
    use a64::{Inst, Need, decode};
    use a64_tests::chip::{Chip, has};
    use a64_tests::random::Random;
    use a64_tests::values::{float, integer};
    use a64_tests::{CODE_AT, WINDOW_AT, WINDOW_BYTES};

    // Apple's first chip for Macs has none of the instructions for BF16.
    let bf16 = has(c"hw.optional.arm.FEAT_BF16");
    let mut chip = Chip::new().unwrap();
    let table = Table::new();
    let mut random = Random(3);
    let mut window = [0; WINDOW_BYTES];
    let mut cases = 0;
    let mut failed = std::collections::BTreeMap::new();
    for leaf in table.leaves.iter().filter(|leaf| leaf.decoded()) {
        if !leaf.group.starts_with("simd_dp") {
            continue;
        }
        for _ in 0..200 {
            let word = random.word() & !(leaf.mask | leaf.loose) | leaf.value;
            let used = decode(word).uses().x | decode(word).defs().x;
            // The system keeps X18 for itself.
            if used >> 18 & 1 != 0 || table.find(word).is_none_or(|found| found.name != leaf.name) {
                continue;
            }
            let mut state = State {
                x: core::array::from_fn(|_| integer(&mut random, 64)),
                sp: 0,
                pc: CODE_AT,
                nzcv: (random.below(16) as u32) << 28,
                v: core::array::from_fn(|_| vector(&mut random)),
                fpcr: if random.below(2) == 0 {
                    0
                } else {
                    (random.below(32) as u32) << 22 | (random.below(2) as u32) << 19
                },
                fpsr: 0,
            };
            let _ = float(&mut random, a64::Size::S);
            let before = state;
            let mut memory = Window {
                at: WINDOW_AT,
                bytes: &mut window,
            };
            if Soft.run(&[word], &mut state, &mut memory) == Outcome::Undefined {
                continue;
            }
            if !bf16 && decode(word).need() == Need::Bf16 {
                continue;
            }
            cases += 1;
            let mut real = before;
            let outcome = chip.run(&[word], &mut real, &mut memory);
            // Apple's chips disagree on whether a denormal number that FPCR.FZ makes a zero was an integer.
            if let Inst::Fjcvtzs { vn, .. } = decode(word)
                && before.fpcr >> 24 & 1 != 0
                && f64::from_bits(before.v[usize::from(vn.0)] as u64).is_subnormal()
            {
                state.nzcv = real.nzcv;
            }
            if outcome != Outcome::Done || real != state {
                let entry = failed
                    .entry(leaf.name)
                    .or_insert((0, std::string::String::new()));
                entry.0 += 1;
                if entry.1.is_empty() {
                    entry.1 = std::format!(
                        "{} {:x?}",
                        decode(word),
                        (
                            outcome,
                            before.fpcr,
                            before.v,
                            before.fpsr,
                            real.fpsr,
                            state.fpsr,
                            real.v
                                .iter()
                                .zip(&state.v)
                                .filter(|(a, b)| a != b)
                                .collect::<std::vec::Vec<_>>()
                        )
                    );
                }
            }
        }
    }
    println!("{cases} cases");
    for (name, (count, example)) in &failed {
        println!("{name}: {count}\n{example}");
    }
    assert!(failed.is_empty());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn vector(random: &mut a64_tests::random::Random) -> u128 {
    use a64::Size;
    let size = [Size::H, Size::S, Size::D][random.below(3) as usize];
    (0..128 / size.bits()).fold(0, |all, lane| {
        all | u128::from(a64_tests::values::float(random, size)) << (lane * size.bits())
    })
}
