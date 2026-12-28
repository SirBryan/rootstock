//! A queue that never moves what is in it and gives back what it no longer needs: it grows while somebody
//! holds on to old code, and by then the heap may have no large block.

use alloc::collections::VecDeque;

/// Bytes at a time: a power of two, as an allocator may give one in any case.
pub(crate) const BLOCK: usize = 1 << 12;

pub(crate) struct Queue<T>(VecDeque<VecDeque<T>>);

impl<T> Default for Queue<T> {
    fn default() -> Queue<T> {
        Queue::new()
    }
}

impl<T> Queue<T> {
    const EACH: usize = BLOCK / size_of::<T>();

    pub(crate) const fn new() -> Queue<T> {
        Queue(VecDeque::new())
    }

    /// How many bytes it takes.
    pub(crate) fn bytes(&self) -> usize {
        self.0.len() * BLOCK
    }

    pub(crate) fn push_back(&mut self, value: T) {
        if self.0.back().is_none_or(|last| last.len() == Self::EACH) {
            self.0.push_back(VecDeque::with_capacity(Self::EACH));
        }
        if let Some(last) = self.0.back_mut() {
            last.push_back(value);
        }
    }

    pub(crate) fn front(&self) -> Option<&T> {
        self.0.front()?.front()
    }

    pub(crate) fn back(&self) -> Option<&T> {
        self.0.back()?.back()
    }

    pub(crate) fn front_mut(&mut self) -> Option<&mut T> {
        self.0.front_mut()?.front_mut()
    }

    pub(crate) fn pop_front(&mut self) -> Option<T> {
        let first = self.0.front_mut()?;
        let value = first.pop_front();
        // The last block stays, or a queue that holds one value now and then would take one each time.
        if first.is_empty() && self.0.len() > 1 {
            self.0.pop_front();
        }
        value
    }

    /// From the first to the last.
    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.0.iter().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_first_goes_first_and_its_memory_with_it() {
        let mut queue = Queue::new();
        assert_eq!((queue.pop_front(), queue.bytes()), (None, 0));
        for value in 0..1025_u32 {
            queue.push_back(value);
        }
        assert_eq!((queue.front(), queue.back()), (Some(&0), Some(&1024)));
        assert!(queue.iter().copied().eq(0..1025) && queue.iter().next_back() == Some(&1024));
        assert_eq!(queue.bytes(), 2 * BLOCK);
        for value in 0..1024 {
            assert_eq!(queue.pop_front(), Some(value));
        }
        assert_eq!(queue.bytes(), BLOCK);
        assert_eq!((queue.pop_front(), queue.pop_front()), (Some(1024), None));
        queue.push_back(7);
        assert_eq!((queue.front(), queue.bytes()), (Some(&7), BLOCK));
    }
}
