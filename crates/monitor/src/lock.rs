//! A spin lock. Interrupts are off wherever the monitor holds one, so its holder is never the vCPU that waits.
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering::*};

/// Taken in the order asked for, so that no vCPU starves.
pub(crate) struct Lock<T> {
    next: AtomicU32,
    now: AtomicU32,
    value: UnsafeCell<T>,
}

// SAFETY: the value is reached through `Held` alone, and one vCPU at a time has that.
unsafe impl<T: Send> Sync for Lock<T> {}

pub(crate) struct Held<'a, T>(&'a Lock<T>);

impl<T> Lock<T> {
    pub(crate) const fn new(value: T) -> Self {
        Lock {
            next: AtomicU32::new(0),
            now: AtomicU32::new(0),
            value: UnsafeCell::new(value),
        }
    }

    pub(crate) fn lock(&self) -> Held<'_, T> {
        let ticket = self.next.fetch_add(1, Relaxed);
        while self.now.load(Acquire) != ticket {
            core::hint::spin_loop();
        }
        Held(self)
    }

    /// Whether some vCPU holds it at this moment.
    pub(crate) fn held(&self) -> bool {
        self.now.load(Relaxed) != self.next.load(Relaxed)
    }
}

impl<T> Deref for Held<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this vCPU holds the lock.
        unsafe { &*self.0.value.get() }
    }
}

impl<T> DerefMut for Held<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this vCPU holds the lock.
        unsafe { &mut *self.0.value.get() }
    }
}

impl<T> Drop for Held<'_, T> {
    fn drop(&mut self) {
        self.0.now.fetch_add(1, Release);
    }
}
