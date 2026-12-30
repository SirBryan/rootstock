//! What ends a wait for a kick, the call by which macOS's kernel sleeps until whoever has a lock gives it on.
//!
//! The kernel waits for its scheduler's lock with interrupts masked, and looks at the lock again whenever the call ends. So the call
//! has to end for a kick, also for one that came before, and for an interrupt that the vCPU lets in. One that waits and is masked does
//! nothing for the lock: a call that ended for it would have the vCPU ask again and again until it has the lock, and its timer is often
//! due by then. A `wfi` does end for one that is masked, as ARM says.
//!
//! Apple's hypervisor has the call on an ARM Mac too, so there the answers are its own. It goes further than this asks: with
//! interrupts let in its call ends at once, whatever waits; with all masked an SGI that comes meanwhile ends it, but none that came before; and
//! where nobody kicks, it never ends.
//!
//! The vCPUs go in pairs, first one pair and then all at once. The odd one waits, and the even one kicks it or sends an interrupt, and says
//! so if the wait never ends.
//!
//! **Choices.** No duration is told, as a machine may be late, but none may be later than 3 seconds, and most waits end at once for their
//! kick. While only a masked interrupt waits, a wait lasts until the kick, or for half a millisecond at least. A few may be shorter, as
//! the call may end at any time. A machine that doesn't have the call looks at the lock all the time, and so may one that has it.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::exclusives::{AWAIT_KICK, KICK, kicks};
use crate::cpu::{Frame, hook};
use crate::gic::{self, ENABLE, NONE, VIRTUAL, acknowledge, end, mark, send};
use crate::mmu::{Granule, climb};
use crate::programs::{EFFORT, now};
use crate::psci::{call, cpu_off};
use crate::start::number;

const CPUS: usize = bare::RACERS;
const ROUNDS: u64 = 200;
/// What takes so many seconds never comes.
const NEVER: u64 = 3;
/// How long the lock is held, and when the timer or the interrupt comes meanwhile.
const HELD_US: u64 = 200;
const MEANWHILE_US: u64 = 100;
/// How long a wait lasts at least that nothing ends.
const LEAST_US: u64 = 500;
/// How long the lock is held at the longest. Rootstock's wait ends by itself after 5 ms, and then the vCPU asks again: so this is over that.
const LONG_US: u64 = 8_000;
/// How long a wait goes on behind its kick, at most, where the vCPU has a CPU soon. A virtual machine with fewer CPUs than vCPUs, itself a guest,
/// took up to 3.3 ms to wake one. Rootstock's wait ends by itself after 5 ms, and a kick that is lost comes in the first one of these: so this is under that.
const LATE_US: u64 = 4_000;
/// An interrupt that was masked comes at once when it is let in, and one that hasn't come behind so long never will.
const MISSED_US: u64 = 100_000;
/// A host with more to do than it has CPUs has most waits end late for a moment, and a machine that loses kicks has it each time. So a step
/// that was only late is done again, so often in all.
const TRIES: u32 = 10;
/// Behind so long there is a second kick.
const SECOND_US: u64 = 200_000;
const SGI: u64 = 5;

/// What a pair does in a round.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Alone,
    Before,
    TimerIsDue,
    TimerComes,
    SgiWaits,
    AtOnce,
    LetIn,
    Long,
    Wfi,
}

const STEPS: [(Step, &str); 9] = [
    (Step::Alone, "a kick"),
    (Step::Before, "a kick from before"),
    (Step::TimerIsDue, "a kick, with the timer due and masked"),
    (Step::TimerComes, "a kick behind the timer, which is masked"),
    (
        Step::SgiWaits,
        "a kick, with an SGI that waits and is masked",
    ),
    (Step::AtOnce, "a kick as the timer comes, which is masked"),
    (Step::LetIn, "an SGI that is let in"),
    (
        Step::Long,
        "a kick after 8 ms, with the timer due and masked",
    ),
    (Step::Wfi, "wfi, with the timer or an SGI masked"),
];

#[repr(align(128))]
struct Line(AtomicU64);
impl Line {
    const fn new() -> Line {
        Line(AtomicU64::new(0))
    }
    fn get(&self) -> u64 {
        self.0.load(SeqCst)
    }
    fn set(&self, value: u64) {
        self.0.store(value, SeqCst);
    }
    fn add(&self, more: u64) {
        self.0.fetch_add(more, SeqCst);
    }
}

/// What two vCPUs know of each other. Rounds are numbered through, and a word has the last one for which it holds.
struct Pair {
    begun: Line,
    waits: Line,
    turn: Line,
    over: Line,
    /// When the timer comes, and when the kick came.
    due: Line,
    kicked: Line,
    /// The wait is over, and the one more kick behind it was made.
    seen: Line,
    again: Line,
    /// How many interrupts the waiter's handler has had.
    taken: Line,
}

static PAIRS: [Pair; CPUS] = [const {
    Pair {
        begun: Line::new(),
        waits: Line::new(),
        turn: Line::new(),
        over: Line::new(),
        due: Line::new(),
        kicked: Line::new(),
        seen: Line::new(),
        again: Line::new(),
        taken: Line::new(),
    }
}; CPUS];

