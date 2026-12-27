//! Numbers and lists as bytes, little-endian and without padding: how a unit is kept in memory and in the file.

use alloc::vec::Vec;

/// The bytes end too early, or hold a value that means nothing.
#[derive(Debug)]
pub struct Short;

pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn bytes(&mut self, len: usize) -> Result<&'a [u8], Short> {
        let (bytes, rest) = self.0.split_at_checked(len).ok_or(Short)?;
        self.0 = rest;
        Ok(bytes)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], Short> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or(Short)?;
        self.0 = rest;
        Ok(*bytes)
    }

    pub fn u32(&mut self) -> Result<u32, Short> {
        self.array().map(u32::from_le_bytes)
    }

    /// A number as [`varint`] writes it.
    pub fn varint(&mut self) -> Result<u32, Short> {
        let mut value = 0;
        for shift in (0..u32::BITS).step_by(7) {
            let [byte] = self.array()?;
            value |= u32::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(value);
            }
        }
        Err(Short)
    }

    /// The items of a list, `N` bytes each: [`list`].
    pub fn list<const N: usize>(&mut self) -> Result<&'a [[u8; N]], Short> {
        let count = self.u32()?;
        self.items(count)
    }

    /// `count` items of `N` bytes each.
    pub fn items<const N: usize>(&mut self, count: u32) -> Result<&'a [[u8; N]], Short> {
        let bytes = self.bytes((count as usize).checked_mul(N).ok_or(Short)?)?;
        Ok(bytes.as_chunks().0)
    }
}

/// Adds a list: how many items, and then each.
pub fn list<const N: usize>(to: &mut Vec<u8>, items: impl ExactSizeIterator<Item = [u8; N]>) {
    to.extend((items.len() as u32).to_le_bytes());
    for item in items {
        to.extend(item);
    }
}

/// Adds a number in as few bytes as it takes, 7 bits in each, and the highest set in all but the last.
pub fn varint(to: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        to.push(value as u8 | 0x80);
        value >>= 7;
    }
    to.push(value as u8);
}

/// The number of 2 bytes at `at` of an item.
pub fn short(item: &[u8], at: usize) -> u16 {
    let bytes = item.get(at..).and_then(|rest| rest.first_chunk());
    bytes.map_or(0, |bytes| u16::from_le_bytes(*bytes))
}

/// The number at `at` of an item.
pub fn number(item: &[u8], at: usize) -> u32 {
    let bytes = item.get(at..).and_then(|rest| rest.first_chunk());
    bytes.map_or(0, |bytes| u32::from_le_bytes(*bytes))
}

/// Two numbers in one item.
pub fn pair(first: u32, second: u32) -> [u8; 8] {
    (u64::from(second) << 32 | u64::from(first)).to_le_bytes()
}
