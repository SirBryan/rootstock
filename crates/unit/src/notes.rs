//! What is known of how a page's code runs: [`Notes`]. They are kept with the page across starts, and only the speed of what is made
//! with them depends on them.
use alloc::vec::Vec;
use core::array::from_fn;
use core::cmp::Reverse;

use crate::Words;

/// So many bytes [`Notes::encode`] gives at most.
pub const MOST_BYTES: usize = 512;
/// ARM words of a piece, for which there is one number of samples.
pub const PIECE: usize = 32;
/// Pieces in a page.
pub const PIECES: usize = 4096 / PIECE;
/// What the first byte says. Counted up by any change of the form.
const FORM: u8 = 1;

/// Of a page in one context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notes {
    /// Which ways each of the page's [conditional branches](is_conditional) has taken, by the order of their words.
    ways: Vec<Ways>,
    /// How often a sample was in each piece.
    samples: [u8; PIECES],
    /// Of the branches in hot code, how often they took which. That which closes a loop says how often it goes round.
    pub counted: Vec<Counted>,
    /// Where the indirect branches in hot code led.
    pub jumps: Vec<Jump>,
}

/// The ways of a conditional branch that were taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ways {
    /// To the next word.
    pub on: bool,
    pub jumped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counted {
    /// Which of the page's words the branch is.
    pub word: u16,
    pub on: u16,
    pub jumped: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Jump {
    /// Which of the page's words the branch is.
    pub word: u16,
    /// Up to [`Jump::TARGETS`] and how often it went there, the most usual one first.
    pub to: Vec<(Target, u16)>,
    /// How often it went to any other.
    pub others: u16,
}

impl Jump {
    pub const TARGETS: usize = 4;

    fn times(&self) -> u32 {
        let to = self.to.iter().map(|&(_, times)| u32::from(times));
        to.sum::<u32>() + u32::from(self.others)
    }
}

/// A word of a page that lies so many pages from the one that the notes are of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub page: i8,
    /// The page's hash, by which the translation file finds it.
    pub digest: u64,
    pub word: u16,
}

/// Whether the instruction is B.cond, BC.cond, CBZ, CBNZ, TBZ or TBNZ.
#[must_use]
pub const fn is_conditional(word: u32) -> bool {
    word >> 24 == 0x54 || matches!(word >> 25 & 0x3f, 0x1a | 0x1b)
}

impl Notes {
    /// Of a page of which nothing is known yet.
    #[must_use]
    pub fn new(words: &[u32]) -> Notes {
        let branches = words.iter().filter(|&&word| is_conditional(word));
        Notes {
            ways: branches.map(|_| Ways::default()).collect(),
            samples: [0; PIECES],
            counted: Vec::new(),
            jumps: Vec::new(),
        }
    }

    /// The ways of the `n`th conditional branch of the page.
    #[must_use]
    pub fn ways(&self, n: usize) -> Option<Ways> {
        self.ways.get(n).copied()
    }

    /// The words of the branches that were seen to go on, and of those that were seen to jump: what the translator takes. `words` are the
    /// page's.
    #[must_use]
    pub fn all_ways(&self, words: &[u32]) -> [Words; 2] {
        let [mut on, mut jumped] = [Words::NONE; 2];
        let branches = (0..).zip(words).filter(|&(_, &word)| is_conditional(word));
        for ((at, _), ways) in branches.zip(&self.ways) {
            if ways.on {
                on.add(at);
            }
            if ways.jumped {
                jumped.add(at);
            }
        }
        [on, jumped]
    }

    /// Notes ways of the `n`th conditional branch beside those that are known. Whether one is new.
    pub fn went(&mut self, n: usize, ways: Ways) -> bool {
        let Some(known) = self.ways.get_mut(n) else {
            return false;
        };
        let before = *known;
        known.on |= ways.on;
        known.jumped |= ways.jumped;
        *known != before
    }

    /// The samples of the piece that `word` of the page is in.
    #[must_use]
    pub fn samples(&self, word: usize) -> u8 {
        self.samples.get(word / PIECE).copied().unwrap_or(0)
    }

    /// Adds the samples that each piece got. If one has too many for its number, all are halved, so what was hot long ago is
    /// forgotten in time.
    pub fn met(&mut self, samples: &[u16; PIECES]) {
        let sums: [u32; PIECES] = from_fn(|n| u32::from(self.samples[n]) + u32::from(samples[n]));
        let most = sums.iter().max().map_or(0, |&most| most);
        let halved = (0..).find(|&halved| most >> halved < 256).unwrap_or(0);
        // What was met at all stays more than nothing.
        self.samples =
            sums.map(|sum| (sum >> halved) as u8 | u8::from(sum != 0 && sum >> halved == 0));
    }

