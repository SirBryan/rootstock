//! The queue for one lock of a kernel, for a host with other work: 14 vCPUs, or 8, do a round of work together, each piece of which ends with a
//! moment under that lock, and rest until the next round.
//!
//! The lock goes from one to the next in the order in which they came. While all have a CPU that takes a moment. But who sleeps
//! for his turn needs a CPU first when it comes, and on a full host that takes far longer than all that is done under the lock. Meanwhile others
//! come, who sleep too, so the queue never ends, and from then on each piece takes as long as the host takes to run one who was woken.
//!
//! There is a part with one lock for all, as macOS's scheduler has it, and one with a lock each for clusters of 5 vCPUs, for what fewer who want
//! the same one would be worth, in both of which waiters sleep until they are [kicked](super::lock). In a third part all
//! have one lock again, and its waiters never sleep. In a fourth 4 pieces at a time go from one vCPU to the next, each of whom sleeps until it has one.
//! The fifth is the shape that macOS has: the first one, with a timer for each vCPU that comes due while it waits. Its kernel masks interrupts there, so the
//! timer can't be taken before the lock, and must not end the sleep either.
use super::common::{Line, together};
use super::lock::{Lock, join, micros, sleep, work};
use super::now;
use crate::gic::{self, send};
use crate::psci::cpu_off;
use crate::start::number;

/// The pieces of a round, turns of a loop that takes about a nanosecond for each of them, and for what is done under the lock.
const PIECES: u64 = 1_000;
const PIECE: u64 = 20_000;
const HELD: u64 = 2_000;
/// How long all rest before a round.
const REST_US: u64 = 10_000;
/// How many rounds at most, how many before the first that counts, and for how long.
const ROUNDS: usize = 150;
const WARM: usize = 3;
const SECONDS: u64 = 2;

/// A part: its name, and how many vCPUs share a lock.
struct Part {
    name: &'static str,
    cluster: usize,
    /// Whether the pieces go from one vCPU to the next, which sleeps until it has one.
    hands_on: bool,
    /// Whether each take of the lock has a timer that is due [`DUE_US`] later.
    timer_is_due: bool,
    locks: [Lock; 3],
}

static PARTS: [Part; 5] = [
    Part {
        name: "one lock for all",
        cluster: usize::MAX,
        hands_on: false,
        timer_is_due: false,
        locks: [const { Lock::new(true) }; 3],
    },
    Part {
        name: "a lock for each cluster",
        cluster: 5,
        hands_on: false,
        timer_is_due: false,
        locks: [const { Lock::new(true) }; 3],
    },
    Part {
        name: "one lock, and nobody sleeps for it",
        cluster: usize::MAX,
        hands_on: false,
        timer_is_due: false,
        locks: [const { Lock::new(false) }; 3],
    },
    Part {
        name: "one lock, and work that wakes the next",
        cluster: usize::MAX,
        hands_on: true,
        timer_is_due: false,
        locks: [const { Lock::new(true) }; 3],
    },
    Part {
        name: "one lock, and a timer due meanwhile",
        cluster: usize::MAX,
        hands_on: false,
        timer_is_due: true,
        locks: [const { Lock::new(true) }; 3],
    },
];
/// The round's number times 8, and the part's; [`OVER`] at the end.
static ROUND: Line = Line::new();
const OVER: u64 = u64::MAX;
/// The pieces that nobody has begun, and how many of the others are through with the round.
static LEFT: Line = Line::new();
static THROUGH: Line = Line::new();
/// How many others there are.
static OTHERS: Line = Line::new();
/// When each lock was let go last. The takes that had to wait and what they waited, and of these the time from there on, all of it and the most.
static LET_GO: [Line; 3] = [const { Line::new() }; 3];
static WAITS: Line = Line::new();
static WAITED: Line = Line::new();
static HANDED: Line = Line::new();
static HANDED_MOST: Line = Line::new();
/// What holders had the lock for that had no CPU meanwhile, as the work under it took over so many us.
static LOST: Line = Line::new();
const LOST_US: u64 = 50;
const DUE_US: u64 = 50;

fn round(part: &Part) {
    if part.hands_on {
        return hand_on(part);
    }
    while LEFT.take_one() {
        work(PIECE);
        under(part);
    }
}

