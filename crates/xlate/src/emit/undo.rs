//! What may have to be taken back, copied only if it changes.

use core::mem::take;
use core::ops::{Deref, DerefMut};

/// A value that is as it was at the last [`Undo::mark`] once more after [`Undo::take_back`]. Each instruction marks it, few change it, and
/// it is large: so it is copied at the first change and not at the mark.
#[derive(Clone, Debug, Default)]
pub(crate) struct Undo<T> {
    now: T,
    /// The value at the mark, if it has changed since.
    before: T,
    is_changed: bool,
    is_new: bool,
}

impl<T: Copy> Undo<T> {
    pub(super) fn mark(&mut self) {
        self.is_changed = false;
    }

    pub(super) fn take_back(&mut self) {
        if self.is_changed {
            self.now = self.before;
            (self.is_changed, self.is_new) = (false, true);
        }
    }

    /// For a change that nobody takes back: a mark comes before the next [`Undo::take_back`].
    pub(super) fn for_good(&mut self) -> &mut T {
        self.is_new = true;
        &mut self.now
    }

    /// Whether it may be another value than when this was asked last.
    pub(super) fn is_new(&mut self) -> bool {
        take(&mut self.is_new)
    }
}

impl<T> Deref for Undo<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.now
    }
}

impl<T: Copy> DerefMut for Undo<T> {
    fn deref_mut(&mut self) -> &mut T {
        if !self.is_changed {
            self.before = self.now;
            self.is_changed = true;
        }
        self.is_new = true;
        &mut self.now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_changes_since_the_mark_are_taken_back() {
        let mut all = Undo::<[u8; 2]>::default();
        all[0] = 1;
        all.mark();
        (all[0], all[1]) = (2, 3);
        all.take_back();
        assert_eq!(*all, [1, 0]);
        all.take_back();
        all[1] = 4;
        *all = [5, 6];
        all.take_back();
        assert_eq!(*all, [1, 0]);
        all.for_good()[0] = 7;
        all.mark();
        all.take_back();
        assert_eq!(*all, [7, 0]);
    }

    #[test]
    fn each_change_is_told_of_once() {
        let mut all = Undo::<u8>::default();
        assert!(!all.is_new());
        let changes: [fn(&mut Undo<u8>); 5] = [
            |all| **all = 1,
            |all| **all = 2,
            Undo::take_back,
            |all| *all.for_good() = 3,
            |all| **all = 4,
        ];
        for change in changes {
            change(&mut all);
            assert!(all.is_new());
            assert!(!all.is_new());
        }
        all.mark();
        all.take_back();
        assert!(!all.is_new(), "nothing was taken back");
    }
}
