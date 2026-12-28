//! Work that one vCPU has for others that sleep, as an operating system's idle threads get it.
//!
//! **A message by an interrupt**: what was stored before an SGI, with a DSB of stores between the two, is there for the
//! handler's first load.
//!
//! **To sleep or to be told**: whoever has nothing to do says so, looks for work once more, and sleeps. Whoever has work
//! stores it, looks whether the other one sleeps, and sends an interrupt only then. Each stores one word and then loads the
//! other's, so if a load passes the store before it on both sides, the work waits until something else ends the sleep.
//!
//! For that the two have to do it within a store's way out of the CPU, so they need CPUs of their own at that moment: two of the
//! host's, however many vCPUs there are. It counts the rounds in which they met, and where these are too few it says that this
//! was not tried.
//!
//! **Choices.** Nothing else ends it here, and no duration is told, as a machine may be late, but none may be later than 3
//! seconds. Each part ends by the clock at the latest: a host that has fewer CPUs for the vCPUs than it says takes a thousand
//! times as long for a round.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{
    AtomicU64,
    Ordering::{Relaxed, SeqCst},
};

use crate::cpu::{Frame, hook};
use crate::gic::{self, NONE, acknowledge, end, send};
use crate::mmu::{Granule, climb};
use crate::programs::{EFFORT, now};
use crate::start::number;

const CPUS: usize = bare::RACERS;
/// How often each part goes, and for how many seconds at most.
const ROUNDS: u64 = 5_000;
const SECONDS: u64 = 2;
const LOST: u64 = 3;
/// Two that begin within so many turns of the counter meet, and of 5,000 rounds so many are to be such. A machine whose DSB of
/// stores did nothing lost one after less than 100 rounds.
const NEAR: u64 = 5;
const ENOUGH: usize = 500;
const SGI: u64 = 5;

/// A number on cache lines of its own.
#[repr(align(128))]
struct Line(AtomicU64);
impl Line {
    const fn new() -> Line {
        Line(AtomicU64::new(0))
    }
}
type Lines = [Line; CPUS];

/// The number of the last work for each vCPU, whether it says that it sleeps, and the number that it has done.
static WORK: Lines = [const { Line::new() }; CPUS];
static SLEEPS: Lines = [const { Line::new() }; CPUS];
static DONE: Lines = [const { Line::new() }; CPUS];
/// When it said that it sleeps, first of all after its last work.
static SAID: Lines = [const { Line::new() }; CPUS];
/// The work that its handler has found.
static FOUND: Lines = [const { Line::new() }; CPUS];
static READY: Line = Line::new();
/// How they do it: a place in [`Order::ALL`] and one more, or 0 where the handler alone looks at the work.
static BY: Line = Line::new();

/// What has a store come before a load.
#[derive(Clone, Copy)]
enum Order {
    Dmb,
    ReleaseAcquire,
    DsbOfStores,
}

impl Order {
    const ALL: [(Order, &str); 3] = [
        (Order::Dmb, "dmb ish"),
        (Order::ReleaseAcquire, "stlr, ldar"),
        (Order::DsbOfStores, "dsb ishst"),
    ];

    /// Stores the one, and then loads the other.
    fn swap(self, Line(to): &Line, value: u64, Line(from): &Line) -> u64 {
        match self {
            Order::ReleaseAcquire => {
                to.store(value, SeqCst);
                return from.load(SeqCst);
            }
            Order::Dmb => {
                to.store(value, Relaxed);
                // SAFETY: only orders accesses, as below.
                unsafe { asm!("dmb ish") };
            }
            Order::DsbOfStores => {
                to.store(value, Relaxed);
                // SAFETY: as above.
                unsafe { asm!("dsb ishst") };
            }
        }
        from.load(Relaxed)
    }
}

/// Sends the interrupt to those of `cpus`, behind all stores.
fn tell(cpus: u64) {
    // SAFETY: only waits for the stores. `gic::send` has a DSB of its own, for loads as well.
    unsafe {
        asm!("dsb ishst", "msr s3_0_c12_c11_5, {}", "isb", in(reg) SGI << 24 | cpus);
    }
}

pub(crate) fn run() -> ! {
    // Without tables all memory is a device's, which has another order and no atomics.
    climb(Granule::K16, main)
}

