//! A spin lock, and a value that is set once. Interrupts are off wherever the monitor holds one, so its holder is never the vCPU that waits.
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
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

/// A value the start leaves for everyone.
pub(crate) struct Once<T> {
    state: AtomicU32,
    value: UnsafeCell<MaybeUninit<T>>,
}

const SETTING: u32 = 1;
const SET: u32 = 2;

// SAFETY: written by one vCPU before `SET`, and only read after it.
unsafe impl<T: Send + Sync> Sync for Once<T> {}

impl<T> Once<T> {
    pub(crate) const fn new() -> Self {
        Once {
            state: AtomicU32::new(0),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    pub(crate) fn set(&self, value: T) {
        assert!(
            self.state.swap(SETTING, AcqRel) == 0,
            "a value of the start is set twice"
        );
        // SAFETY: nobody else gets here, and nobody reads it before `SET`.
        unsafe { self.value.get().write(MaybeUninit::new(value)) };
        self.state.store(SET, Release);
    }

    pub(crate) fn get(&self) -> &T {
        assert!(
            self.state.load(Acquire) == SET,
            "a value of the start is asked for too early"
        );
        // SAFETY: nobody writes it again.
        let value = unsafe { &*self.value.get() };
        // SAFETY: it is written.
        unsafe { value.assume_init_ref() }
    }
}
