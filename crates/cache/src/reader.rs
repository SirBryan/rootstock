//! Numbers and lists as bytes, little-endian and without padding: how a unit is kept in memory and in the file.

use alloc::vec::Vec;

/// The bytes end too early, or hold a value that means nothing.
#[derive(Debug)]
pub(crate) struct Short;

pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn bytes(&mut self, len: usize) -> Result<&'a [u8], Short> {
        let (bytes, rest) = self.0.split_at_checked(len).ok_or(Short)?;
        self.0 = rest;
        Ok(bytes)
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], Short> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or(Short)?;
        self.0 = rest;
        Ok(*bytes)
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Short> {
        self.array().map(u32::from_le_bytes)
    }

    /// The items of a list, `N` bytes each: [`list`].
    pub(crate) fn list<const N: usize>(&mut self) -> Result<&'a [[u8; N]], Short> {
        let count = self.u32()? as usize;
        let bytes = self.bytes(count.checked_mul(N).ok_or(Short)?)?;
        Ok(bytes.as_chunks().0)
    }
}

/// Adds a list: how many items, and then each.
pub(crate) fn list<const N: usize>(
    to: &mut Vec<u8>,
    items: impl ExactSizeIterator<Item = [u8; N]>,
) {
    to.extend((items.len() as u32).to_le_bytes());
    for item in items {
        to.extend(item);
    }
}

/// The number at `at` of an item.
pub(crate) fn number(item: &[u8], at: usize) -> u32 {
    let bytes = item.get(at..).and_then(|rest| rest.first_chunk());
    bytes.map_or(0, |bytes| u32::from_le_bytes(*bytes))
}

/// Two numbers in one item.
pub(crate) fn pair(first: u32, second: u32) -> [u8; 8] {
    (u64::from(second) << 32 | u64::from(first)).to_le_bytes()
}
