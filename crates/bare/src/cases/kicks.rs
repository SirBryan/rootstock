//! One vCPU writes a page's entry again and does the `TLBI` by address and the `DSB` that this takes, as a system does at
//! each page that a program touches first. The others run code meanwhile, which has to do with that page or hasn't. How long
//! one takes, and what it takes from each of the others.
use crate::cases::common::{
    DATA, END, Line, PAGE, Program, RET, RUN, TEXT, branch, frame_of, run_el0, together,
};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach, use_low};
use crate::psci::cpu_off;

const CPUS: u64 = 4;
/// `TLBI`s in a sample.
const TIMES: u64 = 100;

/// `TTBR0_EL1` for the others, and the address of their code.
static ROOT: Line = Line::new();
static CODE: Line = Line::new();
/// Goes up when the others are to run, and is [`OVER`] at the end.
static STEP: Line = Line::new();
const OVER: u64 = u64::MAX;
static READY: Line = Line::new();
static DONE: Line = Line::new();
/// The rounds of all others, and the ticks that these took.
static ROUNDS: Line = Line::new();
static TICKS: Line = Line::new();

/// Counts rounds until the word at `x1` isn't 0, each with a call into the next page.
const LOOP: [u32; 6] = [
    0xb940_0022, // ldr w2, [x1]
    0x3500_0082, // cbnz w2, the end
    branch(true, PAGE as i64 - 8),
    0x9100_0400, // add x0, x0, #1
    branch(false, -16),
    END,
];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let (own, elsewhere) = (Program::new(1), Program::new(2));
    let stop = fresh(1);
    let (rounds, called) = (frame_of(0, &LOOP), frame_of(0, &[RET]));
    // The pages whose entries are written.
    let (code, data) = (TEXT, DATA + PAGE);
    own.code(code, frame_of(0, &[END]));
    own.data(data, fresh(1));
    let (same, other) = (TEXT + 8 * PAGE, TEXT + 4 * RUN);
    for program in [&own, &elsewhere] {
        program.data(DATA, stop);
        for at in [same, other] {
            program.code(at, rounds);
            program.code(at + PAGE, called);
        }
    }
    own.go_first();
    together(CPUS);
    let nobody = || {
        let since = now();
        while now() - since < read!("cntfrq_el0") / 50 {}
        0
    };
    for (program, at, of_data, of_code) in [
        (
            &elsewhere,
            other,
            "a page of data, the others in another program",
            "a page of code, the others in another program",
        ),
        (
            &own,
            other,
            "a page of data, the others in another run of its program",
            "a page of code, the others in another run of its program",
        ),
        (
            &own,
            same,
            "a page of data, the others in a run of its program",
            "a page of code, the others in its run",
        ),
    ] {
        ROOT.set(program.root());
        CODE.set(at);
        for (va, name) in [(data, of_data), (code, of_code)] {
            let alone = others(stop, nobody);
            let mut samples = Samples::begin(name);
            let busy = others(stop, || {
                change(&own, va);
                let mut times = 0;
                while !samples.is_full() {
                    samples.add(change(&own, va), TIMES);
                    times += TIMES;
                }
                times + TIMES
            });
            samples.tell();
            tell_others(name, &alone, &busy);
        }
    }
    STEP.set(OVER);
}

/// Writes the entry as it is, does what makes it hold everywhere, and runs the page if it has code.
fn change(program: &Program, va: u64) -> u64 {
    let entry = program.entry(va);
    let since = now();
    for _ in 0..TIMES {
        // SAFETY: the entry of a page of the case's own.
        let value = unsafe { entry.read_volatile() };
        // SAFETY: as above.
        unsafe { entry.write_volatile(value) };
        maintain!("tlbi vale1is", program.operand(va));
        if va < DATA {
            run_el0(va, 0, 0);
        }
    }
    now() - since
}

/// What the others did while the first vCPU did something `times` times.
struct Ran {
    rounds: u64,
    ticks: u64,
    times: u64,
}

fn others(stop: u64, run: impl FnOnce() -> u64) -> Ran {
    let flag = reach::<u32>(stop);
    for line in [&READY, &DONE, &ROUNDS, &TICKS] {
        line.set(0);
    }
    // SAFETY: the word that the loops read, which is no compiled code's.
    unsafe { flag.write_volatile(0) };
    STEP.add(1);
    READY.wait_for(|ready| ready == CPUS - 1);
    let times = run();
    // SAFETY: as above.
    unsafe { flag.write_volatile(1) };
    DONE.wait_for(|done| done == CPUS - 1);
    Ran {
        rounds: ROUNDS.get(),
        ticks: TICKS.get(),
        times,
    }
}

/// How long the others took for a round, without and with, and what one time took from each of them by that. As they are both told,
/// a difference below zero says how little it means.
fn tell_others(name: &str, alone: &Ran, busy: &Ran) {
    let hz = i128::from(read!("cntfrq_el0"));
    // Tenths of a nanosecond.
    let tenths = |ticks: i128, of: i128| ticks * 10_000_000_000 / of.max(1) / hz;
    let round = |ran: &Ran| tenths(ran.ticks.into(), ran.rounds.into());
    let needed =
        i128::from(busy.rounds) * i128::from(alone.ticks) / i128::from(alone.rounds.max(1));
    let each = tenths(
        i128::from(busy.ticks) - needed,
        i128::from(busy.times * (CPUS - 1)),
    );
    for (what, tenths) in [
        ("a round of the others alone", round(alone)),
        ("a round of the others", round(busy)),
        ("what each of the others loses", each),
    ] {
        let sign = if tenths < 0 { "-" } else { "" };
        let tenths = tenths.unsigned_abs() as u64;
        say!("{name}, {what}: {sign}{}.{} ns", tenths / 10, tenths % 10);
    }
}

pub(crate) fn other() -> ! {
    let mut last = 0;
    loop {
        last = STEP.wait_for(|step| step != last);
        if last == OVER {
            cpu_off();
        }
        use_low(ROOT.get());
        READY.add(1);
        let since = now();
        ROUNDS.add(run_el0(CODE.get(), 0, DATA));
        TICKS.add(now() - since);
        DONE.add(1);
    }
}
