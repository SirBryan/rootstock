//! What a run wants of the file in its first minute, noted for the next one, which has the host read it ahead: a start of macOS wants a third to a
//! half of what a few starts have written, from all over the file, and nearly all of that is what the start before it wanted. A vCPU that comes
//! to a page of code the host doesn't have in memory waits for the disk or makes its units again.
//!
//! A machine that goes on from a state wants other parts than one that is switched on, and has a note of its own: with one for both, a minute in
//! which nobody used a machine that went on would be all that is read ahead for the next login.
//!
//! The note is a [`Profile`] of a page that no code has.

use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use super::{PageDigest, Profile};
use image::reader::{Reader, Short};

/// What is noted of the file, a part of it like this has or hasn't been wanted.
const PART: usize = 1 << 20;
/// A note has so many ranges at most. Where there were more, the smallest gaps between them are read as well.
const RANGES: usize = 48;
/// The page that it is noted for, but for what the run's units were made by.
const PAGE: u64 = 0x6c61_7374_2072_756e;

/// What a run begins with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Begins {
    /// A machine that is switched on, or a program.
    Anew,
    /// A machine that goes on from its state. Its code cache is as empty, but nobody boots.
    FromAState,
}

/// The page of the notes of runs that begin like this, with units of this identity.
pub(super) fn page(identity: &[u8], begins: Begins) -> PageDigest {
    PageDigest(super::sums::sum(PAGE + begins as u64, identity))
}

pub(super) struct Wanted {
    /// A bit for each part.
    parts: Vec<AtomicU64>,
    /// Nobody notes any more.
    is_over: AtomicBool,
    /// When a vCPU rested first, and 1.
    since: AtomicU64,
}

impl Wanted {
    pub(super) fn new(size: usize) -> Wanted {
        let words = size.div_ceil(PART).div_ceil(64);
        Wanted {
            parts: (0..words).map(|_| AtomicU64::new(0)).collect(),
            is_over: AtomicBool::new(false),
            since: AtomicU64::new(0),
        }
    }

    pub(super) fn add(&self, range: Range<usize>) {
        if range.is_empty() || self.is_over.load(Relaxed) {
            return;
        }
        for part in range.start / PART..=(range.end - 1) / PART {
            let bit = 1 << (part % 64);
            // Most are there.
            if let Some(word) = self.parts.get(part / 64)
                && word.load(Relaxed) & bit == 0
            {
                word.fetch_or(bit, Relaxed);
            }
        }
    }

    /// Whether the first `age` is over, and nobody has been told so before.
    pub(super) fn is_done(&self, now: u64, age: u64) -> bool {
        if self.is_over.load(Relaxed) {
            return false;
        }
        let since = self.since.compare_exchange(0, now + 1, Relaxed, Relaxed);
        let since = since.unwrap_or_else(|since| since);
        since != 0 && now + 1 - since.min(now + 1) >= age && !self.is_over.swap(true, Relaxed)
    }

    /// What is noted. `place`: where the run's own batches begin. `None`: it wanted nothing.
    pub(super) fn note(&self, place: u64) -> Option<Profile> {
        let is_wanted = |part: &usize| self.parts[part / 64].load(Relaxed) >> (part % 64) & 1 != 0;
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for part in (0..64 * self.parts.len()).filter(is_wanted) {
            match ranges.last_mut() {
                Some(last) if last.end == part => last.end += 1,
                _ => ranges.push(part..part + 1),
            }
        }
        let mut gaps: Vec<(usize, usize)> = ranges
            .windows(2)
            .map(|two| (two[1].start - two[0].end, two[1].start))
            .collect();
        gaps.sort_unstable();
        gaps.truncate((gaps.len() + 1).saturating_sub(RANGES));
        let mut starts: Vec<usize> = gaps.into_iter().map(|(_, start)| start).collect();
        starts.sort_unstable();
        ranges.dedup_by(|next, before| {
            let is_near = starts.binary_search(&next.start).is_ok();
            if is_near {
                before.end = next.end;
            }
            is_near
        });
        let mut bytes = Vec::from(place.to_le_bytes());
        for range in &ranges {
            bytes.extend((range.start as u32).to_le_bytes());
            bytes.extend((range.len() as u32).to_le_bytes());
        }
        (!ranges.is_empty()).then(|| Profile::new(&bytes)).flatten()
    }
}

/// What a note says: the bytes of the file, in their order, and where the batches of the run begin that has written it.
pub(super) fn read(note: &Profile, size: usize) -> Result<(Vec<Range<usize>>, u64), Short> {
    let mut read = Reader(note.bytes());
    let place = u64::from_le_bytes(read.array()?);
    let mut ranges = Vec::new();
    while let Ok(start) = read.u32() {
        let start = start as usize * PART;
        let end = size.min(start + read.u32()? as usize * PART);
        if start < end {
            ranges.push(start..end);
        }
    }
    Ok((ranges, place))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: usize = 5000 * PART - 4096;

    fn noted(wanted: &Wanted) -> Vec<Range<usize>> {
        let (ranges, place) = read(&wanted.note(77).unwrap(), SIZE).unwrap();
        assert_eq!(place, 77);
        ranges
    }

    #[test]
    fn what_was_wanted_is_noted_and_nothing_else_while_there_is_room() {
        let wanted = Wanted::new(SIZE);
        assert!(wanted.note(77).is_none());
        for at in [3 * PART + 5, 9 * PART, 4 * PART - 1, SIZE - 1] {
            wanted.add(at..at + 1);
        }
        wanted.add(20 * PART - 1..21 * PART + 1);
        wanted.add(5..5);
        let its = [3..4, 9..10, 19..22].map(|parts| parts.start * PART..parts.end * PART);
        assert_eq!(noted(&wanted)[..3], its);
        let last = 4999 * PART..SIZE;
        assert_eq!((noted(&wanted).len(), &noted(&wanted)[3]), (4, &last));
    }

    #[test]
    fn where_there_are_too_many_the_smallest_gaps_are_read_as_well() {
        let wanted = Wanted::new(SIZE);
        // Each of a hundred pairs has a gap of one part, and those between them are longer.
        let of = |n: usize| [n * 40, n * 40 + 2];
        for part in (0..RANGES).chain(60..100).flat_map(of) {
            wanted.add(part * PART..(part + 1) * PART);
        }
        let ranges = noted(&wanted);
        assert_eq!(ranges.len(), RANGES);
        for part in (0..RANGES).chain(60..100).flat_map(of) {
            let its = part * PART..(part + 1) * PART;
            assert!(
                ranges
                    .iter()
                    .any(|range| range.start <= its.start && its.end <= range.end)
            );
        }
        // The longest gap is not among what is read.
        let middle = 50 * 40 * PART;
        assert!(!ranges.iter().any(|range| range.contains(&middle)));
    }

    #[test]
    fn it_ends_once_and_what_is_wanted_later_is_not_noted() {
        let wanted = Wanted::new(SIZE);
        wanted.add(0..1);
        assert!(!wanted.is_done(1000, 50) && !wanted.is_done(1049, 50));
        assert!(wanted.is_done(1050, 50));
        assert!(!wanted.is_done(2000, 50));
        wanted.add(7 * PART..8 * PART);
        assert_eq!(
            noted(&wanted).into_iter().reduce(|_, _| 0..0),
            Some(0..PART)
        );
    }
}
