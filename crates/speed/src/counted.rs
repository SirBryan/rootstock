//! Why whole programs take as long as they do: what the CPU counts of their own code, in ring 3, which is where a
//! program's code runs in all three places.
//!
//! A machine's kernel, the monitor and the translator are ring 0 and left out. So is everything before a program's
//! start and behind its end.

use std::fmt::Write;
use std::fs;

use crate::count::Counters;
use crate::quiet::{Middle, go_to_quiet_cores};
use crate::turns::{ended, some};
use crate::vm::{Whole, cpus_in, load};

/// What to count.
pub(crate) struct Question {
    places: &'static [usize],
    /// Of the places, each with a run for every pass.
    turns: usize,
    amd: &'static [&'static [Event]],
    intel: &'static [&'static [Event]],
}

/// How much is memory and not instructions: page walks, and code that isn't in the first cache.
pub(crate) const MEMORY: Question = Question {
    places: &[0, 1, 2],
    turns: 3,
    amd: AMD_MEMORY,
    intel: INTEL_MEMORY,
};

/// Cycles, instructions, and branches guessed wrong: one pass, so that it is quick.
pub(crate) const BRANCHES: Question = Question {
    places: &[0, 1, 2],
    turns: 3,
    amd: &[&[
        ("cycles, M", amd(0x76, 0, 0), Nothing),
        ("instr, M", amd(0xc0, 0, 0), Nothing),
        ("wrong", amd(0xc3, 0, 0), Instructions),
        ("indirect", amd(0xca, 0, 0), Instructions),
        ("returns", amd(0xc9, 0, 0), Instructions),
    ]],
    intel: &[&[
        ("cycles, M", intel(0x3c, 0, 0), Nothing),
        ("instr, M", intel(0xc0, 0, 0), Nothing),
        ("wrong", intel(0xc5, 0, 0), Instructions),
        ("indirect", intel(0xc5, 0x80, 0), Instructions),
        ("returns", intel(0xc5, 0x08, 0), Instructions),
    ]],
};

/// What becomes of the places for operations that each cycle has: an operation that counts, one of a wrong guess, none
/// because the front end had none, or none because the back end took none. And how the CPU guesses branches.
pub(crate) const SLOTS: Question = Question {
    places: &[0, 2],
    turns: 2,
    amd: AMD_SLOTS,
    intel: INTEL_SLOTS,
};

