//! Where batches lie in the file: one behind the other, round and round. When there is no room left the oldest go, so a full file is
//! never given up as a whole.
//!
//! A place is a number of blocks of [`ALIGN`] bytes that goes on for ever; where it lies in the file is what is left of it by the
//! ring's length. A batch says at which place it is, so one that was there a round before is not taken for one that is there now.
//!
//! The first two blocks of the file have a head each, written in turns. The one with the higher number says between which places
//! there may be batches. It says a little more than there are, so not every batch needs another head.

use alloc::vec;
use core::ops::Range;

use super::sums::sum;
use super::{ALIGN, File};
use crate::reader::{Reader, Short};

/// A head starts with this. Its last byte is the version of the form.
const MAGIC: [u8; 8] = *b"rootrng\x01";
const HEADS: u64 = 2;
/// Magic, number, first place, last place, blocks, and a sum of these.
const HEAD: usize = 8 + 8 + 8 + 8 + 8 + 8;
/// So many blocks behind the last batch the head says that there may be more: 2 MiB. A start looks at each for one.
const AHEAD: u64 = 512;
/// A file with fewer blocks is not used.
const FEWEST: u64 = 16;
/// The highest place, as records have 32 bits for it. By then 16 TiB were written, and the file begins anew.
const LAST: u64 = 1 << 32;

pub(super) struct Ring {
    blocks: Blocks,
    /// The oldest batch that is still there, and the place behind the newest.
    first: u64,
    end: u64,
    /// The head says that batches lie before this.
    told: u64,
    /// That of the head that counts.
    number: u64,
}

/// How many blocks a ring has. 0: nothing is written.
#[derive(Clone, Copy)]
pub(super) struct Blocks(u64);

impl Blocks {
    /// Where a place lies in the file.
    pub(super) const fn at(self, place: u64) -> usize {
        // Without blocks nobody has a place.
        let blocks = if self.0 == 0 { 1 } else { self.0 };
        (HEADS + place % blocks) as usize * ALIGN
    }

    /// How many blocks follow a place before the ring begins again.
    pub(super) const fn behind(self, place: u64) -> u64 {
        if self.0 == 0 {
            0
        } else {
            self.0 - place % self.0
        }
    }

    /// Where these places lie in the file, in one piece or two. They are no more than the ring has.
    pub(super) fn pieces(self, places: Range<u64>) -> [Range<usize>; 2] {
        let all = places.end - places.start;
        let one = all.min(self.behind(places.start));
        let piece = |place: u64, blocks: u64| {
            let at = self.at(place);
            at..at + blocks as usize * ALIGN
        };
        [
            piece(places.start, one),
            piece(places.start + one, all - one),
        ]
    }
}

/// What a batch gets.
pub(super) struct Placed {
    pub(super) place: u64,
    /// The head to write before it, and where, if it needs one.
    pub(super) head: Option<(usize, [u8; HEAD])>,
}

impl Ring {
    /// Reads the heads of a file. False: there is nothing in it that counts, and all of it may be given back.
    pub(super) fn open(file: &dyn File) -> (Ring, bool) {
        let blocks = (file.size() / ALIGN) as u64;
        let heads = (0..HEADS).filter_map(|slot| Ring::read(file, slot as usize * ALIGN).ok());
        let has_room = |ring: &Ring| ring.blocks.0 >= FEWEST && ring.blocks.0 + HEADS <= blocks;
        let is_sound = |ring: &Ring| {
            let used = ring.told.checked_sub(ring.first);
            used.is_some_and(|used| used <= ring.blocks.0) && ring.told < LAST - ring.blocks.0
        };
        let last = heads.filter(|ring| has_room(ring) && is_sound(ring));
        if let Some(mut ring) = last.max_by_key(|ring| ring.number) {
            // It grows with the file as long as it has not gone round.
            if ring.told <= ring.blocks.0 {
                ring.blocks = Blocks(blocks - HEADS);
            }
            return (ring, true);
        }
        let blocks = blocks.saturating_sub(HEADS);
        let new = Ring {
            blocks: Blocks(if blocks < FEWEST { 0 } else { blocks }),
            first: 0,
            end: 0,
            told: 0,
            number: 0,
        };
        (new, false)
    }

