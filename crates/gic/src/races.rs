//! Several vCPUs at once: every order of their steps that a random scheduler finds, one access to
//! memory at a time, and then for real.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32 as Count, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use std::vec::Vec;
use std::{format, thread, thread_local};

use crate::atomic::AtomicU64;
use crate::model::Op;
use crate::tests::{DIST, EOIR1, FEW, IAR0, IAR1, IGRPEN1, PMR, REDIST, Random, SGI1R, memory};
use crate::{Gic, Id, Kicks, REDISTRIBUTOR_SIZE, Signal};

/// Lets one of several threads run at a time, and may change to another before each step.
struct Turns {
    /// The threads that still run, whose turn it is, and one in how many steps changes that.
    state: Mutex<(Random, Vec<usize>, usize, usize)>,
    /// For each thread: its turn has come. So nobody wakes for another's, of which there are some millions.
    came: Vec<Condvar>,
}

thread_local! {
    static TURNS: RefCell<Option<(Arc<Turns>, usize)>> = const { RefCell::new(None) };
}

/// Called before each access to the controller's memory. Does nothing but in [`Turns::run`].
pub(crate) fn step() {
    TURNS.with_borrow(|turns| {
        if let Some((turns, me)) = turns {
            turns.next(*me, false);
        }
    });
}

impl Turns {
    /// Runs `what` on `threads` threads in an order made from `seed`.
    fn run(seed: u64, threads: usize, what: impl Fn(usize) + Sync) {
        let mut random = Random(seed);
        let rarely = random.of(&[2, 5, 15]);
        let turns = Arc::new(Turns {
            state: Mutex::new((random, (0..threads).collect(), 0, rarely)),
            came: (0..threads).map(|_| Condvar::new()).collect(),
        });
        thread::scope(|scope| {
            for me in 0..threads {
                let (turns, what) = (&turns, &what);
                scope.spawn(move || {
                    turns.wait(me);
                    TURNS.set(Some((turns.clone(), me)));
                    what(me);
                    TURNS.set(None);
                    turns.next(me, true);
                });
            }
        });
    }

    fn wait(&self, me: usize) {
        let state = self.state.lock().unwrap();
        drop(
            self.came[me]
                .wait_while(state, |state| state.2 != me)
                .unwrap(),
        );
    }

    fn next(&self, me: usize, done: bool) {
        let mut state = self.state.lock().unwrap();
        let (random, live, turn, rarely) = &mut *state;
        if done {
            live.retain(|thread| *thread != me);
        }
        if live.is_empty() || !done && random.below(*rarely) != 0 {
            return;
        }
        let next = random.of(live);
        *turn = next;
        if next != me {
            drop(state);
            self.came[next].notify_one();
            if !done {
                self.wait(me);
            }
        }
    }
}

/// A vCPU's part of the monitor, as other threads see it.
#[derive(Default)]
struct Look {
    look: AtomicBool,
    /// The signal of the last answer, as [`code`] has it.
    answer: Count,
}

fn code(signal: Option<Signal>) -> u32 {
    signal.map_or(0, |signal| 1 + signal as u32)
}

fn deliver(looks: &[Look], kicks: Kicks) {
    for cpu in kicks.cpus() {
        looks[cpu].look.store(true, SeqCst);
    }
}

/// What one thread does next.
#[derive(Clone, Copy)]
enum Act {
    Ask(usize),
    /// Acknowledge an interrupt and end it.
    Take(usize, [u16; 4]),
    Do(Op),
}

/// Anything, by a vCPU or, without one, by a VMM or a vCPU that is not among those looked at.
fn anything(random: &mut Random, cpu: Option<usize>) -> Act {
    let Some(cpu) = cpu else {
        // What does not belong to one vCPU.
        loop {
            let op = random.op(CPUS, 0);
            if matches!(op, Op::Read(..) | Op::Write(..) | Op::Lines(..)) {
                return Act::Do(op);
            }
        }
    };
    match random.below(6) {
        0 => Act::Ask(cpu),
        1 => Act::Take(cpu, random.of(&[IAR0, IAR1])),
        _ => Act::Do(random.op(CPUS, cpu)),
    }
}