/// Takes this vCPU's lock and does a little.
fn under(part: &Part) {
    let which = number() / part.cluster;
    let (lock, let_go) = (&part.locks[which], &LET_GO[which]);
    let from = now();
    if part.timer_is_due {
        set!("cntv_cval_el0", from + micros(DUE_US));
        set!("cntv_ctl_el0", 1);
    }
    let turn = lock.take(|_| ());
    let has = now();
    if turn.waited {
        // It may have been let go before this one came, and be its turn at once.
        let handed = has - let_go.get().max(from).min(has);
        WAITS.add(1);
        WAITED.add(has - from);
        HANDED.add(handed);
        HANDED_MOST.most(handed);
    }
    work(HELD);
    let held = now() - has;
    if held > micros(LOST_US) {
        LOST.add(held);
    }
    let_go.set(now());
    lock.give(&turn);
    if part.timer_is_due {
        set!("cntv_ctl_el0", 0);
    }
}

/// A piece for each vCPU, and how many go round at once.
static MAIL: [Line; 14] = [const { Line::new() }; 14];
const AT_ONCE: u64 = 4;
/// How many of these found no piece left to hand on. With the last one the round is over.
static ENDED: Line = Line::new();

/// As threads that wake each other: who has a piece does it, wakes another vCPU with the next one, and sleeps. A kernel's scheduler has its lock
/// for each of these steps.
fn hand_on(part: &Part) {
    let (me, all) = (number(), OTHERS.get() + 1);
    let mut chance = me as u64 * 7919 + now();
    if me == 0 {
        for (to, mail) in MAIL.iter().enumerate().take(AT_ONCE as usize) {
            mail.add(1);
            send(1, 1 << to);
        }
    }
    loop {
        while MAIL[me].take_one() {
            under(part);
            work(2 * PIECE);
            chance = chance
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let to = (me as u64 + 1 + (chance >> 33) % (all - 1)) % all;
            under(part);
            if LEFT.take_one() {
                MAIL[to as usize].add(1);
                send(1, 1 << to);
                under(part);
            } else if ENDED.add_one() == AT_ONCE {
                send(1, (1 << all) - 1);
            }
        }
        if ENDED.get() == AT_ONCE {
            return;
        }
        sleep(now() + micros(100_000));
    }
}

pub(crate) fn run(cpus: u64) {
    OTHERS.set(cpus - 1);
    gic::start();
    join();
    together(cpus);
    THROUGH.wait_for(|through| through == cpus - 1);
    let hz = u128::from(read!("cntfrq_el0"));
    let ns = |ticks: u64| u128::from(ticks) * 1_000_000_000 / hz;
    let mut count = 0;
    for (which, part) in (0..).zip(&PARTS) {
        let name = part.name;
        let mut took = [0; ROUNDS];
        let mut rounds = 0;
        let mut end = u64::MAX;
        say!("begin a round, {name}");
        for which_round in 0..WARM + ROUNDS {
            if which_round == WARM {
                for line in [&WAITS, &WAITED, &HANDED, &HANDED_MOST, &LOST] {
                    line.set(0);
                }
                end = now() + micros(SECONDS * 1_000_000);
            }
            if now() > end {
                break;
            }
            let until = now() + micros(REST_US);
            while now() < until {
                sleep(until);
            }
            LEFT.set(PIECES);
            THROUGH.set(0);
            ENDED.set(0);
            count += 1;
            let begun = now();
            ROUND.set(count << 3 | which);
            send(1, (1 << cpus) - 2);
            round(part);
            while THROUGH.get() != cpus - 1 {
                sleep(now() + micros(1_000));
            }
            if which_round >= WARM {
                took[rounds] = now() - begun;
                rounds += 1;
            }
        }
        say!("end {rounds}");
        let took = &mut took[..rounds];
        took.sort_unstable();
        for (which, at) in [
            ("the middle one", rounds / 2),
            ("all but a tenth", rounds - 1 - rounds / 10),
            ("the last", rounds - 1),
        ] {
            say!("{name}, a round, {which}: {} ns", ns(took[at]));
        }
        let waits = WAITS.get();
        say!("# {waits} of {} had to wait", rounds as u64 * PIECES);
        say!("{name}, a wait: {} ns", ns(WAITED.get() / waits.max(1)));
        say!(
            "{name}, from one to the next: {} ns",
            ns(HANDED.get() / waits.max(1))
        );
        say!(
            "{name}, holders without a CPU, of a round: {} ns",
            ns(LOST.get() / rounds as u64)
        );
        say!(
            "{name}, from one to the next at most: {} ns",
            ns(HANDED_MOST.get())
        );
    }
    ROUND.set(OVER);
    send(1, (1 << cpus) - 2);
}

pub(crate) fn other() -> ! {
    join();
    THROUGH.add(1);
    let mut last = 0;
    loop {
        let this = ROUND.get();
        if this == OVER {
            cpu_off();
        }
        if this == last {
            sleep(now() + micros(100_000));
            continue;
        }
        last = this;
        round(&PARTS[(this & 7) as usize]);
        THROUGH.add(1);
        send(1, 1);
    }
}