/// Something to count: its name, the number that the CPU's maker gave it, and what it is held against.
type Event = (&'static str, u64, Against);

#[derive(Clone, Copy, PartialEq)]
enum Against {
    /// Millions.
    Nothing,
    /// How many for a thousand instructions.
    Instructions,
    /// So many of the first of the pass, cycles or places, in per cent.
    First(f64),
    /// Cycles of the core that are this thread's alone or its half of those that both have: how much of the time the
    /// core's other thread ran too, in per cent. It takes its part of the places, the decoders and the op cache.
    Other,
}
use Against::{First, Instructions, Nothing, Other};

/// Places for operations in a cycle, of both makers' CPUs.
const PLACES_EACH: f64 = 6.0;

/// Few enough in each pass that the CPU counts all of them all the time. The first of each are the cycles, and the
/// second of the first the instructions.
///
/// Zen 4, by AMD's "Processor Programming Reference". It has no count of the cycles of page walks.
const AMD_MEMORY: &[&[Event]] = &[
    &[
        ("cycles, M", amd(0x76, 0, 0), Nothing),
        ("instr, M", amd(0xc0, 0, 0), Nothing),
        ("data walks", amd(0x45, 0xf0, 0), Instructions),
        ("code walks", amd(0x85, 0x0f, 0), Instructions),
    ],
    &[
        ("cycles", amd(0x76, 0, 0), Nothing),
        ("L1i misses", amd(0x18e, 0x18, 0), Instructions),
        // Cycles in which none of the 6 places for operations got one from the front end.
        ("no code", amd(0x1a0, 0x01, 6), First(1.0)),
    ],
];

/// The large cores of the 12th to 14th Core, by Intel's list of events. A walk for a load and one for a store may go on
/// in the same cycle.
const INTEL_MEMORY: &[&[Event]] = &[
    &[
        ("cycles, M", intel(0x3c, 0, 0), Nothing),
        ("instr, M", intel(0xc0, 0, 0), Nothing),
        ("load walks", intel(0x12, 0x0e, 0), Instructions),
        ("store walks", intel(0x13, 0x0e, 0), Instructions),
        ("code walks", intel(0x11, 0x0e, 0), Instructions),
    ],
    &[
        ("cycles", intel(0x3c, 0, 0), Nothing),
        ("in load w.", intel(0x12, 0x10, 1), First(1.0)),
        ("in store w.", intel(0x13, 0x10, 1), First(1.0)),
        ("in code w.", intel(0x11, 0x10, 1), First(1.0)),
    ],
    &[
        ("cycles", intel(0x3c, 0, 0), Nothing),
        ("L1i misses", intel(0x24, 0xe4, 0), Instructions),
        ("no code", intel(0x80, 0x04, 0), First(1.0)),
        ("no code tag", intel(0x83, 0x04, 0), First(1.0)),
    ],
];

/// Operations sent on are those that count and those of wrong guesses.
const AMD_SLOTS: &[&[Event]] = &[
    &[
        ("cycles, M", amd(0x76, 0, 0), Nothing),
        ("instr, M", amd(0xc0, 0, 0), Nothing),
        ("wrong, M", amd(0xc3, 0, 0), Nothing),
        ("indirect", amd(0xca, 0, 0), Nothing),
        ("returns", amd(0xc9, 0, 0), Nothing),
    ],
    &[
        ("cycles", amd(0x76, 0, 0), Nothing),
        ("ops done", amd(0xc1, 0, 0), First(1.0 / PLACES_EACH)),
        ("ops sent", amd(0xaa, 0x07, 0), First(1.0 / PLACES_EACH)),
        ("front end", amd(0x1a0, 0x01, 0), First(1.0 / PLACES_EACH)),
        ("- all six", amd(0x1a0, 0x01, 6), First(1.0)),
    ],
    &[
        ("cycles", amd(0x76, 0, 0), Nothing),
        ("back end", amd(0x1a0, 0x1e, 0), First(1.0 / PLACES_EACH)),
        ("on a load", amd(0xd6, 0xa2, 0), First(1.0)),
    ],
    &[
        ("cycles", amd(0x76, 0, 0), Nothing),
        ("op cache, M", amd(0xaa, 0x02, 0), Nothing),
        ("decoded, M", amd(0xaa, 0x01, 0), Nothing),
        // Places that the other thread had.
        ("other thr.", amd(0x1a0, 0x60, 0), First(1.0 / PLACES_EACH)),
    ],
];

const INTEL_SLOTS: &[&[Event]] = &[
    &[
        ("cycles, M", intel(0x3c, 0, 0), Nothing),
        ("instr, M", intel(0xc0, 0, 0), Nothing),
        ("wrong, M", intel(0xc5, 0, 0), Nothing),
        ("indirect", intel(0xc5, 0x80, 0), Nothing),
        ("returns", intel(0xc5, 0x08, 0), Nothing),
    ],
    &[
        ("places", intel(0xa4, 0x01, 0), Nothing),
        ("ops done", intel(0xc2, 0x02, 0), First(1.0)),
        ("wrong", intel(0xa4, 0x04, 0), First(1.0)),
        ("front end", intel(0x9c, 0x01, 0), First(1.0)),
        ("- latency", intel(0x9c, 0x01, 6), First(PLACES_EACH)),
    ],
    &[
        ("places", intel(0xa4, 0x01, 0), Nothing),
        ("back end", intel(0xa4, 0x02, 0), First(1.0)),
        ("- memory", intel(0xa4, 0x10, 0), First(1.0)),
    ],
    &[
        ("cycles", intel(0x3c, 0, 0), Nothing),
        ("all br., M", intel(0xc4, 0, 0), Nothing),
        ("indirect", intel(0xc4, 0x80, 0), Nothing),
        ("returns", intel(0xc4, 0x08, 0), Nothing),
        ("late br., M", intel(0x60, 0x01, 0), Nothing),
    ],
    &[
        ("cycles", intel(0x3c, 0, 0), Nothing),
        ("op cache, M", intel(0x79, 0x08, 0), Nothing),
        ("decoded, M", intel(0x79, 0x04, 0), Nothing),
        ("other thr.", intel(0xec, 0x02, 0), Other),
    ],
    &[
        ("cycles", intel(0x3c, 0, 0), Nothing),
        ("loads, M", intel(0xd0, 0x81, 0), Nothing),
        ("stores, M", intel(0xd0, 0x82, 0), Nothing),
        ("st.f. fail", intel(0x03, 0x82, 0), Nothing),
    ],
];

const fn intel(event: u64, unit: u64, at_least: u64) -> u64 {
    event | unit << 8 | at_least << 24
}

const fn amd(event: u64, unit: u64, at_least: u64) -> u64 {
    event & 0xff | unit << 8 | at_least << 24 | (event >> 8) << 32
}

/// Prints what the CPU counts of the programs of these names, or of all.
pub(crate) fn whole(
    question: &Question,
    file: &str,
    small: &str,
    [lines, data]: [&str; 2],
    wanted: &[&str],
) -> Result<(), String> {
    const PLACES: [&str; 3] = ["here", "KVM guest", "VM"];
    let whole = Whole::new(file, small, [lines, data], wanted)?;
    let cpu = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let passes = if cpu.contains("AuthenticAMD") {
        question.amd
    } else {
        question.intel
    };
    let mut head = format!("{:<12} {:<10}", "", "");
    for (name, ..) in shown(passes) {
        let _ = write!(head, " {name:>11}");
    }
    println!("load before: {}", load());
    println!(
        "the middle one of {} runs, of code in ring 3 alone; M is millions, and what has neither that nor per cent is for 1000 instructions",
        question.turns
    );
    println!("{head}");
    for name in &whole.names {
        let mut numbers = PLACES.map(|_| vec![Vec::new(); shown(passes).count()]);
        for _ in 0..question.turns {
            let _ = go_to_quiet_cores(cpus_in(name) as usize);
            for &place in question.places {
                let mut to = numbers[place].iter_mut();
                let mut instructions = 1.0;
                for (number, pass) in passes.iter().enumerate() {
                    let Some(counts) = count(&whole, name, place, pass)? else {
                        continue;
                    };
                    if number == 0 {
                        instructions = counts[1];
                    }
                    let skipped = usize::from(number != 0);
                    let shown = pass.iter().zip(&counts).skip(skipped);
                    for (((_, _, against), count), to) in shown.zip(&mut to) {
                        to.push(match against {
                            Nothing => count / 1e6,
                            Instructions => count * 1000.0 / instructions,
                            First(times) => count * times * 100.0 / counts[0],
                            Other => 200.0 * (1.0 - count / counts[0]),
                        });
                    }
                }
            }
        }
        for &place in question.places {
            print!("{name:<12} {:<10}", PLACES[place]);
            for ((_, _, against), numbers) in shown(passes).zip(&numbers[place]) {
                let middle = Middle::of(numbers.clone()).middle;
                let digits = if middle < 100.0 { 2 } else { 0 };
                let unit = if matches!(against, First(_) | Other) {
                    " %"
                } else {
                    ""
                };
                print!(
                    " {:>11}",
                    some(middle, |number| format!("{number:.digits$}{unit}"))
                );
            }
            println!();
        }
    }
    println!("load after:  {}", load());
    Ok(())
}

/// What the table has: the cycles of the first pass alone.
fn shown<'a>(passes: &'a [&'static [Event]]) -> impl Iterator<Item = &'static Event> + 'a {
    let passes = passes.iter().enumerate();
    passes.flat_map(|(number, pass)| pass.iter().skip(usize::from(number != 0)))
}

/// One run in one place, if there is such a place here.
fn count(
    whole: &Whole<'_>,
    name: &str,
    place: usize,
    pass: &[Event],
) -> Result<Option<Vec<f64>>, String> {
    let failed = |why| format!("{name}, place {place}: {why}");
    // Before its process or its vCPU is there, which then has them too.
    let events: Vec<u64> = pass.iter().map(|(_, number, _)| *number).collect();
    let counters = Counters::of_children(&events).map_err(|error| failed(error.to_string()))?;
    let mut before = None;
    let mut counts = None;
    let console = whole.run(name, place, |line| {
        if line.starts_with("begin ") {
            before = counters.read().ok();
        } else if line.starts_with("end ")
            && let Some(before) = &before
            && let Ok(after) = counters.read()
        {
            counts = Some(after.iter().zip(before).map(|(a, b)| a - b).collect());
        }
    });
    let Some(console) = console.map_err(failed)? else {
        return Ok(None);
    };
    ended(&console)?;
    counts
        .map(Some)
        .ok_or_else(|| failed("nobody heard it begin and end".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{MEMORY, amd, intel, shown};

    #[test]
    fn an_events_number_has_its_parts_where_the_cpu_wants_them() {
        assert_eq!(amd(0x1a0, 0x01, 6), 0x1_0600_01a0);
        assert_eq!(intel(0x12, 0x10, 1), 0x0100_1012);
        assert_eq!(shown(MEMORY.amd).count(), 6);
        assert_eq!(shown(MEMORY.intel).count(), 11);
    }
}
