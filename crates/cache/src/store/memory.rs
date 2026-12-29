//! A translation file in memory, for tests and measurements.

use alloc::vec::Vec;

use super::{ALIGN, Act, File, Sink};
use crate::lock::{Lock, Waits};

/// Does all that it is asked for at once.
pub struct InMemory {
    size: usize,
    /// As far as something was written.
    bytes: Lock<Vec<u8>>,
}

impl InMemory {
    /// An empty one of this length, which takes no memory for what is never written.
    #[must_use]
    pub const fn new(size: usize) -> InMemory {
        InMemory {
            size: size - size % ALIGN,
            bytes: Lock::new(Vec::new(), Waits::SPINNING),
        }
    }

    /// The same. All that follow are zeros.
    #[must_use]
    pub fn bytes(self) -> Vec<u8> {
        core::mem::take(&mut *self.bytes.lock())
    }

    /// Another one with the same in it.
    #[cfg(test)]
    pub(super) fn copy(&self) -> InMemory {
        InMemory {
            size: self.size,
            bytes: Lock::new(self.bytes.lock().clone(), Waits::SPINNING),
        }
    }

    /// The bytes up to the last that was written.
    #[must_use]
    pub fn written(&self) -> usize {
        self.bytes.lock().len()
    }
}

impl File for InMemory {
    fn size(&self) -> usize {
        self.size
    }

    fn read(&self, at: usize, to: &mut [u8]) -> bool {
        if at.checked_add(to.len()).is_none_or(|end| end > self.size) {
            return false;
        }
        let bytes = self.bytes.lock();
        let there = bytes.get(at..).unwrap_or_default();
        let (first, rest) = to.split_at_mut(there.len().min(to.len()));
        first.copy_from_slice(&there[..first.len()]);
        rest.fill(0);
        true
    }
}

impl Sink for InMemory {
    fn ready(&self) -> bool {
        true
    }

    fn hand(&self, acts: Vec<Act>) {
        let mut all = self.bytes.lock();
        for act in acts {
            match act {
                Act::Write { to, bytes } => {
                    let end = (to + bytes.len()).max(all.len());
                    all.resize(end, 0);
                    all[to..to + bytes.len()].copy_from_slice(&bytes);
                }
                Act::GiveBack(range) => {
                    let end = range.end.min(all.len());
                    if let Some(gone) = all.get_mut(range.start..end) {
                        gone.fill(0);
                    }
                }
                Act::ReadAhead(_) => {}
            }
        }
    }
}
