//! Sleeps that the vCPU's own timer ends, and nothing else.
//!
//! A kernel without work sets its timer and sleeps, and most of its sleeps end by that alone. One vCPU does so in every way there is, by either
//! timer, between waits of all lengths, as a machine may watch for some time before it sleeps and go by how long the last waits were. The
//! other vCPU never sleeps. It sends nothing, and says so if a sleep doesn't end.
//!
//! **Choices.** No duration is told, as a machine may be late, but none may be later than 3 seconds, and none early. Each way to sleep may end at any time
//! for nothing, and is asked for again then.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::exclusives::{AWAIT_KICK, kicks};
use crate::cpu::{Frame, hook};
use crate::gic::{self, ENABLE, NONE, PHYSICAL, VIRTUAL, acknowledge, end, mark, open};
use crate::programs::now;
use crate::psci::{CPU_SUSPEND, call, cpu_off, off};

/// What takes so many seconds never comes.
const NEVER: u64 = 3;
const ROUNDS: usize = 5;
/// When the timer comes, in microseconds: often soon, so that the next wait seems to be a short one, and then late.
const AFTER_US: [u64; 13] = [
    40, 40, 40, 40, 40, 5_000, 300, 300, 300, 1, 10_000, 40, 1_000,
];

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Wfi,
    /// PSCI's CPU_SUSPEND.
    Suspend,
    /// The call for a kick, which never comes. An interrupt ends it only if it is let in.
    Kick,
}

const WAYS: [(Way, bool, &str); 5] = [
    (Way::Wfi, false, "wfi, masked"),
    (Way::Wfi, true, "wfi, let in"),
    (Way::Suspend, false, "cpu_suspend, masked"),
    (Way::Suspend, true, "cpu_suspend, let in"),
    (Way::Kick, true, "a wait for a kick, let in"),
];
const TIMERS: [(u64, &str); 2] = [(VIRTUAL, "virtual"), (PHYSICAL, "physical")];

/// How many sleeps are over, and how many of them were before their time.
static OVER: AtomicU64 = AtomicU64::new(0);
static EARLY: AtomicU64 = AtomicU64::new(0);
/// How many interrupts the sleeper has taken.
static TAKEN: AtomicU64 = AtomicU64::new(0);

/// The number of ticks in so many microseconds.
fn us(us: u64) -> u64 {
    us * read!("cntfrq_el0") / 1_000_000
}

pub(crate) fn run() {
    gic::start();
    gic::join();
    say!("# this machine has the call for a kick: {}", kicks());
    crate::psci::start(1);
    let mut sleep = 0;
    for (_, timer) in TIMERS {
        for (_, _, way) in WAYS {
            for after in (0..ROUNDS).flat_map(|_| AFTER_US) {
                sleep += 1;
                let from = now();
                while OVER.load(SeqCst) < sleep {
                    if now() - from > us(NEVER * 1_000_000) {
                        say!("{way}, the {timer} timer in {after} us: it never ends");
                        off();
                    }
                    spin_loop();
                }
            }
            say!(
                "{way}, by the {timer} timer: too early {}",
                EARLY.load(SeqCst)
            );
        }
    }
}

pub(crate) fn other() -> ! {
    gic::join();
    hook(Some(raised));
    let has_call = kicks();
    let mut sleep = 0;
    for (timer, _) in TIMERS {
        mark(ENABLE, timer);
        for (way, is_let_in, _) in WAYS {
            let way = if has_call || way != Way::Kick {
                way
            } else {
                Way::Wfi
            };
            for after in (0..ROUNDS).flat_map(|_| AFTER_US) {
                let taken = TAKEN.load(SeqCst);
                let at = clock(timer) + us(after);
                set(timer, at);
                if is_let_in {
                    // SAFETY: the handler keeps all registers.
                    unsafe { asm!("msr daifclr, #3") };
                    while TAKEN.load(SeqCst) == taken {
                        rest(way);
                    }
                    // SAFETY: masks them again.
                    unsafe { asm!("msr daifset, #3") };
                } else {
                    while gic::waiting().0 == 0 {
                        rest(way);
                    }
                }
                EARLY.store(EARLY.load(SeqCst) + u64::from(clock(timer) < at), SeqCst);
                while TAKEN.load(SeqCst) == taken {
                    open();
                }
                switch_off(timer);
                sleep += 1;
                OVER.store(sleep, SeqCst);
            }
        }
    }
    cpu_off()
}

fn rest(way: Way) {
    match way {
        // SAFETY: only waits.
        Way::Wfi => unsafe { asm!("wfi") },
        Way::Suspend => _ = call(CPU_SUSPEND, [0; 3]),
        Way::Kick => _ = call(AWAIT_KICK, [0; 3]),
    }
}

/// The counter by which a timer goes.
fn clock(timer: u64) -> u64 {
    // SAFETY: only waits, so that the counter isn't read before.
    unsafe { asm!("isb") };
    if timer == VIRTUAL {
        now()
    } else {
        read!("cntpct_el0")
    }
}

fn set(timer: u64, at: u64) {
    if timer == VIRTUAL {
        set!("cntv_cval_el0", at);
        set!("cntv_ctl_el0", 1);
    } else {
        set!("cntp_cval_el0", at);
        set!("cntp_ctl_el0", 1);
    }
}

fn switch_off(timer: u64) {
    if timer == VIRTUAL {
        set!("cntv_ctl_el0", 0);
    } else {
        set!("cntp_ctl_el0", 0);
    }
}

/// The timer goes on: an interrupt that was taken between the last look and the sleep would leave that without an end.
fn raised(frame: &mut Frame) {
    if frame.vector != 0x280 {
        say!("unexpected: {frame:x?}");
        off();
    }
    let interrupt = acknowledge();
    if interrupt >= NONE {
        return;
    }
    set(interrupt, clock(interrupt) + us(1_000));
    TAKEN.store(TAKEN.load(SeqCst) + 1, SeqCst);
    end(interrupt);
}
