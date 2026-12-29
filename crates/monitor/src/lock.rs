//! A spin lock, and a value that is set once. Interrupts are off wherever the monitor holds one, so its holder is never the vCPU that waits.
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering::*};

use crate::patience;

/// Before what other vCPUs may see: a test says who goes on.
#[inline(always)]
pub(crate) fn step() {
    #[cfg(all(test, not(target_os = "none")))]
    crate::orders::step();
}

/// Whoever runs may take it, whatever the order they came in: were it kept for the next in a row, all would wait
/// whenever the host does not run that one.
pub(crate) struct Lock<T> {
    /// Its holder's [`patience::name`], or 0.
    holder: AtomicU32,
    place: regret::locks::Holder,
    value: UnsafeCell<T>,
}

// SAFETY: the value is reached through `Held` alone, and one vCPU at a time has that.
unsafe impl<T: Send> Sync for Lock<T> {}

pub(crate) struct Held<'a, T>(&'a Lock<T>);

impl<T> Lock<T> {
    pub(crate) const fn new(value: T) -> Self {
        Lock {
            holder: AtomicU32::new(0),
            place: regret::locks::Holder::new(),
            value: UnsafeCell::new(value),
        }
    }

    #[cfg_attr(feature = "counts", track_caller)]
    pub(crate) fn lock(&self) -> Held<'_, T> {
        let me = patience::name();
        step();
        if !self.take(me) {
            let wait = self.place.waits();
            self.wait(me);
            wait.ends();
        }
        self.place.takes();
        Held(self)
    }

    fn take(&self, me: u32) -> bool {
        let taken = self.holder.compare_exchange(0, me, Acquire, Relaxed);
        taken.is_ok()
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the lock is free, and a few of them come before the next try"
    )]
    #[cold]
    fn wait(&self, me: u32) {
        /// Pauses after a try that came too late, so that many waiters don't all try at each release.
        const MOST: u32 = 64;
        let mut pauses = 1;
        loop {
            match self.holder.load(Relaxed) {
                0 if self.take(me) => break,
                0 => {
                    (0..pauses).for_each(|_| core::hint::spin_loop());
                    pauses = MOST.min(pauses * 2);
                }
                holder => patience::pause_for_holder(holder),
            }
        }
    }

    /// Whether some vCPU holds it at this moment.
    pub(crate) fn held(&self) -> bool {
        self.holder.load(Relaxed) != 0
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
        self.0.holder.store(0, Release);
        step();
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
        let value = self.try_get();
        assert!(
            value.is_some(),
            "a value of the start is asked for too early"
        );
        // SAFETY: checked above.
        unsafe { value.unwrap_unchecked() }
    }

    /// `None`: nobody has set it yet.
    pub(crate) fn try_get(&self) -> Option<&T> {
        if self.state.load(Acquire) != SET {
            return None;
        }
        // SAFETY: nobody writes it again.
        let value = unsafe { &*self.value.get() };
        // SAFETY: it is written.
        Some(unsafe { value.assume_init_ref() })
    }
}
