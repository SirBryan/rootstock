//! A message that goes from program to program, as when an application is opened: some fifty of them take part, each has code and numbers
//! of its own and uses a library of all, and each runs for a time and hands on by the kernel, which has some work for that as well. So
//! each comes back to code that ran a while ago, and what is near the CPU is others'.
//!
//! How long a turn takes, by how much a program does in it. For comparison, a program that hands on to itself. A relay of
//! more programs than a machine may keep tables for. And the programs' first turns on another vCPU, for which a machine may have
//! tables of its own to fill. The code is in [`bare::relay`], for an x86-64 kernel too.
use bare::relay::{
    Cpu, DATA, DATA_PAGES, DRIVER, KERNEL_PAGES, LIBRARY, LIBRARY_PAGES, MANY, OWN, OWN_PAGES,
    PROGRAMS, RUNS, WAYS, kernel, kernel_way, library, program,
};

use crate::cases::common::{Line, PAGE, Program, run_el0, together};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach};
use crate::psci::cpu_off;

const NAMES: [[&str; 2]; RUNS.len()] = [
    ["a turn of 320 calls", "320 calls, the same program again"],
    ["a turn of 1280 calls", "1280 calls, the same program again"],
    ["a turn of 2560 calls", "2560 calls, the same program again"],
    ["a turn of 7680 calls", "7680 calls, the same program again"],
    [
        "a turn of 25600 calls",
        "25600 calls, the same program again",
    ],
    [
        "a turn of 128000 calls",
        "128000 calls, the same program again",
    ],
];
/// Calls in all that a part makes at least, and rounds.
const EFFORT: usize = 8_000_000;
const ROUNDS: usize = 4;
/// Those that hand on to themselves, and how often each before it counts and then.
const ALONE: usize = 5;
const READY: usize = 2;

/// Where the first vCPU has the relays for the other one.
static HANDED: Line = Line::new();
static DONE: Line = Line::new();

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

pub(crate) fn other() -> ! {
    // SAFETY: the first vCPU waits with both on its stack.
    let [few, many] = unsafe { &*(HANDED.get() as *const [Relay; 2]) };
    if let Some(program) = &few.programs[0] {
        program.go_first();
    }
    few.first(
        "the first turn on another vCPU, of 2560 calls",
        2560,
        PROGRAMS,
    );
    many.first("the first turn on another vCPU, of 320 calls", 320, MANY);
    DONE.add(1);
    cpu_off()
}

/// Writes code that is for `at` and on to the memory from `frame` on.
fn put(at: u64, frame: u64) -> impl FnMut(u64, &[u8]) {
    move |to, bytes| {
        let place = frame + (to - at);
        for (n, &byte) in bytes.iter().enumerate() {
            // SAFETY: frames of the case's own, which no compiled code counts on.
            unsafe { reach::<u8>(place + n as u64).write_volatile(byte) };
        }
        for line in (place & !63..place + bytes.len() as u64).step_by(64) {
            maintain!("dc cvau", reach::<u8>(line) as u64);
        }
    }
}

struct Relay {
    programs: [Option<Program>; MANY],
    kernel: u64,
}

impl Relay {
    fn new(count: usize, asid: usize, of: &Program, kernel: u64) -> Relay {
        let programs = core::array::from_fn(|n| {
            (n < count).then(|| {
                let its = Program::new((asid + n) as u64);
                let (code, data) = (fresh(OWN_PAGES), fresh(DATA_PAGES));
                program(Cpu::Arm, asid + n, &mut put(OWN, code));
                (0..OWN_PAGES).for_each(|page| its.code(OWN + page * PAGE, code + page * PAGE));
                (0..DATA_PAGES).for_each(|page| its.data(DATA + page * PAGE, data + page * PAGE));
                // The entry of the level above comes with a page.
                its.library(LIBRARY, fresh(1));
                its.share(LIBRARY, of);
                its
            })
        });
        maintain!("ic ialluis");
        Relay { programs, kernel }
    }

    /// One turn of program `n`.
    fn turn(&self, n: usize, calls: usize) {
        let Some(program) = &self.programs[n] else {
            return;
        };
        let way = kernel_way(self.kernel, n % WAYS as usize);
        // SAFETY: the case's code there is a function that changes no register but those that any may.
        let way: extern "C" fn() = unsafe { core::mem::transmute(way as *const ()) };
        way();
        program.go();
        run_el0(DRIVER, calls as u64, 0);
    }

    fn round(&self, calls: usize) -> u64 {
        let since = now();
        let count = self.programs.iter().flatten().count();
        (0..count).for_each(|n| self.turn(n, calls));
        now() - since
    }

    fn rounds(&self, name: &'static str, calls: usize, count: usize) {
        self.round(calls);
        let mut samples = Samples::begin(name);
        for _ in 0..(EFFORT / calls / count).clamp(ROUNDS, 200) {
            samples.add(self.round(calls), count as u64);
        }
        samples.tell();
    }

    fn first(&self, name: &'static str, calls: usize, count: usize) {
        let mut samples = Samples::begin(name);
        samples.add(self.round(calls), count as u64);
        samples.tell();
    }
}

extern "C" fn main() {
    let shared = Program::new(255);
    let frames = fresh(LIBRARY_PAGES);
    library(Cpu::Arm, &mut put(LIBRARY, frames));
    (0..LIBRARY_PAGES).for_each(|page| shared.library(LIBRARY + page * PAGE, frames + page * PAGE));
    let at = reach::<u8>(fresh(KERNEL_PAGES)) as u64;
    kernel(Cpu::Arm, at, &mut |to, bytes| {
        put(at, at - reach::<u8>(0) as u64)(to, bytes);
    });
    let relay = Relay::new(PROGRAMS, 1, &shared, at);
    shared.go_first();
    relay.first("the first turn, of 2560 calls", 2560, PROGRAMS);
    for (&calls, [turn, again]) in RUNS.iter().zip(NAMES) {
        relay.rounds(turn, calls, PROGRAMS);
        let mut samples = Samples::begin(again);
        for n in 0..ALONE {
            (0..READY).for_each(|_| relay.turn(n, calls));
            samples.leave_out();
            let times = (EFFORT / 4 / calls / ALONE).clamp(4, 1000);
            let since = now();
            (0..times).for_each(|_| relay.turn(n, calls));
            samples.add(now() - since, times as u64);
        }
        samples.tell();
    }
    let many = Relay::new(MANY, 1 + PROGRAMS, &shared, at);
    many.first("the first turn, of 320 calls", 320, MANY);
    many.rounds("a turn of 320 calls, 100 programs", 320, MANY);
    many.rounds("a turn of 2560 calls, 100 programs", 2560, MANY);
    let relays = [relay, many];
    HANDED.set((&raw const relays).addr() as u64);
    together(2);
    DONE.wait_for(|done| done > 0);
}
