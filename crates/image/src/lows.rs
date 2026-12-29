//! The zeros that a unit's rows count on, [`unit::Low`], packed: 3 to 5 bytes each. Units without numbers have none.

use alloc::vec::Vec;

use unit::Low;

use crate::reader::{Reader, Short, varint};

/// Beside the register's number: from 64 on, and not from 32.
const FROM_64: u8 = 1 << 7;

/// As [`unit::Unit::low`] has them, in the order of their first rows.
#[derive(Clone, Copy, Default)]
pub struct Lows<'a>(&'a [u8]);

impl<'a> Lows<'a> {
    pub(crate) fn read(read: &mut Reader<'a>) -> Result<Lows<'a>, Short> {
        let len = read.varint()?;
        read.bytes(len as usize).map(Lows)
    }

    pub fn all(self) -> impl Iterator<Item = Low> + use<'a> {
        let (mut read, mut first) = (Reader(self.0), 0);
        core::iter::from_fn(move || {
            // One from a file may say anything.
            first = read.varint().ok()?.wrapping_add(first);
            let last = read.varint().ok()?.wrapping_add(first);
            let [register] = read.array().ok()?;
            Some(Low {
                first,
                last,
                register: register & 31,
                from_64: register & FROM_64 != 0,
            })
        })
    }

    /// The registers whose bits are zero from 32 on, and from 64 on, for a vCPU that goes on at the row that begins at `host`.
    pub fn at(self, host: u32) -> [u32; 2] {
        let mut low = [0; 2];
        for its in self.all().take_while(|its| its.first <= host) {
            if host <= its.last {
                low[usize::from(its.from_64)] |= 1 << its.register;
            }
        }
        low
    }
}

/// Adds those of a unit, in the order of their first rows.
pub(crate) fn pack(to: &mut Vec<u8>, lows: &[Low]) {
    let mut bytes = Vec::new();
    let mut before = 0;
    for low in lows {
        varint(&mut bytes, low.first - before);
        varint(&mut bytes, low.last - low.first);
        bytes.push(low.register | if low.from_64 { FROM_64 } else { 0 });
        before = low.first;
    }
    varint(to, bytes.len() as u32);
    to.extend(bytes);
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    #[test]
    fn a_row_has_those_of_the_ranges_that_it_is_in() {
        let low = |first, last, register, from_64| Low {
            first,
            last,
            register,
            from_64,
        };
        let lows = [
            low(0, 1_000_000, 31, false),
            low(4, 9, 0, true),
            low(4, 300, 3, true),
            low(200, 200, 0, false),
        ];
        let mut bytes = Vec::new();
        pack(&mut bytes, &lows);
        let packed = Lows::read(&mut Reader(&bytes)).unwrap();
        assert_eq!(packed.all().collect::<Vec<_>>(), lows);
        for (host, expected) in [
            (0, [1 << 31, 0]),
            (4, [1 << 31, 1 | 1 << 3]),
            (9, [1 << 31, 1 | 1 << 3]),
            (10, [1 << 31, 1 << 3]),
            (200, [1 << 31 | 1, 1 << 3]),
            (301, [1 << 31, 0]),
            (1_000_001, [0; 2]),
        ] {
            assert_eq!(packed.at(host), expected, "{host}");
        }
        let mut none = Vec::new();
        pack(&mut none, &[]);
        assert_eq!(none, vec![0]);
    }
}