/// Only what is about interrupt 40, most of the time for vCPU 0, so that the steps meet.
fn one_interrupt(random: &mut Random, cpu: Option<usize>) -> Act {
    let write = |offset, value| Act::Do(Op::Write(DIST, offset, 4, value));
    if let Some(cpu) = cpu {
        match random.below(8) {
            0 | 1 => return Act::Ask(cpu),
            2 => return Act::Take(cpu, IAR1),
            3 => return Act::Do(Op::Msr(cpu, PMR, random.of(&[0x80, 0xf0]))),
            4 => return Act::Do(Op::Msr(cpu, IGRPEN1, random.of(&[0, 1]))),
            _ => {}
        }
    }
    match random.below(6) {
        0 => write(0x6140, random.of(&[0, 0, 1, 1 << 31])),
        1 | 2 => write(0x104, 1 << 8),
        3 | 4 => write(0x184, 1 << 8),
        _ => Act::Do(Op::Lines(0, random.of(&[0, 1 << 8, 1 << 8]), 0)),
    }
}

const CPUS: usize = 2;

/// Two vCPUs and a VMM each do a few things at once, from a random state. When all is still, each
/// vCPU that is signalled something has been kicked and finds it, or knows it from its last answer,
/// and each line is as the VMM left it. `narrow`: they do so by [`one_interrupt`], and else [`anything`].
fn race(seed: u64, narrow: bool) {
    let mut random = Random(seed);
    let (cpus, spis) = memory(CPUS, 64);
    let gic = Gic::new(&cpus, &spis).unwrap();
    gic.start();
    let choose = if narrow { one_interrupt } else { anything };
    if !narrow {
        let _ = gic.poke(DIST, 0, 3);
    }
    let looks = [const {
        Look {
            look: AtomicBool::new(false),
            answer: Count::new(0),
        }
    }; CPUS];
    let [level, raised] = [const { AtomicU64::new(0) }; 2];
    let act = |act| match act {
        Act::Ask(cpu) => {
            looks[cpu].look.store(false, SeqCst);
            let answer = gic.signal(cpu);
            looks[cpu].answer.store(code(answer), SeqCst);
        }
        Act::Take(cpu, register) => {
            let intid = gic.mrs(cpu, register);
            deliver(&looks, gic.msr(cpu, EOIR1, intid));
        }
        Act::Do(Op::Lines(_, up, _)) => {
            // As the interface with the VMM says: the level, the rise, the interrupt.
            let old = level.swap(up, SeqCst);
            raised.fetch_or(up & !old, SeqCst);
            deliver(&looks, gic.move_lines(0, &level, &raised));
        }
        Act::Do(op) => {
            let kicks = gic.apply(op).map_or(Kicks::NONE, |(_, kicks)| kicks);
            deliver(&looks, kicks);
        }
    };
    for _ in 0..random.below(30) {
        let cpu = random.below(CPUS + 1);
        act(choose(&mut random, (cpu < CPUS).then_some(cpu)));
    }
    let threads = random.of(&[2, 2, 3]);
    let seeds: Vec<u64> = (0..threads).map(|_| random.next()).collect();
    Turns::run(random.next(), threads, |me| {
        let mut random = Random(seeds[me]);
        // The last one is no vCPU.
        let cpu = (me + 1 < threads).then_some(me);
        for _ in 0..=random.below(3) {
            act(choose(&mut random, cpu));
        }
    });
    for (cpu, look) in looks.iter().enumerate() {
        // Whoever has been kicked asks. The others know what they were last told.
        if look.look.load(SeqCst) {
            act(Act::Ask(cpu));
        }
        // Without the hints: as if every interrupt might be waiting.
        for intid in 0..96 {
            cpus[cpu].hints[intid / 64].fetch_or(1 << (intid % 64), SeqCst);
            cpus[cpu].hinted.fetch_or(1 << (intid / 64), SeqCst);
        }
        let truth = gic.signalled(cpu);
        assert!(
            truth.is_none() || look.answer.load(SeqCst) == code(truth),
            "seed {seed}: vCPU {cpu} does not know of {truth:?}"
        );
    }
    for intid in FEW.into_iter().filter(|intid| *intid >= 32) {
        let high = level.load(SeqCst) >> (intid - 32) & 1 != 0;
        assert_eq!(
            gic.state(Id::Shared { intid }).line(),
            high,
            "seed {seed}: {intid}"
        );
    }
}

