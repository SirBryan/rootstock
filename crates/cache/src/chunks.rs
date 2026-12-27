//! A vector that never moves what is in it. Growing takes as long with a million units as with none,
//! and it happens with the cache's lock held.

use alloc::vec::Vec;
use core::ops::{Index, IndexMut};

/// Bytes at a time: a power of two, as an allocator may give one in any case. The tests of orders make a new cache for each of some
/// hundred thousand orders, and most of their time went into chunks for the few pages that each has.
pub(crate) const CHUNK: usize = if cfg!(feature = "orders") {
    1 << 13
} else {
    1 << 16
};

pub(crate) struct Chunks<T>(Vec<Vec<T>>);

impl<T> Chunks<T> {
    const EACH: usize = CHUNK / size_of::<T>();

    /// How many bytes it takes, which only grow.
    pub(crate) fn bytes(&self) -> usize {
        self.0.len() * CHUNK
    }

    pub(crate) const fn new() -> Chunks<T> {
        Chunks(Vec::new())
    }

    pub(crate) fn len(&self) -> usize {
        self.0
            .last()
            .map_or(0, |last| (self.0.len() - 1) * Self::EACH + last.len())
    }

    /// Adds `value`, and returns its index.
    pub(crate) fn push(&mut self, value: T) -> u32 {
        let index = self.len();
        if index.is_multiple_of(Self::EACH) {
            self.0.push(Vec::with_capacity(Self::EACH));
        }
        self.0[index / Self::EACH].push(value);
        index as u32
    }
}

impl<T> Index<u32> for Chunks<T> {
    type Output = T;
    fn index(&self, index: u32) -> &T {
        &self.0[index as usize / Self::EACH][index as usize % Self::EACH]
    }
}

impl<T> IndexMut<u32> for Chunks<T> {
    fn index_mut(&mut self, index: u32) -> &mut T {
        &mut self.0[index as usize / Self::EACH][index as usize % Self::EACH]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_pushed_is_where_it_was_said_to_be() {
        const EACH: u32 = Chunks::<u32>::EACH as u32;
        let mut chunks = Chunks::new();
        assert_eq!((chunks.len(), chunks.bytes()), (0, 0));
        for value in 0..EACH * 2 + 1 {
            assert_eq!(chunks.push(value), value);
            assert_eq!(chunks.len(), value as usize + 1);
        }
        chunks[EACH] = 7;
        assert_eq!(
            [0, EACH - 1, EACH, 2 * EACH].map(|at| chunks[at]),
            [0, EACH - 1, 7, 2 * EACH]
        );
        assert_eq!(chunks.bytes(), 3 * CHUNK);
    }
}
