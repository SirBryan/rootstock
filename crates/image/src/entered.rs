//! The words that a unit is entered at, packed: 2 to 4 bytes each. They stand first in its [notes](crate::Notes), as whoever finds no unit for a
//! word asks all of the page's units for it.

use alloc::vec::Vec;

use unit::EntryPoint;

use crate::reader::{Reader, Short, varint};

/// As [`unit::Unit::entries`] has them, by word.
#[derive(Clone, Copy, Default)]
pub struct Entered<'a> {
    count: u32,
    /// Of each how far its word is behind the last one's, and its place in the code from there, forward or back.
    bytes: &'a [u8],
}

impl<'a> Entered<'a> {
    pub(crate) fn read(read: &mut Reader<'a>) -> Result<Entered<'a>, Short> {
        let (count, len) = (read.varint()?, read.varint()?);
        let bytes = read.bytes(len as usize)?;
        Ok(Entered { count, bytes })
    }

    pub fn count(self) -> usize {
        self.count as usize
    }

    /// How many bytes they take, without how many they are.
    pub(crate) fn bytes(self) -> usize {
        self.bytes.len()
    }

    pub fn all(self) -> All<'a> {
        All {
            left: self.count,
            bytes: self.bytes,
            last: EntryPoint { word: 0, host: 0 },
        }
    }

    /// Where the code of a word begins, if the unit is entered there.
    pub fn of(self, word: u32) -> Option<u32> {
        let mut near = self.all().skip_while(|entry| entry.word < word);
        near.next()
            .filter(|entry| entry.word == word)
            .map(|entry| entry.host)
    }

    /// The last one at a word or in front of it.
    pub fn before(self, word: u32) -> Option<EntryPoint> {
        self.all().take_while(|entry| entry.word <= word).last()
    }

    /// Whether they are as many as they say, each of a word behind the last one's, and `good`.
    pub(crate) fn is_sound(self, mut good: impl FnMut(EntryPoint) -> bool) -> bool {
        let (mut all, mut last) = (self.all(), None);
        let is_right = all.by_ref().all(|entry| {
            let is_behind = last.is_none_or(|last| last < entry.word);
            last = Some(entry.word);
            is_behind && good(entry)
        });
        is_right && self.count > 0 && all.left == 0 && all.bytes.is_empty()
    }
}

/// The entries one by one.
#[derive(Clone)]
pub struct All<'a> {
    left: u32,
    bytes: &'a [u8],
    last: EntryPoint,
}

impl Iterator for All<'_> {
    type Item = EntryPoint;

    fn next(&mut self) -> Option<EntryPoint> {
        let left = self.left.checked_sub(1)?;
        let mut read = Reader(self.bytes);
        let (word, host) = (read.varint().ok()?, read.varint().ok()?);
        (self.left, self.bytes) = (left, read.0);
        // One from a file may say anything.
        let further = host >> 1 ^ 0_u32.wrapping_sub(host & 1);
        self.last = EntryPoint {
            word: self.last.word.wrapping_add(word),
            host: self.last.host.wrapping_add(further),
        };
        Some(self.last)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left as usize, Some(self.left as usize))
    }
}

impl ExactSizeIterator for All<'_> {}

/// Adds those of a unit, which are in the order of their words.
pub(crate) fn pack(to: &mut Vec<u8>, entries: impl ExactSizeIterator<Item = EntryPoint>) {
    varint(to, entries.len() as u32);
    let mut bytes = Vec::new();
    let mut last = EntryPoint { word: 0, host: 0 };
    for entry in entries {
        varint(&mut bytes, entry.word.wrapping_sub(last.word));
        let further = entry.host.wrapping_sub(last.host).cast_signed();
        varint(&mut bytes, (further << 1 ^ further >> 31).cast_unsigned());
        last = entry;
    }
    varint(to, bytes.len() as u32);
    to.extend(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(entries: &[(u32, u32)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let entries = entries.iter();
        pack(
            &mut bytes,
            entries.map(|&(word, host)| EntryPoint { word, host }),
        );
        bytes
    }

    #[test]
    fn each_word_has_its_place_and_no_other_has_one() {
        // The first word's code is not always first, and code may be far away.
        let entries = [(3, 700), (4, 0), (90, 71), (4095, 0x7fff_fff0), (4096, 1)];
        let bytes = packed(&entries);
        let its = Entered::read(&mut Reader(&bytes)).unwrap();
        assert_eq!(its.count(), entries.len());
        assert!(its.is_sound(|_| true));
        for word in 0..5000 {
            let host = entries.iter().find(|its| its.0 == word).map(|its| its.1);
            assert_eq!(its.of(word), host, "{word}");
            let before = entries.iter().rev().find(|its| its.0 <= word);
            let found = its.before(word).map(|entry| (entry.word, entry.host));
            assert_eq!(found, before.copied(), "{word}");
        }
    }

    #[test]
    fn what_is_no_list_is_told() {
        for entries in [&[][..], &[(1, 0), (1, 5)], &[(5, 0), (4, 0)]] {
            let bytes = packed(entries);
            let its = Entered::read(&mut Reader(&bytes)).unwrap();
            assert!(!its.is_sound(|_| true), "{entries:?}");
        }
        let mut bytes = packed(&[(1, 0), (2, 5)]);
        bytes[0] = 3;
        let its = Entered::read(&mut Reader(&bytes)).unwrap();
        assert!(!its.is_sound(|_| true), "one more than there are");
        bytes.pop();
        assert!(Entered::read(&mut Reader(&bytes)).is_err(), "cut off");
    }
}
