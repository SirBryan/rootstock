//! A vCPU that sleeps until another one has something for it: from the send to the first instruction behind the `wfi`.
//!
//! Most of that is the host's, which has to run the vCPU's thread again. What the monitor adds is the way in and out,
//! through code and data that the sleep has let go cold. The parts `at once` have that alone: the interrupt waits already,
//! so that nobody sleeps, and before the cold ones as much memory is read as the CPU's own caches hold.
use core::arch::asm;
use core::hint::{black_box, spin_loop};
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::{Samples, now};
use crate::gic::{self, NONE, acknowledge, end, send};
use crate::mmu::fresh;

/// More than the second cache of any CPU that this is for.
const CACHES: u64 = 4 << 20;
/// The round for which the other vCPU is about to sleep.
static ASLEEP: AtomicU64 = AtomicU64::new(0);
static WOKE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn run() {
    gic::start();
    gic::join();
    let memory = fresh(CACHES >> 14);
    for (name, reads) in [("at once, warm", 0), ("at once, cold", CACHES)] {
        let once = || {
            for at in (memory..memory + reads).step_by(64) {
                // SAFETY: memory of ours.
                black_box(unsafe { (at as *const u64).read_volatile() });
            }
            send(8, 1);
            let since = now();
            // SAFETY: interrupts are masked, so the one that waits only ends it.
            unsafe { asm!("wfi") };
            let took = now() - since;
            take();
            took
        };
        once();
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            samples.add(once(), 1);
        }
        samples.tell();
    }
    crate::psci::start(1);
    let mut round = 0;
    let gaps = [
        ("after 20 us", 20, false),
        ("after 200 us", 200, false),
        ("after 1 ms", 1_000, false),
        ("after 5 ms", 5_000, false),
        ("the send alone, after 1 ms", 1_000, true),
    ];
    for (name, gap, alone) in gaps {
        let mut once = || {
            round += 1;
            while ASLEEP.load(SeqCst) != round {
                spin_loop();
            }
            let since = now();
            while now() - since < gap * read!("cntfrq_el0") / 1_000_000 {
                spin_loop();
            }
            WOKE.store(0, SeqCst);
            let sent = now();
            send(8, 2);
            let went = now();
            while WOKE.load(SeqCst) == 0 {
                spin_loop();
            }
            if alone {
                went - sent
            } else {
                WOKE.load(SeqCst) - sent
            }
        };
        once();
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            samples.add(once(), 1);
        }
        samples.tell();
    }
}

/// Whether there was an interrupt, which is over then.
fn take() -> bool {
    let taken = acknowledge();
    if taken < NONE {
        end(taken);
    }
    taken < NONE
}

pub(crate) fn other() -> ! {
    gic::join();
    let mut round = 0;
    loop {
        round += 1;
        ASLEEP.store(round, SeqCst);
        loop {
            // SAFETY: interrupts are masked, so one that waits ends it and is taken below.
            unsafe { asm!("wfi") };
            let at = now();
            if take() {
                WOKE.store(at, SeqCst);
                break;
            }
        }
    }
}