/// Each run has threads of its own that hand each other their turn, so on a full host most of the time is waiting for a CPU.
fn races(narrow: bool) {
    const RUNS: u64 = 30_000;
    let next = core::sync::atomic::AtomicU64::new(0);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, SeqCst);
                    if seed >= RUNS {
                        break;
                    }
                    race(seed, narrow);
                }
            });
        }
    });
}

#[test]
fn no_order_of_steps_loses_a_wake_up_or_a_line() {
    races(false);
}

#[test]
fn no_order_of_steps_about_one_interrupt_loses_a_wake_up_or_its_line() {
    races(true);
}

/// Two devices whose threads pulse the same edge-triggered SPI, and two vCPUs that handle it, each looking at both devices. Whoever
/// has given a device work before its pulse finds that a handler has begun after it, in every order of their steps. `level`: a pulse
/// is the line's rise and its fall, and else only the note of a rise, as `Shared` allows for either.
fn pulses(seed: u64, level: bool) {
    let mut random = Random(seed);
    let (cpus, spis) = memory(CPUS, 64);
    let gic = Gic::new(&cpus, &spis).unwrap();
    gic.start();
    let _ = gic.poke(DIST, 0xc08, 0b10 << 16);
    // For vCPU 0, or for any
    let _ = gic.poke(DIST, 0x6000 + 8 * 40, random.of(&[0, 1 << 31]));
    let looks: [Look; CPUS] = Default::default();
    let [high, raised, told] = [const { AtomicU64::new(0) }; 3];
    let work = [const { AtomicU64::new(0) }; 2];
    let seen = [const { Count::new(0) }; 2];
    let bit = 1 << 8;
    let device = |device: usize| {
        work[device].fetch_add(1, SeqCst);
        if level {
            high.fetch_or(bit, SeqCst);
        }
        if raised.fetch_or(bit, SeqCst) == 0 {
            told.store(1, SeqCst);
        }
        if level && high.fetch_and(!bit, SeqCst) & bit != 0 && raised.load(SeqCst) == 0 {
            told.store(1, SeqCst);
        }
    };
    let vcpu = |cpu: usize| {
        // The VMM always tells the same one.
        if cpu == 0 && told.swap(0, SeqCst) != 0 {
            deliver(&looks, gic.move_lines(0, &high, &raised));
        }
        if !looks[cpu].look.swap(false, SeqCst) || gic.signal(cpu).is_none() {
            return;
        }
        looks[cpu].look.store(true, SeqCst);
        let intid = gic.mrs(cpu, IAR1);
        if intid == 40 {
            for (work, seen) in work.iter().zip(&seen) {
                seen.fetch_max(work.load(SeqCst) as u32, SeqCst);
            }
        }
        deliver(&looks, gic.msr(cpu, EOIR1, intid));
    };
    let times: Vec<usize> = (0..2).map(|_| 1 + random.below(2)).collect();
    Turns::run(random.next(), 2 + CPUS, |me| {
        if let Some(times) = times.get(me) {
            (0..*times).for_each(|_| device(me));
        } else {
            (0..6).for_each(|_| vcpu(me - 2));
        }
    });
    for _ in 0..8 {
        (0..CPUS).for_each(&vcpu);
    }
    for (work, seen) in work.iter().zip(&seen) {
        assert_eq!(
            u64::from(seen.load(SeqCst)),
            work.load(SeqCst),
            "seed {seed}: no handler has begun after a pulse"
        );
    }
}

#[test]
fn no_order_of_two_devices_pulses_on_one_interrupt_loses_either() {
    const RUNS: u64 = 20_000;
    let next = core::sync::atomic::AtomicU64::new(0);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, SeqCst);
                    if seed >= RUNS {
                        break;
                    }
                    pulses(seed, seed % 2 == 0);
                }
            });
        }
    });
}

