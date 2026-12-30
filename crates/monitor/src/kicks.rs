//! Kicks, by which macOS's kernel gives a lock on: who waits for one sleeps until whoever had it kicks him.
use core::sync::atomic::{AtomicU8, Ordering::SeqCst};

use crate::lock::step;

const NOTHING: u8 = 0;
const KICKED: u8 = 1;
const WAITS: u8 = 2;

/// Whether a vCPU has been kicked, or waits until it is.
pub(crate) struct Kick(AtomicU8);

impl Kick {
    pub(crate) const fn new() -> Kick {
        Kick(AtomicU8::new(NOTHING))
    }

    /// Whether it has a kick that it hasn't had.
    pub(crate) fn is_there(&self) -> bool {
        step();
        self.0.load(SeqCst) == KICKED
    }

    /// For a vCPU that hasn't begun.
    pub(crate) fn set(&self, is_there: bool) {
        self.0
            .store(if is_there { KICKED } else { NOTHING }, SeqCst);
    }

    /// Kicks it. Whether it waits, and so has to be called.
    #[must_use]
    pub(crate) fn kick(&self) -> bool {
        step();
        self.0.swap(KICKED, SeqCst) == WAITS
    }

    /// The vCPU begins to wait. `false`: it has been kicked already.
    pub(crate) fn begins(&self) -> bool {
        step();
        self.0
            .compare_exchange(NOTHING, WAITS, SeqCst, SeqCst)
            .is_ok()
    }

    /// The wait is over, and the kernel is to look at its lock. If a kick has come, it has had that now.
    pub(crate) fn ends(&self) {
        step();
        self.0.store(NOTHING, SeqCst);
    }
}
