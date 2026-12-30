//! One file for each program.

mod deep;
mod hash;
mod interp;
mod json;
mod library;
mod lz;
mod matrix;
mod msort;
mod nbody;
mod objc;
mod picture;
mod quantize;
mod scanner;
mod script;
mod sha256;
mod simd;
mod sort;
mod strmem;
mod text;
mod tree;
mod wide;

use crate::Program;
use text::{text_markup, text_patterns};

macro_rules! all {
    ($($name:ident)*) => {
        &[$(Program { name: stringify!($name), run: $name::run }),*]
    };
}

pub(crate) const ALL: &[Program] = all![deep hash interp json library lz matrix msort nbody objc picture quantize scanner script sha256 simd sort strmem text text_markup text_patterns tree wide];

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;
    use std::vec::Vec;

    use super::ALL;
    use crate::room::changed;
    use crate::{Program, ROOM, Room};

    /// What is wrong with the result of `program`, if anything is.
    fn wrong(program: &Program) -> Option<String> {
        let run = |which| {
            let mut zeros = std::vec![0; ROOM / 8];
            let zeros = zeros.as_mut_array().expect("as many words as a room has");
            changed::with(which, || (program.run)(&mut Room::new(zeros)))
        };
        let (result, drawn) = run(0..0);
        let name = program.name;
        if result == 0 {
            return Some(std::format!("{name}: 0, as if it had done nothing"));
        }
        // Those that draw none have their numbers from a formula. Not every number matters: where only each hundredth does anything, or in a text
        // whose words are looked for, which has all of its second half changed at last.
        let ones = (0..=8).map(|part| drawn.saturating_sub(1) * part / 8);
        let mut some = ones
            .map(|one| one..one + 1)
            .chain(core::iter::once(drawn / 2..drawn));
        (drawn > 0 && !some.any(|which| run(which).0 != result))
            .then(|| std::format!("{name}: the same whichever of its {drawn} numbers is changed"))
    }

    /// The result is all that says whether translated code did what the CPU does. One that is turned and combined 256 times with the same number is
    /// always 0, whatever was calculated.
    #[test]
    fn a_result_depends_on_what_the_program_reads() {
        let wrong: Vec<_> = std::thread::scope(|scope| {
            let runs: Vec<_> = ALL
                .iter()
                .map(|program| scope.spawn(|| wrong(program)))
                .collect();
            runs.into_iter()
                .filter_map(|run| run.join().expect("a program that ends"))
                .collect()
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
