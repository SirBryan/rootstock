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
//!
//! The large blocks have no end: they are not recorded, and only have to do what their instructions do one at
//! a time. `BLOCKS_LARGE=5000 BLOCKS_FIRST=3` takes the fourth 5000 of each kind.
#![cfg(target_arch = "x86_64")]

use std::env;
use std::error::Error;
use std::sync::LazyLock;

use a64_tests::block::{EDGES, Kind, LARGE, Maker};
use a64_tests::case::Case;
use a64_tests::compare::{compare_blocks, compare_disturbed, compare_program};
use a64_tests::table::Table;
use run_user::{Tester, features};
use state::{Features, Plan};
use xlate::Translator;

/// How the blocks are run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum By {
    /// As they are.
    Themselves,
    /// With an interrupt after each of their host instructions in turn, and with many in one run.
    Interrupts,
    /// With each access to memory faulting once, and once for each page it touches.
    Faults,
    /// With each access to memory done by the runtime.
    Hand,
}

/// Blocks that were wrong once when they were interrupted: they always run.
const ONCE_WRONG: [(Kind, u32); 3] = [
    // A CCMP and the branch behind it, which goes to other registers.
    (Kind::Integer, 3489),
    // An instruction that has halves in a `ymm`, behind flags that nobody reads.
    (Kind::Vector, 3835),
    // Flags from CCMP's constant, brought to the branch behind it in a unit that begins with the CCMP.
    (Kind::Memory, 12731),
];

fn number(name: &str) -> Result<Option<u32>, Box<dyn Error>> {
    let value = env::var(name).ok();
    Ok(value.map(|value| value.parse()).transpose()?)
}

/// Compares one block in `every`, or in as many as the environment's `BLOCKS_EVERY` says. At least one
/// in `known` must be known; one with an instruction that is not translated is not.
fn hold(kind: Kind, by: By, every: u32, known: usize) -> Result<(), Box<dyn Error>> {
    let first = number("BLOCKS_FIRST")?.unwrap_or(0);
    let all = number("BLOCKS_EVERY")?;
    compare(kind, by, known, |_, turn, turns| {
        let (first, step) = all.map_or((turn * every, turns * every), |every| (first, every));
        let known_ones = ONCE_WRONG.iter().filter(|(of, _)| *of == kind);
        let numbers = (first..kind.blocks()).step_by(step as usize);
        numbers
            .chain(known_ones.map(|(_, number)| *number))
            .collect()
    })
}

/// Compares so many blocks from [`LARGE`] or [`EDGES`] on, or as many as the environment's `BLOCKS_LARGE` says.
fn hold_large(kind: Kind, by: By, count: u32, first: u32) -> Result<(), Box<dyn Error>> {
    let count = number("BLOCKS_LARGE")?.unwrap_or(count);
    let first = first + number("BLOCKS_FIRST")?.unwrap_or(0) * count;
    compare(kind, by, 1000, |maker, _, _| {
        // Each place in a long one takes as long as all that comes before it.
        let short = |number: &u32| maker.block(kind, *number).words.len() < 64;
        let numbers = first..first + count;
        numbers
            .filter(|number| by != By::Interrupts || short(number))
            .collect()
    })
}