    /// The bytes to keep. If they are too many, what was seen least goes first, and the ways last.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let (mut counted, mut jumps) = (self.counted.clone(), self.jumps.clone());
        counted.sort_by_key(|one| Reverse(u32::from(one.on) + u32::from(one.jumped)));
        jumps.sort_by_key(|one| Reverse(one.times()));
        // More have no place anyway, and their numbers are to fit in a byte.
        counted.truncate(MOST_BYTES / 6);
        jumps.truncate(MOST_BYTES / 5);
        loop {
            let bytes = self.bytes(&self.ways, &counted, &jumps);
            if bytes.len() <= MOST_BYTES {
                return bytes;
            }
            if counted.pop().is_none() && jumps.pop().is_none() {
                return self.bytes(&[], &[], &[]);
            }
        }
    }

    fn bytes(&self, ways: &[Ways], counted: &[Counted], jumps: &[Jump]) -> Vec<u8> {
        let mut to = Vec::with_capacity(2 * MOST_BYTES);
        to.push(FORM);
        to.extend((ways.len() as u16).to_le_bytes());
        for four in ways.chunks(4) {
            to.push(four.iter().rev().fold(0, |bits, ways| {
                bits << 2 | u8::from(ways.jumped) << 1 | u8::from(ways.on)
            }));
        }
        let met = (0u8..)
            .zip(self.samples)
            .filter(|&(_, samples)| samples != 0);
        to.push(met.clone().count() as u8);
        to.extend(met.flat_map(|(piece, samples)| [piece, samples]));
        to.push(counted.len() as u8);
        for &Counted { word, on, jumped } in counted {
            to.extend(
                [word, on, jumped]
                    .iter()
                    .flat_map(|half| half.to_le_bytes()),
            );
        }
        to.push(jumps.len() as u8);
        for jump in jumps {
            to.extend(
                [jump.word, jump.others]
                    .iter()
                    .flat_map(|half| half.to_le_bytes()),
            );
            let targets = &jump.to[..jump.to.len().min(Jump::TARGETS)];
            to.push(targets.len() as u8);
            for (target, times) in targets {
                to.extend(target.page.to_le_bytes());
                to.extend(target.digest.to_le_bytes());
                to.extend(
                    [target.word, *times]
                        .iter()
                        .flat_map(|half| half.to_le_bytes()),
                );
            }
        }
        to
    }

    /// What [`Notes::encode`] gave for the page with these words. `None` if it is of another form or damaged. Its ways are missing if they
    /// were left out or are another page's.
    #[must_use]
    pub fn decode(bytes: &[u8], words: &[u32]) -> Option<Notes> {
        let mut from = Bytes(bytes);
        if from.byte()? != FORM {
            return None;
        }
        let mut notes = Notes::new(words);
        let known = usize::from(from.half()?);
        let mut ways = Vec::with_capacity(known + 3);
        for _ in 0..known.div_ceil(4) {
            let bits = from.byte()?;
            let way = |n: usize| bits >> n & 1 != 0;
            ways.extend([0, 2, 4, 6].map(|n| Ways {
                on: way(n),
                jumped: way(n + 1),
            }));
        }
        if known == notes.ways.len() {
            ways.truncate(known);
            notes.ways = ways;
        }
        for _ in 0..from.byte()? {
            let (piece, samples) = (from.byte()?, from.byte()?);
            *notes.samples.get_mut(usize::from(piece))? = samples;
        }
        for _ in 0..from.byte()? {
            let [word, on, jumped] = [from.half()?, from.half()?, from.half()?];
            notes.counted.push(Counted { word, on, jumped });
        }
        for _ in 0..from.byte()? {
            let [word, others] = [from.half()?, from.half()?];
            let mut to = Vec::with_capacity(Jump::TARGETS);
            for _ in 0..from.byte()? {
                let target = Target {
                    page: from.byte()?.cast_signed(),
                    digest: from.take().map(u64::from_le_bytes)?,
                    word: from.half()?,
                };
                to.push((target, from.half()?));
            }
            notes.jumps.push(Jump { word, to, others });
        }
        Some(notes)
    }
}

