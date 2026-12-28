//! A kernel's lock as macOS's has it, which its waiters get in the order in which they came, and what vCPUs do beside it: work, and sleep.
//!
//! macOS's kernel waits for its locks in two ways. Those that know of a hypervisor's service do some 100 `wfe` and sleep until the
//! holder kicks them. All others go on with `wfe`, and in a login these are most.
use core::arch::asm;
use core::hint::black_box;
use core::sync::atomic::{AtomicU32, Ordering::*};

use super::common::Line;
use crate::gic::{self, NONE, VIRTUAL, acknowledge, end};
use crate::psci::call;
use crate::start::number;

/// How many vCPUs a case with such a lock has at most.
const CPUS: usize = 14;
/// What each vCPU waits to be kicked for, or 0.
static AWAITS: [Line; CPUS] = [const { Line::new() }; CPUS];

#[repr(C, align(128))]
pub(super) struct Lock {
    next: AtomicU32,
    now: AtomicU32,
    /// Whether waiters sleep until they are kicked.
    kicks: bool,
}

/// What it takes to [give](Lock::give) a lock back.
pub(super) struct Turn {
    ticket: u32,
    pub(super) waited: bool,
}

impl Lock {
    pub(super) const fn new(kicks: bool) -> Lock {
        Lock {
            next: AtomicU32::new(0),
            now: AtomicU32::new(0),
            kicks,
        }
    }

    /// Calls `looked` after each look that found it taken, and says whether this vCPU has slept since the last one.
    pub(super) fn take(&self, mut looked: impl FnMut(bool)) -> Turn {
        const SPINS: u32 = 100;
        let ticket = self.next.fetch_add(1, SeqCst);
        let (mut spins, mut waited) = (0, false);
        while !comes(&self.now, ticket) {
            looked(false);
            spins += 1;
            waited = true;
            if self.kicks && spins >= SPINS {
                let own = &AWAITS[number()];
                own.set(self.name(ticket));
                if self.now.load(SeqCst) != ticket {
                    call(0xc300_0005, [0; 3]);
                }
                own.set(0);
                // From the beginning, as macOS does.
                spins = 0;
                looked(true);
            }
        }
        Turn { ticket, waited }
    }

    pub(super) fn give(&self, turn: &Turn) {
        let next = turn.ticket.wrapping_add(1);
        self.now.store(next, SeqCst);
        if self.kicks {
            let wanted = self.name(next);
            for (cpu, _) in (0..).zip(&AWAITS).filter(|(_, its)| its.get() == wanted) {
                call(0xc300_0006, [cpu, 0, 0]);
            }
        }
    }

    /// What a vCPU waits to be kicked for, which is never 0: a lock's own address is in no other's, and a ticket is soon over.
    fn name(&self, ticket: u32) -> u64 {
        (&raw const *self as u64) << 32 | u64::from(ticket)
    }
}

/// Looks once whether it is this ticket's turn, and waits a `wfe` if not.
fn comes(now: &AtomicU32, ticket: u32) -> bool {
    let is: u32;
    // SAFETY: reads a word that `now` borrows, and waits for no longer than a machine lets a `wfe` last.
    unsafe {
        asm!("ldaxr {is:w}, [{at}]", "cmp {is:w}, {ticket:w}", "b.eq 2f", "wfe", "2:", "clrex",
            is = out(reg) is, at = in(reg) now.as_ptr(), ticket = in(reg) ticket, options(nostack))
    };
    is == ticket
}

/// So many turns that each wait for the one before.
pub(super) fn work(turns: u64) {
    let mut x = turns | 1;
    for _ in 0..turns {
        x = x.wrapping_mul(0x5851_f42d_4c95_7f2d) ^ 1;
    }
    black_box(x);
}

pub(super) fn micros(us: u64) -> u64 {
    us * read!("cntfrq_el0") / 1_000_000
}

/// Sleeps until there is an interrupt, `until` at the latest, and ends those that wait.
pub(super) fn sleep(until: u64) {
    set!("cntv_cval_el0", until);
    set!("cntv_ctl_el0", 1);
    // SAFETY: interrupts are masked, so one that waits only ends it.
    unsafe { asm!("dsb sy", "wfi") };
    set!("cntv_ctl_el0", 0);
    loop {
        let taken = acknowledge();
        if taken >= NONE {
            return;
        }
        end(taken);
    }
}

pub(super) fn join() {
    gic::join();
    gic::mark(gic::ENABLE, VIRTUAL);
}
