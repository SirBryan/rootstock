//! Whether a machine answers as the chip did.

use std::fmt::Write as _;
use std::io::{self, Read};

use a64::decode;

use crate::answers::{Answer, Reader, run};
use crate::case::Case;
use crate::table::Table;
use crate::{Machine, Outcome};

/// How a machine did on one encoding.
#[derive(Debug)]
pub struct Score {
    /// The encoding's name.
    pub name: String,
    /// How many cases it has.
    pub cases: usize,
    /// The cases the machine calls undefined and the chip does not. They count as nothing else.
    pub unknown: usize,
    /// The cases that came out otherwise.
    pub wrong: usize,
    /// The first of them, in words.
    pub example: Option<String>,
}

/// Runs a machine on every recorded case whose encoding `wanted` picks, and returns how it did on
/// each encoding.
///
/// # Errors
/// Where the recording cannot be read, or was made with other cases.
pub fn compare(
    machine: &mut dyn Machine,
    recording: impl Read,
    table: &Table,
    wanted: impl Fn(&str) -> bool,
) -> io::Result<Vec<Score>> {
    let mut scores = Vec::new();
    for recorded in Reader::new(recording, table)? {
        let recorded = recorded?;
        if !wanted(&recorded.encoding.name) {
            continue;
        }
        let mut score = Score {
            name: recorded.encoding.name,
            cases: 0,
            unknown: 0,
            wrong: 0,
            example: None,
        };
        for (case, chip) in recorded.cases.iter().zip(&recorded.encoding.answers) {
            score.cases += 1;
            let answer = run(machine, case);
            if answer.outcome == Outcome::Undefined && chip.outcome != Outcome::Undefined {
                score.unknown += 1;
            } else if answer != *chip {
                score.wrong += 1;
                score
                    .example
                    .get_or_insert_with(|| explain(case, chip, &answer));
            }
        }
        scores.push(score);
    }
    Ok(scores)
}

/// A case whose answers differ: the instruction, what it read, and what each side made of it.
#[must_use]
pub fn explain(case: &Case, chip: &Answer, other: &Answer) -> String {
    let mut text = String::new();
    // Writing to a string does not fail.
    let _ = describe(&mut text, case, chip, other);
    text
}

fn describe(text: &mut String, case: &Case, chip: &Answer, other: &Answer) -> std::fmt::Result {
    let mut uses = a64::Mask::default();
    for &word in &case.words {
        let inst = decode(word);
        uses = uses | inst.uses();
        writeln!(text, "{word:08x} {inst}")?;
    }
    let before = &case.state;
    write!(text, "  from")?;
    for n in (0..31).filter(|n| uses.x >> n & 1 != 0) {
        write!(text, " x{n}={:#x}", before.x[n])?;
    }
    if uses.x >> 31 != 0 {
        write!(text, " sp={:#x}", before.sp)?;
    }
    for n in (0..32).filter(|n| uses.v >> n & 1 != 0) {
        write!(text, " v{n}={:#034x}", before.v[n])?;
    }
    writeln!(
        text,
        " nzcv={:#x} fpcr={:#x} fpsr={:#x}",
        before.nzcv >> 28,
        before.fpcr,
        before.fpsr
    )?;
    if chip.outcome != other.outcome {
        writeln!(
            text,
            "  ended: chip {:x?}, here {:x?}",
            chip.outcome, other.outcome
        )?;
    }
    let (a, b) = (&chip.state, &other.state);
    for n in (0..31).filter(|&n| a.x[n] != b.x[n]) {
        writeln!(text, "  x{n}: chip {:#x}, here {:#x}", a.x[n], b.x[n])?;
    }
    for n in (0..32).filter(|&n| a.v[n] != b.v[n]) {
        writeln!(text, "  v{n}: chip {:#034x}, here {:#034x}", a.v[n], b.v[n])?;
    }
    let rest = [
        ("sp", a.sp, b.sp),
        ("pc", a.pc, b.pc),
        ("nzcv", (a.nzcv >> 28).into(), (b.nzcv >> 28).into()),
        ("fpcr", a.fpcr.into(), b.fpcr.into()),
        ("fpsr", a.fpsr.into(), b.fpsr.into()),
    ];
    for (name, a, b) in rest.into_iter().filter(|(_, a, b)| a != b) {
        writeln!(text, "  {name}: chip {a:#x}, here {b:#x}")?;
    }
    if chip.stored != other.stored {
        writeln!(
            text,
            "  stored: chip {:x?}, here {:x?}",
            chip.stored, other.stored
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::answers::{Group, recording};
    use crate::{State, Window};

    /// Goes past the words, and does no more or calls them undefined.
    struct Idle(Outcome);

    impl Machine for Idle {
        fn run(&mut self, words: &[u32], state: &mut State, _: &mut Window<'_>) -> Outcome {
            if self.0 == Outcome::Done {
                state.pc += 4 * words.len() as u64;
            }
            self.0
        }
    }

    fn score(machine: Outcome, name: &str) -> Score {
        let (integer, table) = (recording(Group::Integer), Table::new());
        let scores = compare(&mut Idle(machine), integer, &table, |n| n == name);
        scores.unwrap().pop().unwrap()
    }

    #[test]
    fn a_machine_that_does_nothing_is_right_about_nop_alone() {
        let nop = score(Outcome::Done, "NOP_HI_hints");
        assert_eq!((nop.cases, nop.unknown, nop.wrong), (32, 0, 0));
        let mov = score(Outcome::Done, "MOVZ_64_movewide");
        assert!(mov.wrong > 24, "{mov:?}");
        assert!(mov.example.is_some_and(|text| text.contains("chip")));
    }

    #[test]
    fn what_a_machine_does_not_know_is_not_counted_as_wrong() {
        let mov = score(Outcome::Undefined, "MOVZ_64_movewide");
        assert_eq!((mov.unknown, mov.wrong), (mov.cases, 0));
    }
}