/// Bytes that are read from the front.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (first, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*first)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take().map(|[byte]| byte)
    }

    fn half(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    const B_NE: u32 = 0x5400_0041;
    const CBZ: u32 = 0xb400_0040;
    const TBNZ: u32 = 0x3700_0040;
    const NOP: u32 = 0xd503_201f;

    /// Every ninth word is a conditional branch: 456 of them.
    fn page() -> Vec<u32> {
        let word = |n: usize| match n % 27 {
            0 => B_NE,
            9 => CBZ,
            18 => TBNZ,
            _ => NOP,
        };
        (0..4096).map(word).collect()
    }

    fn full(words: &[u32]) -> Notes {
        let mut notes = Notes::new(words);
        for n in 0..notes.ways.len() {
            let ways = Ways {
                on: n % 3 != 0,
                jumped: n % 5 == 0,
            };
            assert_eq!(notes.went(n, ways), ways != Ways::default());
            assert!(!notes.went(n, ways), "once is enough");
        }
        notes.met(&from_fn(|n| u16::from(n % 4 == 0) * n as u16));
        let counted = |n: u16| Counted {
            word: 9 * n,
            on: 1000 - n,
            jumped: 7,
        };
        notes.counted = (0..10).map(counted).collect();
        let target = |n: u16| Target {
            page: -3,
            digest: 1 << 63 | u64::from(n),
            word: 4 * n,
        };
        notes.jumps = vec![Jump {
            word: 99,
            to: (0..4).map(|n| (target(n), 100 - n)).collect(),
            others: 3,
        }];
        notes
    }

    #[test]
    fn conditional_branches_are_known_by_their_words() {
        let conditional = [
            B_NE,
            CBZ,
            TBNZ,
            0x3500_0000,
            0x3600_0000,
            0xb5ff_ffff,
            0xb7ff_ffff,
            0x5400_0010,
        ];
        assert!(conditional.into_iter().all(is_conditional));
        // B, BL, BR, RET, ADR, a load of a literal, ANDS.
        let others = [
            0x1400_0000,
            0x9400_0000,
            0xd61f_0000,
            0xd65f_03c0,
            0x1000_0000,
            0x5800_0000,
            0xf200_0000,
            NOP,
        ];
        assert!(!others.into_iter().any(is_conditional));
    }

    #[test]
    fn what_is_kept_comes_back() {
        let words = page();
        let notes = full(&words);
        let bytes = notes.encode();
        assert!(bytes.len() <= MOST_BYTES, "{}", bytes.len());
        assert_eq!(Notes::decode(&bytes, &words), Some(notes));
        let [on, jumped] = full(&words).all_ways(&words);
        for (n, at) in (0..4096).step_by(9).enumerate() {
            assert_eq!([on.has(at), jumped.has(at)], [n % 3 != 0, n % 5 == 0]);
        }
        assert!(!on.has(1) && !jumped.has(1));
        let empty = Notes::new(&words);
        assert_eq!(Notes::decode(&empty.encode(), &words), Some(empty));
    }

    #[test]
    fn what_was_seen_least_goes_first_and_the_ways_last() {
        // So many branches take 1,024 bytes.
        let words = vec![CBZ; 4096];
        let notes = full(&words);
        let back = Notes::decode(&notes.encode(), &words).unwrap();
        assert_eq!(back.samples, notes.samples);
        assert_eq!(back.ways(0), Some(Ways::default()));
        assert!(back.counted.is_empty() && back.jumps.is_empty());

        let words = page();
        let mut notes = full(&words);
        let counted = |n: u16| Counted {
            word: n,
            on: n,
            jumped: 0,
        };
        notes.counted = (0..2000).map(counted).collect();
        let bytes = notes.encode();
        assert!((MOST_BYTES - 5..=MOST_BYTES).contains(&bytes.len()));
        let back = Notes::decode(&bytes, &words).unwrap();
        assert_eq!((&back.ways, &back.jumps), (&notes.ways, &notes.jumps));
        assert_eq!(back.counted.first().map(|one| one.word), Some(1999));
        assert!(back.counted.is_sorted_by(|a, b| a.on > b.on));
    }

    #[test]
    fn damaged_bytes_give_none_or_other_notes() {
        let words = page();
        let bytes = full(&words).encode();
        for len in 0..bytes.len() {
            assert_eq!(Notes::decode(&bytes[..len], &words), None, "{len}");
        }
        for at in 0..bytes.len() * 8 {
            let mut other = bytes.clone();
            other[at / 8] ^= 1 << (at % 8);
            if let Some(notes) = Notes::decode(&other, &words) {
                assert_eq!(notes.ways.len(), 456);
                assert!(notes.encode().len() <= MOST_BYTES);
            }
        }
        assert_eq!(Notes::decode(&[FORM + 1], &words), None);
    }

    #[test]
    fn samples_are_halved_together_and_none_is_forgotten_at_once() {
        let mut notes = Notes::new(&[]);
        let mut samples = [0; PIECES];
        (samples[0], samples[1], samples[2]) = (200, 100, 1);
        let mut add = |samples: &_| {
            notes.met(samples);
            [0, 32, 64, 96].map(|word| notes.samples(word))
        };
        assert_eq!(add(&samples), [200, 100, 1, 0]);
        assert_eq!(add(&samples), [200, 100, 1, 0]);
        samples[0] = u16::MAX;
        assert_eq!(add(&samples), [128, 1, 1, 0]);
    }
}