/// vCPUs send each other SGIs and wait until each was handled, handling others meanwhile, while a
/// thread switches things off and on again. A lost wake-up leaves one waiting for ever.
#[test]
fn vcpus_that_wait_for_each_other_all_get_on() {
    const CPUS: usize = 4;
    let (cpus, spis) = memory(CPUS, 64);
    let gic = Gic::new(&cpus, &spis).unwrap();
    gic.start();
    let looks: Vec<Look> = (0..CPUS).map(|_| Look::default()).collect();
    let [asked, done] = [(); 2].map(|()| [const { [const { Count::new(0) }; CPUS] }; CPUS]);
    let [level, raised] = [const { AtomicU64::new(0) }; 2];
    let finished = Count::new(0);
    let start = Instant::now();
    let handle = |cpu: usize, random: &mut Random| {
        if !looks[cpu].look.swap(false, SeqCst) || gic.signal(cpu).is_none() {
            return;
        }
        looks[cpu].look.store(true, SeqCst);
        let intid = gic.mrs(cpu, IAR1);
        match intid {
            // The sender's number.
            0..16 => {
                let from = intid as usize;
                done[from][cpu].store(asked[from][cpu].load(SeqCst), SeqCst);
            }
            // A device whose line goes down when its driver has served it.
            32.. if intid != 1023 => {
                level.fetch_and(!(1 << (intid - 32)), SeqCst);
                deliver(&looks, gic.move_lines(0, &level, &raised));
            }
            _ => {}
        }
        deliver(&looks, gic.msr(cpu, EOIR1, intid));
        if random.below(8) == 0 {
            deliver(&looks, gic.msr(cpu, PMR, 0x80));
            deliver(&looks, gic.msr(cpu, PMR, 0xf0));
        }
        if random.below(64) == 0 {
            deliver(&looks, gic.msr(cpu, IGRPEN1, 0));
            deliver(&looks, gic.msr(cpu, IGRPEN1, 1));
        }
    };
    let get_on = |what: &str| {
        thread::yield_now();
        assert!(start.elapsed() < Duration::from_secs(240), "stuck: {what}");
    };
    thread::scope(|scope| {
        for me in 0..CPUS {
            let (asked, done, handle, get_on) = (&asked, &done, &handle, &get_on);
            let (gic, looks, finished) = (&gic, &looks, &finished);
            scope.spawn(move || {
                let mut random = Random(me as u64);
                let mut round = 0;
                while start.elapsed() < Duration::from_secs(3) {
                    round += 1;
                    let to = random.below(CPUS);
                    asked[me][to].store(round, SeqCst);
                    deliver(looks, gic.msr(me, SGI1R, (me as u64) << 24 | 1 << to));
                    while done[me][to].load(SeqCst) != round {
                        handle(me, &mut random);
                        get_on(&format!("vCPU {me} waits for {to}"));
                    }
                }
                finished.fetch_add(1, SeqCst);
                while finished.load(SeqCst) < CPUS as u32 + 2 {
                    handle(me, &mut random);
                    get_on("others");
                }
            });
        }
        // Devices, whose interrupts go to any vCPU.
        scope.spawn(|| {
            let mut random = Random(100);
            for intid in 32..36 {
                deliver(
                    &looks,
                    gic.write(DIST, 0x6000 + 8 * intid, 8, 1 << 31).unwrap(),
                );
            }
            while start.elapsed() < Duration::from_secs(3) {
                let bit = 1 << random.below(4);
                level.fetch_or(bit, SeqCst);
                raised.fetch_or(bit, SeqCst);
                deliver(&looks, gic.move_lines(0, &level, &raised));
                while level.load(SeqCst) & bit != 0 {
                    get_on("a device");
                }
            }
            finished.fetch_add(1, SeqCst);
        });
        // Someone who changes registers of all of them, and always back.
        scope.spawn(|| {
            let mut random = Random(200);
            while start.elapsed() < Duration::from_secs(3) {
                let cpu = random.below(CPUS) as u32;
                let base = REDISTRIBUTOR_SIZE * cpu + 0x1_0000;
                let sgis = random.next() & 0xffff;
                let [off, on] = random.of(&[
                    [(REDIST, base + 0x180, sgis), (REDIST, base + 0x100, 0xffff)],
                    [
                        (REDIST, base + 0x400, 0xf8f8_f8f8),
                        (REDIST, base + 0x400, 0xa0a0_a0a0),
                    ],
                    [(DIST, 0x184, 15), (DIST, 0x104, 15)],
                    [(DIST, 0, 0), (DIST, 0, 2)],
                ]);
                for (frame, offset, value) in [off, on] {
                    deliver(&looks, gic.poke(frame, offset, value));
                }
            }
            finished.fetch_add(1, SeqCst);
        });
    });
}
