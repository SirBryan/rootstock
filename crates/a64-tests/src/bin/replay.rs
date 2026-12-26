//! Holds the CPU it runs on to the recordings: a guest's, or a real one of another make.
//!
//! ```sh
//! cargo build --release -p a64-tests --bin replay --target aarch64-unknown-linux-musl
//! replay [EVERY [FIRST]]
//! ```
//!
//! It is one file that needs nothing of the system it runs on, which is Linux or macOS on ARM. In a guest it
//! tests what no test of the translator alone does: the machine's own page tables, and a system that
//! interrupts and takes pages away. Each case's window loses its rights and gets them back first, so its
//! first access finds no translation.
//!
//! One in EVERY of the forms and blocks is run, from the number FIRST on, and all other cases. It ends with
//! 0 if all was right but for what `docs/plan.md`, section 6, says.

use std::error::Error;
use std::process::ExitCode;

#[cfg(all(any(target_os = "linux", target_os = "macos"), target_arch = "aarch64"))]
fn main() -> Result<ExitCode, Box<dyn Error>> {
    use std::env;

    use a64_tests::answers::{Group, recording};
    use a64_tests::block::{Kind, Maker};
    use a64_tests::chip::Chip;
    use a64_tests::compare::{ACCEPTED, compare, compare_blocks};
    use a64_tests::forms;
    use a64_tests::table::Table;

    let mut numbers = env::args().skip(1).map(|number| number.parse::<u32>());
    let every = numbers.next().transpose()?.unwrap_or(1).max(1);
    let first = numbers.next().transpose()?.unwrap_or(0);
    let table: &'static Table = Box::leak(Box::new(Table::new()));
    let mut chip = Chip::new()?;
    chip.cold = true;
    let mut wrong = 0;
    for group in Group::ALL {
        let (mut cases, mut unknown) = (0, 0);
        for score in compare(&mut chip, recording(group), table, |_| true)? {
            (cases, unknown) = (cases + score.cases, unknown + score.unknown);
            let accepted = ACCEPTED.iter().find(|(name, _)| *name == score.name);
            if score.wrong > accepted.map_or(0, |(_, cases)| *cases) {
                wrong += score.wrong;
                let example = score.example.unwrap_or_default();
                println!("WRONG {}: {}\n{example}", score.name, score.wrong);
            }
        }
        println!("{group:?}: {cases} cases, {unknown} unknown");
        let (mut cases, mut unknown, mut nearly) = (0, 0, 0);
        for score in forms::compare(&mut chip, table, group, first, every)? {
            (cases, unknown) = (cases + score.forms, unknown + score.unknown);
            nearly += score.nearly;
            wrong += score.wrong.len();
            if let Some(example) = score.example {
                println!("WRONG {} {:?}\n{example}", score.name, score.wrong);
            }
        }
        println!("{group:?}: {cases} forms, {unknown} unknown, {nearly} nearly");
    }
    let maker = Maker::new(table);
    for kind in Kind::ALL {
        let blocks = (first..kind.blocks()).step_by(every as usize);
        let score = compare_blocks(&mut chip, &maker, kind, blocks)?;
        println!(
            "{kind:?}: {} blocks, {} unknown",
            score.blocks, score.unknown
        );
        score
            .examples
            .iter()
            .for_each(|text| println!("WRONG {text}"));
        wrong += score.wrong;
    }
    println!("replay: {wrong} wrong");
    Ok(if wrong == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(not(all(any(target_os = "linux", target_os = "macos"), target_arch = "aarch64")))]
fn main() -> Result<ExitCode, Box<dyn Error>> {
    Err("this runs on an ARM CPU only".into())
}
