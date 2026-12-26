//! A spin lock. It is held for short, bounded work alone, never while waiting for another vCPU, and
//! in the monitor with interrupts off (docs/interfaces.md, rule 5).

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::orders::step;

pub(crate) struct Lock<T> {
    held: Line<AtomicBool>,
    /// How many wait for it, and how often one that waited has had it.
    waiting: Line<AtomicU32>,
    had: AtomicU32,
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
            waiting: Line(AtomicU32::new(0)),
            had: AtomicU32::new(0),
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

    /// `None`: somebody has it.
    pub(crate) fn try_lock(&self) -> Option<Guard<'_, T>> {
        step();
        let free = !self.held.0.load(Ordering::Relaxed);
        (free && !self.held.0.swap(true, Ordering::Acquire)).then(|| Guard(self))
    }

    pub(crate) fn lock(&self) -> Guard<'_, T> {
        step();
        if self.held.0.swap(true, Ordering::Acquire) {
            self.wait();
        }
        Guard(self)
    }

    fn wait(&self) {
        self.waiting.0.fetch_add(1, Ordering::Relaxed);
        loop {
            while self.held.0.load(Ordering::Relaxed) {
                self.pause();
            }
            if !self.held.0.swap(true, Ordering::Acquire) {
                break;
            }
        }
        self.waiting.0.fetch_sub(1, Ordering::Relaxed);
        self.had.fetch_add(1, Ordering::Relaxed);
    }
}

/// For how many turns of a waiting loop the lock is left to those who wait for it: some microseconds. Where waiters nap
/// between two turns, so does the one that gives way, and more often than they have to wake.
const LEFT: usize = 64;

impl<'a, T> Guard<'a, T> {
    /// Lets one of those have the lock who wait for it, if any do. Giving it up for a moment would not do that: the
    /// CPU that had it is nearly always the first to have it again, and one that naps between two looks at it
    /// never sees it free.
    pub(crate) fn give_way(self) -> Guard<'a, T> {
        let lock = self.0;
        let had = lock.had.load(Ordering::Relaxed);
        drop(self);
        for _ in 0..LEFT {
            if lock.waiting.0.load(Ordering::Relaxed) == 0
                || lock.had.load(Ordering::Relaxed) != had
            {
                break;
            }
            lock.pause();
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

#[cfg(test)]
mod tests {
    extern crate std;

    use core::time::Duration;
    use std::thread::{scope, sleep, yield_now};

    use super::*;

    #[test]
    fn one_that_naps_while_it_waits_gets_the_lock_at_the_first_chance() {
        let lock = Lock::new(0).waiting_by(|| sleep(Duration::from_micros(20)));
        scope(|scope| {
            for _ in 0..20 {
                let mut held = lock.lock();
                let before = *held;
                let waiter = scope.spawn(|| *lock.lock() += 1);
                while lock.waiting.0.load(Ordering::Relaxed) == 0 {
                    yield_now();
                }
                held = held.give_way();
                assert_eq!(*held, before + 1);
                drop(held);
                waiter.join().unwrap();
            }
        });
    }
}
