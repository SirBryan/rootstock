//! Short programs against what a real ARM chip did with them, undisturbed and disturbed.
//!
//! Each test takes some of the recorded blocks. With all of them it is a few minutes of work, for after a
//! change to what crosses from one instruction to the next:
//!
//! ```sh
//! BLOCKS_EVERY=1 cargo nextest run --profile long --release -p xlate --test blocks
//! ```
//!
//! `BLOCKS_EVERY=10 BLOCKS_FIRST=3` takes blocks 3, 13, 23 and so on: a tenth of the work, and ten runs
//! with other firsts do all of it.
#![cfg(target_arch = "x86_64")]

use std::env;
use std::error::Error;
use std::sync::LazyLock;

use a64_tests::block::{Kind, Maker};
use a64_tests::compare::{compare_blocks, compare_disturbed};
use a64_tests::table::Table;
use run_user::{Tester, features};
use state::{Features, Plan};
use xlate::Translator;

/// How the blocks are run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum By {
    /// As they are.
    Themselves,
    /// With an interrupt after each of their host instructions in turn.
    Interrupts,
    /// With each access to memory faulting once.
    Faults,
    /// With each access to memory done by the runtime.
    Hand,
}

/// Blocks that were wrong once when they were interrupted: they always run.
const ONCE_WRONG: [(Kind, u32); 2] = [
    // A CCMP and the branch behind it, which goes to other registers.
    (Kind::Integer, 3489),
    // An instruction that has halves in a `ymm`, behind flags that nobody reads.
    (Kind::Vector, 3835),
];

/// Compares one block in `every`, or in as many as the environment's `BLOCKS_EVERY` says. At least one
/// in `known` must be known; one with an instruction that is not translated is not.
fn hold(kind: Kind, by: By, every: u32, known: usize) -> Result<(), Box<dyn Error>> {
    static TABLE: LazyLock<Table> = LazyLock::new(Table::new);
    let maker = Maker::new(&TABLE);
    // What every CPU has, and all that this one has: other registers, and other code. They take turns.
    let plans = [Features::default(), features()];
    let turns = plans.len() as u32;
    for (turn, features) in (0..).zip(plans) {
        let plan = Plan::new(features);
        let translator = Translator::new(plan.clone());
        let mut tester = match by {
            By::Hand => Tester::by_hand(translator, plan),
            _ => Tester::new(translator, plan),
        }?;
        let (first, step) = match env::var("BLOCKS_EVERY") {
            Ok(every) => {
                let first = env::var("BLOCKS_FIRST").map_or(Ok(0), |first| first.parse());
                (first?, every.parse()?)
            }
            Err(_) => (turn * every, turns * every),
        };
        let numbers = (first..kind.blocks()).step_by(step as usize);
        let known_ones = ONCE_WRONG.iter().filter(|(of, _)| *of == kind);
        let numbers = numbers.chain(known_ones.map(|(_, number)| *number));
        let score = match by {
            By::Themselves | By::Hand => compare_blocks(&mut tester, &maker, kind, numbers),
            _ => compare_disturbed(&mut tester, &maker, kind, numbers, by == By::Faults),
        };
        let score = score?;
        println!(
            "{kind:?} by {by:?}, {features:?}: {} blocks, {} unknown, {} wrong",
            score.blocks, score.unknown, score.wrong
        );
        for example in &score.examples {
            println!("{example}");
        }
        assert_eq!(score.wrong, 0, "see above");
        let compared = score.blocks - score.unknown;
        assert!(
            compared * known >= score.blocks,
            "only {compared} are translated"
        );
    }
    Ok(())
}

macro_rules! hold {
    ($($name:ident: $kind:ident $by:ident $every:literal $known:literal;)*) => {
        $(#[test]
        fn $name() -> Result<(), Box<dyn Error>> {
            hold(Kind::$kind, By::$by, $every, $known)
        }
        )*
    };
}

hold! {
    integer_blocks: Integer Themselves 8 2;
    memory_blocks: Memory Themselves 12 2;
    vector_memory_blocks: VectorMemory Themselves 6 2;
    atomic_blocks: Atomic Themselves 2 1000;
    float_blocks: Float Themselves 5 2;
    vector_blocks: Vector Themselves 4 1000;
    integer_blocks_interrupted: Integer Interrupts 200 2;
    memory_blocks_interrupted: Memory Interrupts 300 2;
    vector_memory_blocks_interrupted: VectorMemory Interrupts 150 2;
    atomic_blocks_interrupted: Atomic Interrupts 50 1000;
    float_blocks_interrupted: Float Interrupts 120 2;
    vector_blocks_interrupted: Vector Interrupts 60 1000;
    memory_blocks_that_fault: Memory Faults 50 2;
    vector_memory_blocks_that_fault: VectorMemory Faults 25 2;
    atomic_blocks_that_fault: Atomic Faults 25 1000;
    float_blocks_that_fault: Float Faults 25 2;
    vector_blocks_that_fault: Vector Faults 25 1000;
    memory_blocks_by_hand: Memory Hand 50 2;
    vector_memory_blocks_by_hand: VectorMemory Hand 25 2;
    atomic_blocks_by_hand: Atomic Hand 25 1000;
}
