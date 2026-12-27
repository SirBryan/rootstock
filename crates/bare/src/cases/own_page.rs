//! A kernel names a page of the very program that it goes back to: one that stays as it is, as after a fault that only set its
//! access flag, and one that it takes away, for the program to miss it and get it again. First without anybody else, then
//! while three other vCPUs run another program.
use crate::cases::common::{DATA, END, Line, Program, TEXT, branch, frame_of, run_el0, together};
use crate::cases::{Samples, now};
use crate::cpu::{DONE as ENDS, SVC, enter, user};
use crate::mmu::{Granule, climb, fresh, reach, settle, use_low};
use crate::psci::cpu_off;

const CPUS: u64 = 4;
/// Pages in a sample.
const TIMES: u64 = 100;

static ROOT: Line = Line::new();
static READY: Line = Line::new();
static DONE: Line = Line::new();

/// Goes round until the word at `x1` isn't 0.
const LOOP: [u32; 5] = [
    0xb940_0022, // ldr w2, [x1]
    0x3500_0062, // cbnz w2, the end
    0x9100_0400, // add x0, x0, #1
    branch(false, -12),
    END,
];

#[derive(Clone, Copy)]
enum What {
    Runs,
    Stays,
    Goes,
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let program = Program::new(1);
    let stop = fresh(1);
    program.data(DATA, stop);
    program.code(TEXT, frame_of(0, &[END]));
    let other = Program::new(2);
    other.data(DATA, stop);
    other.code(TEXT, frame_of(0, &LOOP));
    program.go_first();
    all(
        &program,
        [
            "a program runs",
            "behind a TLBI for its page",
            "it misses the page",
        ],
    );
    ROOT.set(other.root());
    together(CPUS);
    READY.wait_for(|ready| ready == CPUS - 1);
    all(
        &program,
        [
            "a program runs, another one beside it",
            "behind a TLBI for its page, another one beside it",
            "it misses the page, another one beside it",
        ],
    );
    // SAFETY: the word that the loops read, which is no compiled code's.
    unsafe { reach::<u32>(stop).write_volatile(1) };
    DONE.wait_for(|done| done == CPUS - 1);
}

fn all(program: &Program, names: [&'static str; 3]) {
    for (what, name) in [What::Runs, What::Stays, What::Goes].into_iter().zip(names) {
        round(program, what);
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            samples.add(round(program, what), TIMES);
        }
        samples.tell();
    }
}

fn round(program: &Program, what: What) -> u64 {
    let entry = program.entry(TEXT);
    // SAFETY: the entry of a page of the case's own.
    let value = unsafe { entry.read_volatile() };
    // SAFETY: as above.
    let write = |value| unsafe { entry.write_volatile(value) };
    let since = now();
    for _ in 0..TIMES {
        if !matches!(what, What::Runs) {
            write(if matches!(what, What::Goes) { 0 } else { value });
            maintain!("tlbi vale1is", program.operand(TEXT));
        }
        let mut frame = user(TEXT, 0, 0);
        enter(&mut frame);
        if matches!(what, What::Goes) {
            assert!(frame.far == TEXT, "the program had the page still");
            write(value);
            settle();
            enter(&mut frame);
        }
        assert!(
            frame.class() == SVC && frame.esr & 0xffff == ENDS,
            "the program did something else"
        );
    }
    now() - since
}

pub(crate) fn other() -> ! {
    use_low(ROOT.get());
    READY.add(1);
    run_el0(TEXT, 0, DATA);
    DONE.add(1);
    cpu_off()
}
