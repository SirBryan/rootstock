//! A vCPU that goes from program to program, as at each system call that another one waits for. Each program runs through
//! seven runs of code, of which one is its own and the others are libraries that all share. How long a visit takes, with
//! a change of the program before it and without. And the same with more programs than a machine may keep tables for, as a
//! desktop has them.
use crate::cases::common::{END, PAGE, Program, RUN, TEXT, branch, frame_of, run_el0};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb};

const PROGRAMS: u64 = 16;
const MANY: u64 = 120;
/// Visits in a sample.
const TIMES: u64 = 32 * PROGRAMS;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    for (runs, same, other) in [
        (
            7,
            "a visit of the same program, 7 runs",
            "a visit of another program, 7 runs",
        ),
        (
            1,
            "a visit of the same program, 1 run",
            "a visit of another program, 1 run",
        ),
    ] {
        // Programs with 7 runs and those with 1 have nothing in common.
        let at = |run: u64| TEXT + (8 * runs + run) * RUN + run * PAGE;
        let words = |run| {
            if run + 1 == runs {
                END
            } else {
                branch(false, (RUN + PAGE) as i64)
            }
        };
        let frames: [u64; 7] = core::array::from_fn(|run| frame_of(0, &[words(run as u64)]));
        let programs: [Program; PROGRAMS as usize] = core::array::from_fn(|n| {
            let program = Program::new(16 * runs + n as u64 + 1);
            program.code(at(0), frame_of(0, &[words(0)]));
            for run in 1..runs {
                program.code(at(run), frames[run as usize]);
            }
            program
        });
        programs[0].go_first();
        for (name, step) in [(same, 0), (other, 1)] {
            let visits = || {
                let since = now();
                for n in 0..TIMES {
                    programs[(n * step % PROGRAMS) as usize].go();
                    run_el0(at(0), 0, 0);
                }
                now() - since
            };
            visits();
            let mut samples = Samples::begin(name);
            while !samples.is_full() {
                samples.add(visits(), TIMES);
            }
            samples.tell();
        }
    }
    many();
}

/// A round of many programs, each with a run of its own and six libraries.
fn many() {
    let at = |run: u64| TEXT + (64 + run) * RUN + run * PAGE;
    let on = branch(false, (RUN + PAGE) as i64);
    let libraries: [u64; 6] =
        core::array::from_fn(|n| frame_of(0, &[if n == 5 { END } else { on }]));
    let programs: [Program; MANY as usize] = core::array::from_fn(|n| {
        let program = Program::new(130 + n as u64);
        program.code(at(0), frame_of(0, &[on]));
        for (n, &library) in libraries.iter().enumerate() {
            program.code(at(1 + n as u64), library);
        }
        program
    });
    let round = || {
        let since = now();
        for program in &programs {
            program.go();
            run_el0(at(0), 0, 0);
        }
        now() - since
    };
    (0..4).for_each(|_| {
        round();
    });
    let mut samples = Samples::begin("a visit of one of 120 programs, 7 runs");
    (0..100).for_each(|_| samples.add(round(), MANY));
    samples.tell();
}