/// Waits that ended for a masked interrupt, interrupts that didn't come behind the wait, and waits that a kick didn't end at
/// once, or that only a second one ended.
static SHORT: Line = Line::new();
static MISSED: Line = Line::new();
static LATE: Line = Line::new();
static LOST: Line = Line::new();
/// In ticks, of a wait.
static LONGEST: Line = Line::new();
static READY: Line = Line::new();
static OVER: Line = Line::new();

fn us(us: u64) -> u64 {
    us * read!("cntfrq_el0") / 1_000_000
}

fn pause(ticks: u64) {
    let from = now();
    while now() - from < ticks {
        spin_loop();
    }
}

pub(crate) fn run() -> ! {
    // Without tables memory has no atomics.
    climb(Granule::K16, main)
}

extern "C" fn main() {
    gic::start();
    gic::join();
    say!("# this machine has the call: {}", kicks());
    crate::psci::start(1);
    let mut last = 0;
    let mut sleeps = false;
    for (pairs, name) in [(1, "one pair"), (CPUS / 2, "all pairs")] {
        if pairs > 1 {
            // They begin with the next round.
            PAIRS[1..].iter().for_each(|pair| pair.over.set(last));
            (2..CPUS as u64 & !1).for_each(crate::psci::start);
        }
        while READY.get() != pairs as u64 * 2 - 1 {
            spin_loop();
        }
        for (step, what) in STEPS {
            let rounds = ROUNDS * EFFORT.load(SeqCst);
            let all = rounds * pairs as u64;
            let mut go = || {
                for pair in &PAIRS[..pairs] {
                    pair.begun.set((last + rounds) << 8 | step as u64);
                }
                give(&PAIRS[0], step, last, rounds);
                last += rounds;
                for pair in &PAIRS[..pairs] {
                    (last - rounds..=last).for_each(|round| until(&pair.over, round, what));
                }
                let longest = LONGEST.0.swap(0, SeqCst) / us(1);
                let counts @ [short, missed, late, lost] =
                    [&SHORT, &MISSED, &LATE, &LOST].map(|n| n.0.swap(0, SeqCst));
                say!(
                    "#   of {all} rounds {short} waits ended too soon, {missed} interrupts were missed, {late} waits ended late and {lost} by a second kick"
                );
                say!("#   the longest took {longest} us");
                // The call may end at any time.
                if step == Step::Alone {
                    sleeps = short <= all / 2;
                    say!("#   the vCPU sleeps in the call: {sleeps}");
                }
                // An SGI may come right between the waiter's last look and its call, and then only the second kick ends that.
                let is_right = (short <= all / 10 || !sleeps) && missed == 0 && lost <= all / 50;
                // A machine that is late has late waits, but not most of them.
                ((is_right, late <= all / 2), (all, counts, longest))
            };
            let mut seen = go();
            for _ in 1..TRIES {
                if seen.0 != (true, false) {
                    break;
                }
                seen = go();
            }
            let (verdict, (all, [short, missed, late, lost], longest)) = seen;
            if verdict == (true, true) {
                say!("{name}, {what}: right");
            } else {
                say!(
                    "{name}, {what}: WRONG: of {all} rounds {short} waits ended too soon, {missed} interrupts were missed, {late} waits ended late and {lost} by a second kick, and the longest took {longest} us"
                );
            }
        }
    }
    OVER.set(1);
}

pub(crate) fn other(cpu: usize) -> ! {
    let pair = &PAIRS[cpu / 2];
    if cpu % 2 == 1 {
        gic::join();
        mark(ENABLE, VIRTUAL);
        hook(Some(raised));
    }
    READY.add(1);
    let mut last = pair.over.get();
    loop {
        let begun = pair.begun.get();
        let to = begun >> 8;
        if to <= last {
            if OVER.get() != 0 {
                cpu_off();
            }
            spin_loop();
            continue;
        }
        let Some(&(step, _)) = STEPS.iter().find(|(step, _)| *step as u64 == begun & 0xff) else {
            continue;
        };
        if cpu % 2 == 1 {
            (last + 1..=to).for_each(|round| wait(pair, step, round));
        } else {
            give(pair, step, last, to - last);
        }
        last = to;
    }
}

/// Waits for `round` at `word`, or ends the program.
fn until(word: &Line, round: u64, what: &str) {
    let from = now();
    while word.get() < round {
        if now() - from > us(NEVER * 1_000_000) {
            say!("{what}: a wait never ends");
            say!("# vCPU {} waits for {round}", number());
            for pair in &PAIRS {
                say!(
                    "#   begun {} waits {} turn {} over {}",
                    pair.begun.get() >> 8,
                    pair.waits.get(),
                    pair.turn.get(),
                    pair.over.get()
                );
            }
            crate::psci::off();
        }
        spin_loop();
    }
}