/// Compares the blocks with these numbers. `numbers` gets which plan it is for, and of how many.
fn compare(
    kind: Kind,
    by: By,
    known: usize,
    numbers: impl Fn(&Maker, u32, u32) -> Vec<u32>,
) -> Result<(), Box<dyn Error>> {
    static TABLE: LazyLock<Table> = LazyLock::new(Table::new);
    let maker = Maker::new(&TABLE);
    // What every CPU has, and all that this one has: other registers, and other code. Both for either guest. They
    // take turns.
    let plans = [Features::default(), features()]
        .map(|features| [Plan::new(features), Plan::for_macos(features)]);
    let plans = plans.as_flattened();
    let turns = plans.len() as u32;
    for (turn, plan) in (0..).zip(plans) {
        let translator = Translator::new(plan.clone());
        let mut tester = match by {
            By::Hand => Tester::by_hand(translator, plan.clone()),
            _ => Tester::new(translator, plan.clone()),
        }?;
        let numbers = numbers(&maker, turn, turns).into_iter();
        let score = match by {
            By::Themselves | By::Hand => compare_blocks(&mut tester, &maker, kind, numbers),
            _ => compare_disturbed(&mut tester, &maker, kind, numbers, by == By::Faults),
        };
        let score = score?;
        println!(
            "{kind:?} by {by:?}, plan {}, {:?}: {} blocks, {} unknown, {} wrong",
            plan.id, plan.features, score.blocks, score.unknown, score.wrong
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

macro_rules! hold_large {
    ($($name:ident: $first:ident $kind:ident $by:ident $count:literal;)*) => {
        $(#[test]
        fn $name() -> Result<(), Box<dyn Error>> {
            hold_large(Kind::$kind, By::$by, $count, $first)
        }
        )*
    };
}

hold_large! {
    large_integer_blocks: LARGE Integer Themselves 100;
    large_memory_blocks: LARGE Memory Themselves 100;
    large_vector_memory_blocks: LARGE VectorMemory Themselves 100;
    large_atomic_blocks: LARGE Atomic Themselves 100;
    large_float_blocks: LARGE Float Themselves 100;
    large_vector_blocks: LARGE Vector Themselves 100;
    large_memory_blocks_that_fault: LARGE Memory Faults 30;
    large_vector_blocks_that_fault: LARGE Vector Faults 30;
    large_integer_blocks_interrupted: LARGE Integer Interrupts 40;
    large_memory_blocks_interrupted: LARGE Memory Interrupts 40;
    large_vector_blocks_interrupted: LARGE Vector Interrupts 40;
    memory_blocks_at_edges_that_fault: EDGES Memory Faults 500;
    vector_memory_blocks_at_edges_that_fault: EDGES VectorMemory Faults 500;
    atomic_blocks_at_edges_that_fault: EDGES Atomic Faults 500;
    float_blocks_at_edges_that_fault: EDGES Float Faults 500;
    vector_blocks_at_edges_that_fault: EDGES Vector Faults 500;
    memory_blocks_at_edges_interrupted: EDGES Memory Interrupts 40;
    vector_memory_blocks_at_edges_interrupted: EDGES VectorMemory Interrupts 40;
    vector_blocks_at_edges_interrupted: EDGES Vector Interrupts 20;
    memory_blocks_at_edges_by_hand: EDGES Memory Hand 100;
    vector_memory_blocks_at_edges_by_hand: EDGES VectorMemory Hand 100;
}

/// How often each encoding is tried.
const TRIES: u32 = 12;

#[test]
fn an_access_alone_can_fault_and_be_interrupted_anywhere() -> Result<(), Box<dyn Error>> {
    let tries = number("BLOCKS_LARGE")?.unwrap_or(TRIES);
    let first = number("BLOCKS_FIRST")?.unwrap_or(0) * tries;
    let table = Table::new();
    let mut wrong = 0;
    for plan in [Plan::new(Features::default()), Plan::for_macos(features())] {
        let id = plan.id;
        let mut tester = Tester::new(Translator::new(plan.clone()), plan)?;
        let mut cases = 0;
        for leaf in table.leaves.iter().filter(|leaf| leaf.decoded()) {
            let numbers = first..first + tries;
            for case in numbers.filter_map(|number| Case::over_an_edge(leaf, number)) {
                cases += 1;
                if let Some(what) = compare_program(&mut tester, &case) {
                    println!("{}, plan {id}: {what}", leaf.name);
                    wrong += 1;
                    break;
                }
            }
        }
        println!("plan {id}: {cases} cases");
        assert!(cases > 300 * tries as usize, "too few accesses");
    }
    assert_eq!(wrong, 0, "see above");
    Ok(())
}
