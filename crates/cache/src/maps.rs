//! Register maps, packed: some 90 bytes for what a unit has of them instead of 530. Nearly every map is as the one before it
//! but for a few registers.
//!
//! One is read where the CPU left a unit in the middle, so it may take a moment to unpack.

use alloc::vec::Vec;

use unit::{Home, RegisterMap};

use crate::reader::{Reader, Short, list, number};

/// Some maps in a row.
#[derive(Clone, Copy)]
pub(crate) struct Maps<'a> {
    count: u32,
    /// Where every [`RUN`]th begins, so that a search reads few: a unit may have some hundred.
    runs: &'a [[u8; 4]],
    /// For each map, which registers are elsewhere than in the map before, a bit each in 8 bytes: X0 to X30, SP, V0 to V31.
    /// Then a byte for each of them that says where. Before the first of a run, all are in their places in `Cpu`.
    bytes: &'a [u8],
}

const BEFORE: [Home; 64] = [Home::Slot; 64];

const RUN: usize = 16;

/// Adds maps to `to`, as [`Maps::read`] reads them.
pub(crate) fn pack(to: &mut Vec<u8>, maps: &[RegisterMap]) {
    let mut runs = Vec::with_capacity(maps.len().div_ceil(RUN));
    let mut bytes = Vec::with_capacity(maps.len() * 32);
    for run in maps.chunks(RUN) {
        runs.push((bytes.len() as u32).to_le_bytes());
        let mut last = BEFORE;
        for map in run {
            let mut now = BEFORE;
            now[..32].copy_from_slice(&map.x);
            now[32..].copy_from_slice(&map.v);
            let others = (0..64).filter(|&at| now[at] != last[at]);
            let others = others.fold(0_u64, |bits, at| bits | 1 << at);
            bytes.extend(others.to_le_bytes());
            bytes.extend(members(others).map(|at| code_of(now[at])));
            last = now;
        }
    }
    to.extend((maps.len() as u32).to_le_bytes());
    list(to, runs.into_iter());
    to.extend((bytes.len() as u32).to_le_bytes());
    to.extend(bytes);
}

impl<'a> Maps<'a> {
    pub(crate) fn read(read: &mut Reader<'a>) -> Result<Maps<'a>, Short> {
        let (count, runs) = (read.u32()?, read.list()?);
        let len = read.u32()? as usize;
        let bytes = read.bytes(len)?;
        Ok(Maps { count, runs, bytes })
    }

    pub(crate) fn count(self) -> usize {
        self.count as usize
    }

    pub(crate) fn get(self, index: usize) -> Option<RegisterMap> {
        self.run(index / RUN).nth(index % RUN)
    }

    pub(crate) fn all(self) -> impl Iterator<Item = RegisterMap> + use<'a> {
        (0..self.runs.len()).flat_map(move |run| self.run(run))
    }

    /// Those of a run; none if there is no such run.
    fn run(self, run: usize) -> impl Iterator<Item = RegisterMap> + use<'a> {
        let at = |run: usize| self.runs.get(run).map(|at| number(at, 0) as usize);
        let bytes = at(run).and_then(|start| {
            let end = at(run + 1).unwrap_or(self.bytes.len());
            self.bytes.get(start..end)
        });
        let mut bytes = bytes.unwrap_or_default();
        let mut homes = BEFORE;
        core::iter::from_fn(move || {
            let (others, rest) = bytes.split_first_chunk()?;
            let others = u64::from_le_bytes(*others);
            let (codes, rest) = rest.split_at_checked(others.count_ones() as usize)?;
            for (at, &code) in members(others).zip(codes) {
                homes[at] = home_of(code);
            }
            bytes = rest;
            let mut map = RegisterMap {
                x: [Home::Slot; 32],
                v: [Home::Slot; 32],
            };
            map.x.copy_from_slice(&homes[..32]);
            map.v.copy_from_slice(&homes[32..]);
            Some(map)
        })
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
const fn code_of(home: Home) -> u8 {
    match home {
        Home::Reg(number) => number,
        Home::Slot => SLOT,
        Home::Smallest(register) => SMALLEST | register,
    }
}

const fn home_of(code: u8) -> Home {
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
        let mut bytes = Vec::new();
        pack(&mut bytes, &all);
        let maps = Maps::read(&mut Reader(&bytes)).unwrap();
        assert_eq!(maps.bytes.len(), 4 * 8 + 26 + 4 + 27);
        assert_eq!((maps.count(), maps.get(4)), (4, None));
        assert!(maps.all().eq(all.iter().cloned()));
        for count in [0, 1, RUN, RUN + 1, 5 * RUN - 1] {
            let many: Vec<_> = all.iter().cycle().take(count).cloned().collect();
            let mut bytes = Vec::new();
            pack(&mut bytes, &many);
            let maps = Maps::read(&mut Reader(&bytes)).unwrap();
            for n in 0..count + RUN {
                assert_eq!(maps.get(n).as_ref(), many.get(n));
            }
        }
    }
}
