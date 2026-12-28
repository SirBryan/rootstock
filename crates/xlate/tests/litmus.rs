//! The litmus tests of [`litmus`], on several vCPUs in one process.
//!
//! `LITMUS_VARIANTS` is how many ways of each to try, of which `LITMUS_FIRST`, from 0, chooses others, and
//! `LITMUS_ROUNDS` how often. Without `LITMUS_VARIANTS` it tries fewer on a machine too busy to run the vCPUs together.
#![cfg(target_arch = "x86_64")]

mod several;

use std::env::var;
use std::thread;
use std::time::{Duration, Instant};

use litmus::{BEFORE_END, Reach, Round, SHAPES, Shape, WORDS};

use several::{Machine, starting_at};

fn setting(name: &str, default: usize) -> usize {
    let value = var(name).ok().map(|value| value.parse());
    value.transpose().ok().flatten().unwrap_or(default)
}

/// What a run's memory lies in, over the end of a page.
#[repr(C, align(4096))]
struct Pages([u8; 2 * PAGE]);
const PAGE: usize = 4096;

/// Runs one variant so many times.
fn run(shape: &Shape, choice: usize, count: usize) -> Vec<Round> {
    let mut words = vec![0; WORDS * shape.vcpus()];
    for (vcpu, words) in words.as_chunks_mut().0.iter_mut().enumerate() {
        shape.code(choice, vcpu, words);
    }
    let machine = Machine::new(words);
    let mut pages = Box::new(Pages([0; 2 * PAGE]));
    let mut rounds = vec![Round::default(); count];
    let shared = ((&raw mut *pages).addr() + PAGE - BEFORE_END) as u64;
    let reach = Reach {
        shared,
        tested: shared,
        rounds: rounds.as_mut_ptr().addr() as u64,
    };
    thread::scope(|scope| {
        for number in 0..shape.vcpus() {
            let machine = &machine;
            scope.spawn(move || {
                let mut vcpu = starting_at(number * WORDS);
                let registers = shape.registers(choice, number, count as u64, reach);
                vcpu.cpu.x[..registers.len()].copy_from_slice(&registers);
                vcpu.cpu.x[30] = machine.end();
                machine.run(number, &mut vcpu, None, &|_| ());
            });
        }
    });
    rounds
}

#[test]
fn no_vcpu_finds_what_arm_forbids() {
    let variants = setting("LITMUS_VARIANTS", 8);
    // vCPUs that wait for one without a CPU take a thousand times as long, and nextest ends a test after two minutes.
    let enough = var("LITMUS_VARIANTS")
        .is_err()
        .then(|| Instant::now() + Duration::from_secs(30));
    let first = setting("LITMUS_FIRST", 0);
    let count = setting("LITMUS_ROUNDS", 1000);
    let mut wrong = 0;
    for shape in SHAPES {
        let (mut seen, mut ways) = (0, 0);
        for choice in shape.some(variants, first) {
            // One way is enough of what is forbidden; what is allowed has to be seen, or the vCPUs never met.
            let told = ways != 0 && (seen != 0 || !shape.allowed);
            if told && enough.is_some_and(|enough| Instant::now() > enough) {
                break;
            }
            let rounds = run(shape, choice, count);
            let found = rounds.iter().filter(|round| (shape.is_it)(round)).count();
            ways += 1;
            seen += found;
            if found != 0 && !shape.allowed {
                wrong += 1;
                let example = rounds.iter().find(|round| (shape.is_it)(round));
                let (names, offset) = shape.describe(choice);
                println!(
                    "{}, {names:?} at {offset}: {found} of {count} are wrong, as {:?}",
                    shape.name,
                    example.unwrap()
                );
            }
        }
        println!("{}: {ways} ways, {seen} times", shape.name);
        // Where it is allowed, an x86 CPU does it all the time; if not here, the vCPUs hardly met.
        assert!(!shape.allowed || seen != 0, "nothing passed anything");
    }
    assert_eq!(wrong, 0, "ways that went wrong");
}
