//! Register maps, packed: some 90 bytes for what a unit has of them instead of 530. Nearly every map is as the one before it
//! but for a few registers.
//!
//! One is read where the CPU left a unit in the middle, so it may take a moment to unpack.

use alloc::boxed::Box;
use alloc::vec::Vec;

use unit::{Home, RegisterMap};

/// For each map, which registers are elsewhere than in the map before, a bit each in 8 bytes: X0 to X30, SP, V0 to V31.
/// Then a byte for each of them that says where. Before the first, all are in their places in `Cpu`.
pub(crate) struct Maps(Box<[u8]>);

const BEFORE: [Home; 64] = [Home::Slot; 64];

impl Maps {
    pub(crate) fn new(maps: &[RegisterMap]) -> Maps {
        let mut bytes = Vec::new();
        let mut last = BEFORE;
        for map in maps {
            let mut now = BEFORE;
            now[..32].copy_from_slice(&map.x);
            now[32..].copy_from_slice(&map.v);
            let others = (0..64).filter(|&at| now[at] != last[at]);
            let others = others.fold(0_u64, |bits, at| bits | 1 << at);
            bytes.extend(others.to_le_bytes());
            bytes.extend(members(others).map(|at| code_of(now[at])));
            last = now;
        }
        Maps(bytes.into())
    }

    pub(crate) fn get(&self, index: usize) -> Option<RegisterMap> {
        let mut bytes = &*self.0;
        let mut homes = BEFORE;
        for _ in 0..=index {
            let (others, rest) = bytes.split_first_chunk()?;
            let others = u64::from_le_bytes(*others);
            let (codes, rest) = rest.split_at_checked(others.count_ones() as usize)?;
            for (at, &code) in members(others).zip(codes) {
                homes[at] = home_of(code);
            }
            bytes = rest;
        }
        let mut map = RegisterMap {
            x: [Home::Slot; 32],
            v: [Home::Slot; 32],
        };
        map.x.copy_from_slice(&homes[..32]);
        map.v.copy_from_slice(&homes[32..]);
        Some(map)
    }

    pub(crate) fn data(&self) -> &[u8] {
        &self.0
    }
}

/// The numbers of the bits that are set, from the lowest on.
fn members(mut bits: u64) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let first = (bits != 0).then(|| bits.trailing_zeros() as usize);
        bits &= bits.wrapping_sub(1);
        first
    })
}

/// No host has a register 255.
const SLOT: u8 = u8::MAX;
/// And none has one from here on: with the number of a vector register.
const SMALLEST: u8 = 0x80;

/// A home as one byte: the number of a host register stands for itself.
pub(crate) const fn code_of(home: Home) -> u8 {
    match home {
        Home::Reg(number) => number,
        Home::Slot => SLOT,
        Home::Smallest(register) => SMALLEST | register,
    }
}

pub(crate) const fn home_of(code: u8) -> Home {
    match code {
        SLOT => Home::Slot,
        SMALLEST.. => Home::Smallest(code & 31),
        _ => Home::Reg(code),
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    #[test]
    fn a_map_is_the_same_unpacked_and_takes_little_if_it_is_like_the_one_before() {
        let first = RegisterMap {
            x: core::array::from_fn(|n| {
                if n < 10 {
                    Home::Reg(n as u8)
                } else {
                    Home::Slot
                }
            }),
            v: core::array::from_fn(|n| {
                if n < 16 {
                    Home::Reg(n as u8)
                } else {
                    Home::Slot
                }
            }),
        };
        let mut second = first.clone();
        (second.x[0], second.x[31]) = (Home::Slot, Home::Reg(15));
        (second.v[0], second.v[31]) = (Home::Smallest(31), Home::Smallest(0));
        let empty = RegisterMap {
            x: [Home::Slot; 32],
            v: [Home::Slot; 32],
        };
        let all = vec![first, second.clone(), second, empty];
        let maps = Maps::new(&all);
        for (n, map) in all.iter().enumerate() {
            assert_eq!(maps.get(n).as_ref(), Some(map));
        }
        assert_eq!(maps.get(4), None);
        assert_eq!(maps.data().len(), 4 * 8 + 26 + 4 + 27);
        assert_eq!(Maps::new(&[]).get(0), None);
    }
}