extern "C" fn main() {
    gic::start();
    gic::join();
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    while READY.0.load(SeqCst) != CPUS as u64 - 1 {
        spin_loop();
    }
    let mut last = 0;
    let others = (1 << CPUS) - 2;
    let mut old = 0;
    for _ in rounds() {
        last += 1;
        for work in &WORK[1..] {
            work.0.store(last, Relaxed);
        }
        tell(others);
        wait(&DONE[1..], last);
        old += FOUND[1..]
            .iter()
            .filter(|found| found.0.load(SeqCst) != last)
            .count();
    }
    say!("stored before an interrupt: {old} not there for its handler");
    say!("# {last} rounds");
    let mut random = now() | 1;
    for (by, (order, name)) in (1..).zip(Order::ALL) {
        BY.0.store(by, SeqCst);
        // They wait for an interrupt still.
        send(SGI, others);
        let (first, mut met) = (last, 0);
        for _ in rounds() {
            last += 1;
            // Some rounds with each: what may be missed is the end of its last work, on its way to sleep.
            let cpu = 1 + last as usize / 16 % (CPUS - 1);
            pause(&mut random);
            let at = now();
            if order.swap(&WORK[cpu], last, &SLEEPS[cpu]) != 0 {
                tell(1 << cpu);
            }
            wait(&DONE[cpu..=cpu], last);
            met += usize::from(SAID[cpu].0.load(Relaxed).abs_diff(at) <= NEAR);
        }
        if met < ENOUGH {
            say!("{name}: not tried");
        } else {
            say!("{name}: nobody slept on");
        }
        say!("# {} rounds, in {met} of which the two met", last - first);
    }
}

/// The rounds of a part.
fn rounds() -> impl Iterator<Item = u64> {
    let effort = EFFORT.load(SeqCst);
    let end = now() + SECONDS * effort * read!("cntfrq_el0");
    // Not in each round: where reading the clock is slow, whoever has the work would come too late to meet anybody.
    (0..ROUNDS * effort).take_while(move |round| round % 16 != 0 || now() < end)
}

/// Up to some hundred cycles.
fn pause(random: &mut u64) {
    *random ^= *random << 13;
    *random ^= *random >> 7;
    *random ^= *random << 17;
    // SAFETY: counts.
    unsafe {
        asm!("2: subs {n}, {n}, #1", "b.ne 2b", n = inout(reg) 1 + *random % 512 => _);
    }
}

/// Waits until that number is there. One that sleeps on ends the program.
fn wait(lines: &[Line], value: u64) {
    // Without a hint at first, as a machine may let others run at one: this vCPU is to be back while the other goes to sleep.
    const AT_ONCE: u32 = 20_000;
    let (since, mut turns) = (now(), 0);
    while lines.iter().any(|line| line.0.load(SeqCst) != value) {
        turns += 1;
        if turns < AT_ONCE {
            continue;
        }
        spin_loop();
        if now() - since > LOST * read!("cntfrq_el0") {
            for cpu in 1..CPUS {
                let [work, done, sleeps, found] =
                    [&WORK, &DONE, &SLEEPS, &FOUND].map(|lines| lines[cpu].0.load(SeqCst));
                say!(
                    "vCPU {cpu} after {LOST} seconds: work {work}, done {done}, sleeps {sleeps}, last found by its handler {found}"
                );
            }
            crate::psci::off();
        }
    }
}

fn interrupted(frame: &mut Frame) {
    let own = number();
    let found = WORK[own].0.load(Relaxed);
    let taken = acknowledge();
    if frame.vector != 0x280 || taken >= NONE {
        return;
    }
    FOUND[own].0.store(found, SeqCst);
    end(taken);
    if BY.0.load(SeqCst) == 0 {
        DONE[own].0.store(WORK[own].0.load(SeqCst), SeqCst);
    }
}

pub(crate) fn other(own: usize) -> ! {
    gic::join();
    hook(Some(interrupted));
    READY.0.fetch_add(1, SeqCst);
    // Every other one has the word at hand all the time, and doesn't sleep.
    while BY.0.load(SeqCst) == 0 {
        if own.is_multiple_of(2) {
            // SAFETY: only waits. An interrupt that comes before it ends it.
            unsafe { asm!("wfi") };
        } else {
            for _ in 0..8 {
                WORK[own].0.load(Relaxed);
            }
        }
        gic::open();
    }
    let mut done = DONE[own].0.load(SeqCst);
    let (mut random, mut said) = (now() | 1, now());
    loop {
        let by = BY.0.load(SeqCst) as usize;
        let Some(&(order, _)) = Order::ALL.get(by - 1) else {
            crate::psci::cpu_off()
        };
        let work = order.swap(&SLEEPS[own], 1, &WORK[own]);
        if work == done {
            // SAFETY: as above.
            unsafe { asm!("wfi") };
            gic::open();
            continue;
        }
        SLEEPS[own].0.store(0, Relaxed);
        SAID[own].0.store(said, Relaxed);
        done = work;
        DONE[own].0.store(done, SeqCst);
        pause(&mut random);
        said = now();
    }
}
