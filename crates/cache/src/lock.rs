//! A spin lock. It is held for short, bounded work alone, never while waiting for another vCPU, and
//! in the monitor with interrupts off (docs/interfaces.md, rule 5).

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::orders::step;

pub(crate) struct Lock<T> {
    held: Line<AtomicBool>,
    pause: fn(),
    value: UnsafeCell<T>,
}

/// Something with a cache line of its own, so that whoever waits for it takes none that its neighbours
/// are on.
#[repr(align(64))]
pub(crate) struct Line<T>(pub(crate) T);

// SAFETY: `held` lets one guard exist at a time, so the value is only ever used by one thread.
unsafe impl<T: Send> Sync for Lock<T> {}

pub(crate) struct Guard<'a, T>(&'a Lock<T>);

impl<T> Lock<T> {
    pub(crate) const fn new(value: T) -> Lock<T> {
        Lock {
            held: Line(AtomicBool::new(false)),
            pause: core::hint::spin_loop,
            value: UnsafeCell::new(value),
        }
    }

    /// The same lock, whose waiters call `pause` at each turn.
    pub(crate) fn waiting_by(self, pause: fn()) -> Lock<T> {
        Lock { pause, ..self }
    }

    /// One turn of waiting.
    pub(crate) fn pause(&self) {
        (self.pause)();
    }

    pub(crate) fn lock(&self) -> Guard<'_, T> {
        step();
        while self.held.0.swap(true, Ordering::Acquire) {
            while self.held.0.load(Ordering::Relaxed) {
                self.pause();
            }
        }
        Guard(self)
    }
}

/// How long the lock is left to others, in turns of a waiting loop: some tenths of a microsecond, in
/// which a free lock's cache line reaches every CPU that waits for it.
const LEFT: usize = 20;

impl<'a, T> Guard<'a, T> {
    /// Lets others have the lock for a while. Giving it up and taking it at once would not do that:
    /// the CPU that had it is nearly always the first to have it again.
    pub(crate) fn give_way(self) -> Guard<'a, T> {
        let lock = self.0;
        drop(self);
        for _ in 0..LEFT {
            core::hint::spin_loop();
        }
        // What others do in between is what the tests are about.
        #[cfg(test)]
        {
            extern crate std;
            std::thread::yield_now();
        }
        lock.lock()
    }
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this guard is the only one, and lends the value no longer than it lives.
        unsafe { &*self.0.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as in `deref`, and `self` is borrowed mutably.
        unsafe { &mut *self.0.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.0.held.0.store(false, Ordering::Release);
        step();
    }
}
