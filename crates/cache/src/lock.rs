//! A spin lock. It is held for short, bounded work alone, never while waiting for another vCPU, and
//! in the monitor with interrupts off (docs/interfaces.md, rule 5).

#[cfg(test)]
extern crate std;

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};

use regret::locks::{Holder, Wait};

use crate::orders::step;

/// How vCPUs wait for each other.
#[derive(Clone, Copy)]
pub struct Waits {
    /// The name of the vCPU that asks, which is not 0.
    pub name: fn() -> u32,
    /// One turn of a wait for the vCPU that has this name. For 0 nobody knows which it is.
    pub pause: fn(u32),
}

impl Waits {
    /// As if each had a CPU of its own.
    pub(crate) const SPINNING: Waits = Waits {
        name: || 1,
        pause: |_| core::hint::spin_loop(),
    };
}

pub(crate) struct Lock<T> {
    /// The name of who has it, or 0. So whoever waits can look whether that one has a CPU, and spins if it has: it will be done
    /// in a moment, whatever becomes of the others.
    held: Line<AtomicU32>,
    /// How many wait for it, and how often one that waited has had it.
    waiting: Line<AtomicU32>,
    had: AtomicU32,
    waits: Waits,
    holder: Holder,
    #[cfg(test)]
    pub(crate) watch: watch::Watch,
    value: UnsafeCell<T>,
}

/// The longest hold of a lock and the longest wait for it, and where it was taken.
#[cfg(test)]
pub(crate) mod watch {
    use core::panic::Location;
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use super::std::sync::Mutex;
    use super::std::time::{Duration, Instant};

    type Longest = (Duration, Option<&'static Location<'static>>);

    pub(crate) struct Watch {
        is_on: AtomicBool,
        now: Mutex<Option<(Instant, &'static Location<'static>)>>,
        longest: Mutex<[Longest; 2]>,
        times: AtomicU64,
    }

    impl Watch {
        pub(super) const fn new() -> Watch {
            Watch {
                is_on: AtomicBool::new(false),
                now: Mutex::new(None),
                longest: Mutex::new([(Duration::ZERO, None); 2]),
                times: AtomicU64::new(0),
            }
        }

        pub(crate) fn start(&self) {
            self.is_on.store(true, Ordering::Relaxed);
        }

        /// The longest hold and the longest wait since the start.
        pub(crate) fn stop(&self) -> (Longest, Longest) {
            self.is_on.store(false, Ordering::Relaxed);
            let [held, waited] = *self.longest.lock().unwrap();
            (held, waited)
        }

        /// How often somebody has had the lock.
        pub(crate) fn times(&self) -> u64 {
            self.times.load(Ordering::Relaxed)
        }

        fn note(&self, which: usize, since: Instant, at: &'static Location<'static>) {
            let took = since.elapsed();
            let longest = &mut self.longest.lock().unwrap()[which];
            if took > longest.0 {
                *longest = (took, Some(at));
            }
        }

        #[track_caller]
        pub(super) fn waited(&self, since: Instant) {
            if self.is_on.load(Ordering::Relaxed) {
                self.note(1, since, Location::caller());
            }
        }

        #[track_caller]
        pub(super) fn taken(&self) {
            let (is_on, now) = (self.is_on.load(Ordering::Relaxed), Instant::now());
            *self.now.lock().unwrap() = is_on.then_some((now, Location::caller()));
            self.times.fetch_add(1, Ordering::Relaxed);
        }