/// The side that has the lock.
fn give(pair: &Pair, step: Step, last: u64, rounds: u64) {
    let waiter = number() as u64 + 1;
    let has_call = kicks();
    let (_, what) = STEPS[step as usize];
    for round in last + 1..=last + rounds {
        until(&pair.waits, round, what);
        let kick = || {
            pair.kicked.set(now());
            pair.turn.set(round);
            if has_call {
                call(KICK, [waiter, 0, 0]);
            }
        };
        match step {
            Step::Long => {
                pause(us(LONG_US));
                kick();
            }
            Step::Before => kick(),
            Step::Alone | Step::TimerIsDue | Step::TimerComes | Step::SgiWaits => {
                pause(us(HELD_US + round % 64));
                kick();
            }
            Step::AtOnce => {
                // From some us before to some behind.
                let at = pair.due.get() + us(round % 16);
                while now() + us(8) < at {
                    spin_loop();
                }
                kick();
            }
            Step::LetIn => {
                pause(us(MEANWHILE_US));
                send(SGI, 1 << waiter);
            }
            Step::Wfi if round % 2 == 0 => {
                pause(us(round % 32));
                send(SGI, 1 << waiter);
            }
            Step::Wfi => {}
        }
        let from = now();
        while pair.seen.get() < round && now() - from < us(SECOND_US) {
            spin_loop();
        }
        if pair.seen.get() < round && step != Step::Wfi {
            LOST.add(1);
            kick();
        }
        until(&pair.seen, round, what);
        if has_call && pair.turn.get() >= round {
            call(KICK, [waiter, 0, 0]);
            pair.again.set(round);
        }
        until(&pair.over, round, what);
    }
}

/// The side that wants it.
fn wait(pair: &Pair, step: Step, round: u64) {
    let has_call = kicks();
    let taken = pair.taken.get();
    let is_let_in = step == Step::LetIn;
    if is_let_in {
        // SAFETY: lets interrupts in.
        unsafe { asm!("msr daifclr, #3") };
    } else {
        // SAFETY: masks them.
        unsafe { asm!("msr daifset, #3") };
    }
    let timer = match step {
        Step::TimerIsDue | Step::Long => Some(us(5)),
        Step::Wfi if round % 2 == 1 => Some(us(round % 32)),
        Step::TimerComes | Step::AtOnce => Some(us(MEANWHILE_US)),
        _ => None,
    };
    if let Some(ticks) = timer {
        let at = now() + ticks;
        set!("cntv_cval_el0", at);
        set!("cntv_ctl_el0", 1);
        pair.due.set(at);
    }
    if matches!(step, Step::TimerIsDue | Step::Long) {
        pause(us(20));
    }
    if step == Step::SgiWaits {
        send(SGI, 1 << number());
        pause(us(20));
    }
    pair.waits.set(round);
    if step == Step::Before {
        while pair.turn.get() < round {
            spin_loop();
        }
        // Behind the store comes the kick itself.
        pause(us(20));
    }
    let from = now();
    let is_over = || match step {
        Step::Before => now() > from,
        Step::LetIn => pair.taken.get() != taken || pair.turn.get() >= round,
        _ => pair.turn.get() >= round,
    };
    loop {
        if step == Step::Wfi {
            break;
        }
        let asked = now();
        if has_call {
            call(AWAIT_KICK, [0; 3]);
        }
        let took = now() - asked;
        LONGEST.0.fetch_max(took, SeqCst);
        if is_over() {
            let kicked = pair.kicked.get();
            if pair.turn.get() >= round && now().saturating_sub(kicked.max(asked)) > us(LATE_US) {
                LATE.add(1);
            }
            break;
        }
        if has_call && !is_let_in && took < us(LEAST_US) {
            SHORT.add(1);
        }
    }
    if step == Step::Wfi {
        while gic::waiting().0 == 0 {
            // SAFETY: waits for an interrupt, which is masked and ends it all the same.
            unsafe { asm!("wfi", options(nomem, nostack)) };
        }
    }
    pair.seen.set(round);
    if has_call && pair.turn.get() >= round {
        // The wait may have ended by itself with the lock just free, and its kick, which comes behind that, would end the next round's wait.
        // One more, and the wait that this ends leave none behind, whether or not it was so.
        until(&pair.again, round, "one more kick");
        call(AWAIT_KICK, [0; 3]);
    }
    if !matches!(step, Step::Alone | Step::Before | Step::LetIn) {
        // What was masked comes now.
        // SAFETY: lets interrupts in.
        unsafe { asm!("msr daifclr, #3") };
        let from = now();
        while pair.taken.get() == taken {
            if now() - from > us(MISSED_US) {
                MISSED.add(1);
                break;
            }
            spin_loop();
        }
    }
    pair.over.set(round);
}

fn raised(frame: &mut Frame) {
    if frame.vector != 0x280 {
        say!("unexpected: {frame:x?}");
        crate::psci::off();
    }
    let interrupt = acknowledge();
    if interrupt >= NONE {
        return;
    }
    if interrupt == VIRTUAL {
        set!("cntv_ctl_el0", 0);
    }
    PAIRS[number() / 2].taken.add(1);
    end(interrupt);
}
