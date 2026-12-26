//! A vector that never moves what is in it. Growing takes as long with a million units as with none,
//! and it happens with the cache's lock held.

use alloc::vec::Vec;
use core::ops::{Index, IndexMut};

const CHUNK: usize = 1024;

pub(crate) struct Chunks<T>(Vec<Vec<T>>);

impl<T> Chunks<T> {
    pub(crate) const fn new() -> Chunks<T> {
        Chunks(Vec::new())
    }

    pub(crate) fn len(&self) -> usize {
        self.0
            .last()
            .map_or(0, |last| (self.0.len() - 1) * CHUNK + last.len())
    }

    /// Adds `value`, and returns its index.
    pub(crate) fn push(&mut self, value: T) -> u32 {
        let index = self.len();
        if index.is_multiple_of(CHUNK) {
            self.0.push(Vec::with_capacity(CHUNK));
        }
        self.0[index / CHUNK].push(value);
        index as u32
    }

    pub(crate) fn get(&self, index: u32) -> Option<&T> {
        self.0
            .get(index as usize / CHUNK)?
            .get(index as usize % CHUNK)
    }
}

impl<T> Index<u32> for Chunks<T> {
    type Output = T;
    fn index(&self, index: u32) -> &T {
        &self.0[index as usize / CHUNK][index as usize % CHUNK]
    }
}

impl<T> IndexMut<u32> for Chunks<T> {
    fn index_mut(&mut self, index: u32) -> &mut T {
        &mut self.0[index as usize / CHUNK][index as usize % CHUNK]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_pushed_is_where_it_was_said_to_be() {
        let mut chunks = Chunks::new();
        assert_eq!((chunks.len(), chunks.get(0)), (0, None));
        for value in 0..CHUNK as u32 * 2 + 1 {
            assert_eq!(chunks.push(value), value);
            assert_eq!(chunks.len(), value as usize + 1);
        }
        chunks[1024] = 7;
        assert_eq!(
            [0, 1023, 1024, 2048].map(|at| chunks[at]),
            [0, 1023, 7, 2048]
        );
        assert_eq!(chunks.get(2049), None);
    }
}