        pub(super) fn given(&self) {
            if let Some((since, at)) = self.now.lock().unwrap().take() {
                self.note(0, since, at);
            }
        }
    }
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
            held: Line(AtomicU32::new(0)),
            waiting: Line(AtomicU32::new(0)),
            had: AtomicU32::new(0),
            waits: Waits::SPINNING,
            holder: Holder::new(),
            #[cfg(test)]
            watch: watch::Watch::new(),
            value: UnsafeCell::new(value),
        }
    }

    /// From now on it is for vCPUs that wait so.
    pub(crate) fn wait_by(&mut self, waits: Waits) {
        self.waits = waits;
    }

    /// How its vCPUs wait.
    pub(crate) fn waits(&self) -> Waits {
        self.waits
    }

    fn take(&self, waits: Waits) -> bool {
        let (name, done) = ((waits.name)(), Ordering::Acquire);
        let taken = self
            .held
            .0
            .compare_exchange(0, name, done, Ordering::Relaxed);
        taken.is_ok()
    }

    /// `None`: somebody has it.
    #[cfg_attr(any(test, feature = "counts"), track_caller)]
    pub(crate) fn try_lock(&self) -> Option<Guard<'_, T>> {
        step();
        let free = self.held.0.load(Ordering::Relaxed) == 0;
        if !free || !self.take(self.waits) {
            return None;
        }
        self.holder.takes();
        Some(Guard(self))
    }

    /// For a vCPU that has nothing to do: whoever has the lock may stand still for a second, as the host reads a page of the monitor's from
    /// its disk, and that vCPU's own timer is not to wait for that. `None`: it was held for longer than it is by whoever runs.
    #[cfg_attr(any(test, feature = "counts"), track_caller)]
    pub(crate) fn lock_soon(&self) -> Option<Guard<'_, T>> {
        /// Tens of microseconds, or some naps if the holder has no CPU.
        const PAUSES: usize = 1000;
        let first = self.try_lock();
        if first.is_some() {
            return first;
        }
        let wait = self.holder.waits();
        self.waiting.0.fetch_add(1, Ordering::Relaxed);
        let mut found = None;
        for _ in 0..PAUSES {
            (self.waits.pause)(self.held.0.load(Ordering::Relaxed));
            found = self.try_lock();
            if found.is_some() {
                self.had.fetch_add(1, Ordering::Relaxed);
                break;
            }
        }
        self.waiting.0.fetch_sub(1, Ordering::Relaxed);
        wait.ends();
        found
    }

    #[cfg_attr(any(test, feature = "counts"), track_caller)]
    pub(crate) fn lock(&self) -> Guard<'_, T> {
        self.lock_by(self.waits)
    }

    /// The same for whoever knows better than the lock how vCPUs wait.
    #[cfg_attr(any(test, feature = "counts"), track_caller)]
    pub(crate) fn lock_by(&self, waits: Waits) -> Guard<'_, T> {
        step();
        if !self.take(waits) {
            #[cfg(test)]
            let since = std::time::Instant::now();
            let wait = self.holder.waits();
            self.wait(waits);
            wait.ends();
            #[cfg(test)]
            self.watch.waited(since);
        }
        self.holder.takes();
        #[cfg(test)]
        self.watch.taken();
        Guard(self)
    }

    /// How often one that waited for it has had it.
    pub(crate) fn waited(&self) -> u64 {
        self.had.load(Ordering::Relaxed).into()
    }

    /// How many wait for it now.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> u32 {
        self.waiting.0.load(Ordering::Relaxed)
    }

    /// A wait until others have had it. By its own place here, not that of whoever [gives way](Guard::give_way).
    fn leaves(&self) -> Wait {
        self.holder.waits()
    }

    fn wait(&self, waits: Waits) {
        self.waiting.0.fetch_add(1, Ordering::Relaxed);
        loop {
            match self.held.0.load(Ordering::Relaxed) {
                0 if self.take(waits) => break,
                0 => core::hint::spin_loop(),
                holder => (waits.pause)(holder),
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
    /// Whether somebody waits for it now.
    pub(crate) fn is_wanted(&self) -> bool {
        self.0.waiting.0.load(Ordering::Relaxed) != 0
    }

    /// Lets one of those have the lock who wait for it, if any do. Giving it up for a moment would not do that: the
    /// CPU that had it is nearly always the first to have it again, and one that naps between two looks at it
    /// never sees it free.
    #[cfg_attr(any(test, feature = "counts"), track_caller)]
    pub(crate) fn give_way(self) -> Guard<'a, T> {
        let lock = self.0;
        let had = lock.had.load(Ordering::Relaxed);
        drop(self);
        let wait = lock.leaves();
        for _ in 0..LEFT {
            if lock.waiting.0.load(Ordering::Relaxed) == 0
                || lock.had.load(Ordering::Relaxed) != had
            {
                break;
            }
            (lock.waits.pause)(lock.held.0.load(Ordering::Relaxed));
        }
        wait.ends();
        // What others do in between is what the tests are about.
        #[cfg(test)]
        std::thread::yield_now();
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
        #[cfg(test)]
        self.0.watch.given();
        self.0.held.0.store(0, Ordering::Release);
        step();
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use core::cell::Cell;
    use core::sync::atomic::AtomicBool;
    use std::thread::{scope, yield_now};

    use super::*;

    std::thread_local!(static NAME: Cell<u32> = const { Cell::new(1) });

    #[test]
    fn one_that_naps_while_it_waits_gets_the_lock_at_the_first_chance() {
        const WAITER: u32 = 2;
        // The waiter sleeps until the one that gives way has paused three times, and that one's pause then lasts until the
        // waiter has had the lock: as naps of one length do, but by order and not by time.
        static ASLEEP: AtomicBool = AtomicBool::new(false);
        static AWAKE: AtomicBool = AtomicBool::new(false);
        static HAD: AtomicBool = AtomicBool::new(false);
        static PAUSES: AtomicU32 = AtomicU32::new(0);
        fn until(is: &AtomicBool) {
            while !is.load(Ordering::Relaxed) {
                yield_now();
            }
        }
        let mut lock = Lock::new(0);
        lock.wait_by(Waits {
            name: || NAME.get(),
            pause: |_| {
                if NAME.get() == WAITER {
                    ASLEEP.store(true, Ordering::Relaxed);
                    until(&AWAKE);
                } else if PAUSES.fetch_add(1, Ordering::Relaxed) == 2 {
                    AWAKE.store(true, Ordering::Relaxed);
                    until(&HAD);
                }
            },
        });
        scope(|scope| {
            let mut held = lock.lock();
            scope.spawn(|| {
                NAME.set(WAITER);
                *lock.lock() += 1;
                HAD.store(true, Ordering::Relaxed);
            });
            until(&ASLEEP);
            held = held.give_way();
            let had = *held;
            // One that slept through its chance is not to hold up the test.
            AWAKE.store(true, Ordering::Relaxed);
            drop(held);
            assert_eq!(had, 1);
        });
    }

    #[test]
    fn who_wants_it_soon_goes_on_without_it_where_its_holder_stands_still() {
        static PAUSES: AtomicU32 = AtomicU32::new(0);
        let waits = Waits {
            name: || 1,
            pause: |holder| _ = PAUSES.fetch_add(holder, Ordering::Relaxed),
        };
        let mut lock = Lock::new(5);
        lock.wait_by(waits);
        let held = lock.lock();
        assert!(lock.lock_soon().is_none());
        assert_eq!(PAUSES.load(Ordering::Relaxed), 1000);
        // Nobody gives way for it any more.
        assert!(!held.is_wanted() && lock.waiting() == 0);
        drop(held);
        assert_eq!(lock.lock_soon().map(|held| *held), Some(5));
    }

    #[test]
    fn who_wants_it_soon_waits_for_one_that_is_about_to_be_done() {
        static SEEN: AtomicBool = AtomicBool::new(false);
        let waits = Waits {
            name: || 1,
            pause: |_| {
                SEEN.store(true, Ordering::Relaxed);
                yield_now();
            },
        };
        let mut lock = Lock::new(());
        lock.wait_by(waits);
        scope(|scope| {
            let held = lock.lock();
            let waiter = scope.spawn(|| {
                // How long the other thread is without a CPU is not for the lock to know.
                while lock.lock_soon().is_none() {}
            });
            while !SEEN.load(Ordering::Relaxed) {
                yield_now();
            }
            assert!(held.is_wanted());
            drop(held);
            waiter.join().unwrap();
        });
        assert_eq!(lock.waiting(), 0);
    }

    #[test]
    fn who_waits_is_told_who_has_the_lock() {
        static HOLDER: AtomicU32 = AtomicU32::new(0);
        let mut lock = Lock::new(());
        lock.wait_by(Waits {
            name: || NAME.get(),
            pause: |holder| HOLDER.store(holder, Ordering::Relaxed),
        });
        NAME.set(7);
        let held = lock.lock();
        scope(|scope| {
            let waiter = scope.spawn(|| {
                NAME.set(9);
                drop(lock.lock());
            });
            while HOLDER.load(Ordering::Relaxed) == 0 {
                yield_now();
            }
            assert!(lock.try_lock().is_none());
            drop(held);
            waiter.join().unwrap();
        });
        assert_eq!(HOLDER.load(Ordering::Relaxed), 7);
        assert!(lock.try_lock().is_some());
    }
}
