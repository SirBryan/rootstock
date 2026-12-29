//! For tests that decide in which order the vCPUs take their steps: each is a thread, and one runs at a time. Whoever
//! is about to do what others may see, or to see what they did, asks first. Without the feature `orders`, nobody is
//! asked.

#[cfg(feature = "orders")]
mod asked {
    use core::sync::atomic::{AtomicPtr, Ordering};

    static ASKED: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

    static FEW: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

    /// Has every step ask `whom`, in all threads, for good, and whoever has two ways for few things and for many ask `few` how
    /// many are few.
    pub fn ask(whom: fn(), few: fn() -> usize) {
        FEW.store(few as *mut (), Ordering::Relaxed);
        ASKED.store(whom as *mut (), Ordering::Relaxed);
    }

    /// So many are few: `usual`, unless somebody is asked.
    pub(crate) fn few(usual: usize) -> usize {
        let whom = FEW.load(Ordering::Relaxed);
        if whom.is_null() {
            return usual;
        }
        // SAFETY: `ask` stored a function of this type, and nothing else is ever stored.
        let whom: fn() -> usize = unsafe { core::mem::transmute(whom) };
        whom()
    }

    pub(crate) fn is_asked() -> bool {
        !ASKED.load(Ordering::Relaxed).is_null()
    }

    /// How many places a table gets that has `usual` of them: enough for any history. A new cache is made for each of some million orders, and
    /// to clear and give back the usual tables took a sixth of an order's time.
    pub(crate) fn room(usual: usize) -> usize {
        if is_asked() {
            usual.min(1 << 10)
        } else {
            usual
        }
    }

    pub(crate) fn step() {
        let whom = ASKED.load(Ordering::Relaxed);
        if !whom.is_null() {
            // SAFETY: `ask` stored a function of this type, and nothing else is ever stored.
            let whom: fn() = unsafe { core::mem::transmute(whom) };
            whom();
        }
    }
}

#[cfg(feature = "orders")]
pub use asked::ask;
#[cfg(feature = "orders")]
pub(crate) use asked::{few, is_asked, room, step};

#[cfg(not(feature = "orders"))]
#[inline(always)]
pub(crate) const fn step() {}

/// Whether somebody is.
#[cfg(not(feature = "orders"))]
#[inline(always)]
pub(crate) const fn is_asked() -> bool {
    false
}

/// So many are few.
#[cfg(not(feature = "orders"))]
pub(crate) const fn few(usual: usize) -> usize {
    usual
}

/// How many places a table gets that has `usual` of them.
#[cfg(not(feature = "orders"))]
pub(crate) const fn room(usual: usize) -> usize {
    usual
}