    fn read(file: &dyn File, at: usize) -> Result<Ring, Short> {
        let mut head = vec![0; HEAD];
        if file.size() < at + HEAD || !file.read(at, &mut head) {
            return Err(Short);
        }
        let mut read = Reader(&head);
        let mut number = || read.array().map(u64::from_le_bytes);
        let (magic, number, first, told, blocks) =
            (number()?, number()?, number()?, number()?, number()?);
        let written = read.array()?;
        let sound = sum(at as u64, &head[..HEAD - 8]).to_le_bytes() == written;
        if magic.to_le_bytes() != MAGIC || !sound {
            return Err(Short);
        }
        Ok(Ring {
            blocks: Blocks(blocks),
            first,
            end: first,
            told,
            number,
        })
    }

    pub(super) const fn blocks(&self) -> Blocks {
        self.blocks
    }

    pub(super) const fn first(&self) -> u64 {
        self.first
    }

    /// The places where there may be a batch.
    pub(super) const fn places(&self) -> Range<u64> {
        self.first..self.told
    }

    /// The place behind the newest batch.
    pub(super) const fn end(&self) -> u64 {
        self.end
    }

    /// There is a batch up to this place.
    pub(super) fn has(&mut self, end: u64) {
        self.end = self.end.max(end);
    }

    /// How many blocks are free.
    pub(super) const fn free(&self) -> u64 {
        self.blocks.0 - (self.end - self.first)
    }

    /// The batches before this place go.
    pub(super) fn leave(&mut self, to: u64) {
        self.first = to.clamp(self.first, self.end);
    }

    /// Whether so much is free, or an eighth of the whole.
    pub(super) fn has_free(&self, blocks: u64) -> bool {
        self.free() >= blocks.min(self.blocks.0 / 8)
    }

    /// Has a batch of so many blocks go behind the newest. `None`: there isn't as much free.
    pub(super) fn place(&mut self, blocks: u64) -> Option<Placed> {
        if blocks == 0 || blocks > self.blocks.0 {
            return None;
        }
        let behind = self.blocks.behind(self.end);
        // It lies in one piece.
        let place = self.end + if behind < blocks { behind } else { 0 };
        let end = place + blocks;
        if end - self.first > self.blocks.0 || end > LAST {
            return None;
        }
        self.end = end;
        let head = (end > self.told).then(|| self.head());
        Some(Placed { place, head })
    }

