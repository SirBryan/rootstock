//! A desktop on 8 vCPUs that has a picture to draw 60 times a second, for a host with fewer CPUs to spare than that. The first vCPU
//! draws it: a chain of work with kernel's locks taken all along, and pieces that it hands to other vCPUs and waits for. The others have
//! work of their own for a part of the time, take the same locks, and sleep.
//!
//! What counts is how long after its beat a picture is done. Where the host takes a CPU away, three things make that late: the chain's
//! own vCPU had none, or a vCPU that has a lock or a piece of the picture had none. Nobody in the machine can see that a vCPU has no CPU,
//! but the holder of a lock can see that a microsecond's work under it took a millisecond.
use core::cell::UnsafeCell;

use super::common::{Line, together};
use super::lock::{Lock, join, micros, sleep, work};
use super::now;
use crate::gic::{self, send};
use crate::psci::cpu_off;
use crate::start::number;

const CPUS: usize = 8;
/// A second of them is a warm-up, in no number.
const PICTURES: usize = 540;
const WARM: usize = 60;
const BEATS: u64 = 60;

/// The picture's steps, and how many lie between two that another vCPU does.
const STEPS: usize = 120;
const HANDED: usize = 10;
/// Turns of a loop that takes about a nanosecond for each: a step, what is done under a lock, and a piece for another vCPU.
const STEP: u64 = 33_000;
const HELD: u64 = 1_000;
const PIECE: u64 = 60_000;

/// A lock is held for a microsecond, and a look for it takes some 25 at most, a nap of the monitor's included. Behind so many the holder or the
/// waiter had no CPU.
const LOST_US: u64 = 50;

/// The first is one that is kicked for.
static LOCKS: [Lock; 4] = [
    Lock::new(true),
    Lock::new(false),
    Lock::new(false),
    Lock::new(false),
];
/// A piece of the picture for a vCPU: the picture's number and the step, and 1. And the last one that it has done.
static PIECES: [Line; CPUS] = [const { Line::new() }; CPUS];
static DONE: [Line; CPUS] = [const { Line::new() }; CPUS];
static READY: Line = Line::new();
static IS_OVER: Line = Line::new();

/// In ticks: what holders lost, what waiters lost in one look, and what was waited for locks, by all and by the first vCPU.
static LOST: Line = Line::new();
static AWAY: Line = Line::new();
static WAITED: Line = Line::new();
static FIRST_WAITED: Line = Line::new();
/// The rounds that the others did.
static ROUNDS: Line = Line::new();

/// Does a little under lock `which`.
fn under(which: usize) {
    let lock = &LOCKS[which];
    let from = now();
    let mut last = from;
    let turn = lock.take(|slept| {
        // Without an interrupt or a store a `wfe` ends soon on this machine, so this vCPU had no CPU.
        let at = now();
        if !slept && at - last > micros(LOST_US) {
            AWAY.add(at - last);
        }
        last = at;
    });
    let begun = now();
    work(HELD);
    let took = now() - begun;
    lock.give(&turn);
    if turn.waited {
        WAITED.add(begun - from);
        if number() == 0 {
            FIRST_WAITED.add(begun - from);
        }
    }
    if took > micros(LOST_US) {
        LOST.add(took);
    }
}

/// How late each picture of a part was.
struct Late(UnsafeCell<[u64; PICTURES]>);
// SAFETY: only the first vCPU has it.
unsafe impl Sync for Late {}
static LATE: Late = Late(UnsafeCell::new([0; PICTURES]));

pub(crate) fn run() {
    gic::start();
    join();
    // SAFETY: only here, once.
    let late = unsafe { &mut *LATE.0.get() };
    together(CPUS as u64);
    READY.wait_for(|ready| ready == CPUS as u64 - 1);
    for which in 0..WARM {
        picture(which);
    }
    for line in [&LOST, &AWAY, &WAITED, &FIRST_WAITED, &ROUNDS] {
        line.set(0);
    }
    say!("begin a picture");
    let begun = now();
    let each = read!("cntfrq_el0") / BEATS;
    let mut due = begun;
    for (which, late) in (WARM..).zip(late.iter_mut()) {
        due += each;
        // A beat that has gone by with the last picture has none.
        while due + each < now() {
            due += each;
        }
        while now() < due {
            sleep(due);
        }
        picture(which);
        *late = now() - due;
    }
    let all = now() - begun;
    IS_OVER.set(1);
    say!("end {PICTURES}");
    late.sort_unstable();
    let hz = u128::from(read!("cntfrq_el0"));
    let ns = |ticks: u64| u128::from(ticks) * 1_000_000_000 / hz;
    for (which, at) in [
        ("the middle one", PICTURES / 2),
        ("all but a tenth", PICTURES - PICTURES / 10),
        ("all but a hundredth", PICTURES - PICTURES / 100),
        ("the last", PICTURES - 1),
    ] {
        say!("a picture is late, {which}: {} ns", ns(late[at]));
    }
    let of_each = |ticks: u64, of: u128| ns(ticks) / of.max(1);
    say!(
        "from one picture to the next: {} ns",
        of_each(all, PICTURES as u128)
    );
    // Of each second, on all vCPUs together.
    for (what, line) in [
        ("holders of a lock lost", &LOST),
        ("who waits for a lock lost", &AWAY),
        ("waits for locks", &WAITED),
        ("the picture's waits for locks", &FIRST_WAITED),
    ] {
        say!(
            "of a second, {what}: {} ns",
            ns(line.get()) * hz / u128::from(all)
        );
    }
    let rounds = u128::from(ROUNDS.get());
    say!(
        "a round of the others: {} ns",
        of_each(all, rounds) * (CPUS as u128 - 1)
    );
}

fn picture(which: usize) {
    for step in 0..STEPS {
        if step % HANDED == HANDED - 1 {
            let to = 1 + (which + step / HANDED) % (CPUS - 1);
            let piece = (which * STEPS + step) as u64 + 1;
            PIECES[to].set(piece);
            send(1, 1 << to);
            while DONE[to].get() != piece {
                sleep(now() + micros(100_000));
            }
        } else {
            work(STEP);
            under((which + step) % LOCKS.len());
        }
    }
}

pub(crate) fn other() -> ! {
    join();
    READY.add(1);
    let me = number();
    let mut chance = me as u64;
    let mut any = |of: u64| {
        chance = chance
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (chance >> 33) % of
    };
    let piece = || {
        let piece = PIECES[me].get();
        if piece != DONE[me].get() {
            work(PIECE);
            under(piece as usize % LOCKS.len());
            DONE[me].set(piece);
            send(1, 1);
        }
    };
    loop {
        if IS_OVER.get() != 0 {
            cpu_off();
        }
        // Up to 0.8 ms of work, and a sleep of up to 1.2.
        for _ in 0..any(20) {
            piece();
            work(STEP + any(STEP / 4));
            under(any(LOCKS.len() as u64) as usize);
            ROUNDS.add(1);
        }
        piece();
        let until = now() + micros(any(1_200));
        while now() < until && PIECES[me].get() == DONE[me].get() {
            sleep(until);
        }
    }
}