    /// The next head, for what is there now and a little more.
    fn head(&mut self) -> (usize, [u8; HEAD]) {
        self.number += 1;
        self.told = (self.end + AHEAD).min(self.first + self.blocks.0);
        let at = (self.number % HEADS) as usize * ALIGN;
        let mut head = [0; HEAD];
        let numbers = [self.number, self.first, self.told, self.blocks.0];
        let numbers = numbers.iter().flat_map(|number| number.to_le_bytes());
        for (to, byte) in head.iter_mut().zip(MAGIC.into_iter().chain(numbers)) {
            *to = byte;
        }
        let written = sum(at as u64, &head[..HEAD - 8]);
        head[HEAD - 8..].copy_from_slice(&written.to_le_bytes());
        (at, head)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::super::Bytes;
    use super::*;

    const BLOCKS: u64 = 5000;

    fn empty(blocks: u64) -> Vec<u8> {
        vec![0; (HEADS + blocks) as usize * ALIGN]
    }

    fn write(file: &mut [u8], placed: &Placed) {
        if let Some((at, head)) = &placed.head {
            file[*at..][..HEAD].copy_from_slice(head);
        }
    }

    #[test]
    fn batches_lie_behind_each_other_and_none_over_another_that_is_still_there() {
        let mut file = empty(BLOCKS);
        let (mut ring, had) = Ring::open(&Bytes(&file));
        assert!(!had);
        let mut there: Vec<(u64, u64)> = Vec::new();
        for n in 0..4000_u64 {
            let blocks = 1 + n * 7 % 40;
            let placed = loop {
                if let Some(placed) = ring.place(blocks) {
                    break placed;
                }
                let (place, blocks) = there.remove(0);
                ring.leave(place + blocks);
            };
            write(&mut file, &placed);
            let at = ring.blocks().at(placed.place);
            assert!(at + blocks as usize * ALIGN <= file.len(), "in one piece");
            for &(place, others) in &there {
                let other = ring.blocks().at(place);
                let apart =
                    at + blocks as usize * ALIGN <= other || other + others as usize * ALIGN <= at;
                assert!(apart, "{n}");
            }
            there.push((placed.place, blocks));
            // Whoever starts now looks at all of them, and not at much more.
            let (now, had) = Ring::open(&Bytes(&file));
            assert!(had);
            assert!(now.first() <= ring.first() && now.places().end >= ring.end());
            assert!(now.places().end - ring.end() <= AHEAD);
        }
        assert!(ring.end() > 10 * BLOCKS, "it went round");
        assert!(ring.free() < 100, "it is as good as full");
    }

    #[test]
    fn a_batch_lies_in_one_piece_and_what_is_left_before_it_goes_with_the_one_before() {
        let (mut ring, _) = Ring::open(&Bytes(&empty(20)));
        for _ in 0..2 {
            assert!(ring.place(8).is_some());
        }
        assert!(ring.place(8).is_none());
        ring.leave(8);
        assert_eq!(ring.free(), 12);
        // Four blocks are left over at the end.
        assert_eq!(ring.place(8).unwrap().place, 20);
        assert_eq!(ring.free(), 0);
        let piece = |from: usize, to: usize| from * ALIGN..to * ALIGN;
        assert_eq!(ring.blocks().pieces(8..28), [piece(10, 22), piece(2, 10)]);
        ring.leave(24);
        assert_eq!(ring.free(), 16);
    }

    #[test]
    fn a_torn_head_leaves_the_one_before() {
        let mut file = empty(BLOCKS);
        let (mut ring, _) = Ring::open(&Bytes(&file));
        let first = ring.place(1).unwrap();
        write(&mut file, &first);
        let second = ring.place(AHEAD + 1).unwrap();
        write(&mut file, &second);
        let (at, _) = second.head.unwrap();
        assert_eq!(Ring::open(&Bytes(&file)).0.places().end, 2 + 2 * AHEAD);
        for byte in 0..HEAD {
            let mut torn = file.clone();
            torn[at + byte] ^= 1;
            let (ring, had) = Ring::open(&Bytes(&torn));
            assert!(had && ring.places().end == 1 + AHEAD, "byte {byte}");
        }
    }

    #[test]
    fn a_file_that_gets_longer_has_more_room_until_it_has_gone_round_once() {
        let mut file = empty(100);
        let (mut ring, _) = Ring::open(&Bytes(&file));
        write(&mut file, &ring.place(10).unwrap());
        file.resize(empty(200).len(), 0);
        let (mut ring, _) = Ring::open(&Bytes(&file));
        ring.has(10);
        assert_eq!(ring.free(), 190);
        assert_eq!(ring.blocks().at(9), 11 * ALIGN);
        // Shorter than what it says: it can't be right.
        file.truncate(empty(50).len());
        assert!(!Ring::open(&Bytes(&file)).1);
        assert_eq!(
            Ring::open(&Bytes(&file[..5 * ALIGN]))
                .0
                .place(1)
                .map(|_| ()),
            None
        );
    }
}
