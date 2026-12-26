//! The words that units were made from: enough to know them again, and those that someone asks for.
//!
//! Many units are kept that nobody runs for a while, and their words took a fifth of what is kept about one.
//! So of all of them there is a SHA-256 digest alone, which is as good as the words to compare with. The words
//! themselves are there for the instructions that the runtime may have to do, or tell of, by hand.
use alloc::boxed::Box;
use alloc::vec::Vec;

use unit::{Reloc, Stub, Unit, locate};

use crate::sha256::Hash;

const DIGEST: usize = 8;

/// The digest of all words. How many ranges there are, and the start and end of each. For each word a bit, set if
/// it is kept. The words that are.
pub(crate) struct Source(Box<[u32]>);

impl Source {
    /// `words` is the page's, and holds all that the unit uses.
    pub(crate) fn new(unit: &Unit, words: &[u32]) -> Source {
        let used = || unit.used.iter().flat_map(Clone::clone);
        let count = used().count();
        let mut data = Vec::with_capacity(
            DIGEST + 1 + 2 * unit.used.len() + count.div_ceil(32) + count.min(unit.side.len()),
        );
        let its = unit
            .used
            .iter()
            .map(|range| &words[range.start as usize..range.end as usize]);
        data.extend(digest(its));
        data.push(unit.used.len() as u32);
        data.extend(unit.used.iter().flat_map(|range| [range.start, range.end]));

        let bits = data.len();
        data.resize(bits + count.div_ceil(32), 0);
        let mut keep = |word: u32| {
            if let Some(n) = place(unit.used.iter().map(|range| (range.start, range.end)), word) {
                data[bits + n / 32] |= 1 << (n % 32);
            }
        };
        for row in &unit.side {
            if words
                .get(row.word as usize)
                .is_some_and(|&word| may_be_asked_for(word))
            {
                keep(row.word);
            }
        }
        for reloc in &unit.relocs {
            if let Reloc::Stub { at, id } = *reloc
                && !matches!(id, Stub::Lookup | Stub::Link)
                && let Some(row) = locate(&unit.side, at)
            {
                keep(row.word);
            }
        }
        for (n, word) in used().enumerate() {
            if data[bits + n / 32] >> (n % 32) & 1 != 0 {
                data.push(words[word as usize]);
            }
        }
        Source(data.into())
    }

    /// The start and end of each range of words.
    pub(crate) fn ranges(&self) -> impl Iterator<Item = (u32, u32)> {
        let ranges = self.split().0.as_chunks::<2>().0;
        ranges.iter().map(|&[start, end]| (start, end))
    }

    /// Whether `page` has the same words where these are from.
    pub(crate) fn is_of(&self, page: &[u32]) -> bool {
        let its = |(start, end)| page.get(start as usize..end as usize);
        self.ranges().all(|range| its(range).is_some())
            && digest(self.ranges().filter_map(its)) == self.0[..DIGEST]
    }

    /// A word, if it is of an instruction that a row begins with and that somebody may ask for.
    pub(crate) fn word(&self, word: u32) -> Option<u32> {
        let n = place(self.ranges(), word)?;
        let count: u32 = self.ranges().map(|(start, end)| end - start).sum();
        let (bits, kept) = self
            .split()
            .1
            .split_at_checked(count.div_ceil(32) as usize)?;
        let (before, last) = (&bits[..n / 32], bits[n / 32]);
        if last >> (n % 32) & 1 == 0 {
            return None;
        }
        let below = (last & ((1 << (n % 32)) - 1)).count_ones();
        let index = below + before.iter().map(|bits| bits.count_ones()).sum::<u32>();
        kept.get(index as usize).copied()
    }

    pub(crate) fn data(&self) -> &[u32] {
        &self.0
    }

    /// The ranges, two words each, and what is behind them.
    fn split(&self) -> (&[u32], &[u32]) {
        let (ranges, rest) = self.0[DIGEST..].split_first().unwrap_or((&0, &[]));
        rest.split_at(*ranges as usize * 2)
    }
}

fn digest<'a>(words: impl Iterator<Item = &'a [u32]>) -> [u32; DIGEST] {
    let mut hash = Hash::new();
    words.for_each(|words| hash.add(words));
    hash.end()
}

/// Which one of all words in the ranges a word is.
fn place(ranges: impl Iterator<Item = (u32, u32)>, word: u32) -> Option<usize> {
    let mut before = 0;
    for (start, end) in ranges {
        if (start..end).contains(&word) {
            return Some((before + word - start) as usize);
        }
        before += end - start;
    }
    None
}

/// Whether the CPU may leave the code of an instruction where it stands, for a fault or a trap: not that of
/// integer arithmetic, nor of a branch. Where the translator had such a one done by hand, there is a stub.
const fn may_be_asked_for(word: u32) -> bool {
    /// Data processing with an immediate, and with registers.
    const IMMEDIATE: u32 = 0b100;
    const REGISTERS: u32 = 0b101;
    let is_branch = matches!(word >> 26 & 0x1f, 0b00101) // B, BL
        || matches!(word >> 24 & 0x7e, 0b011_0100 | 0b011_0110) // CBZ, TBZ and their opposites
        || word >> 24 == 0b0101_0100; // B.cond
    !(is_branch || word >> 26 & 7 == IMMEDIATE || word >> 25 & 7 == REGISTERS)
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use unit::{FlagsAt, MapId, Row};

    use super::*;

    const ADD: u32 = 0x8b02_0020;
    const MOV: u32 = 0xd280_0000;
    const B: u32 = 0x1400_0001;
    const CBZ: u32 = 0xb400_0040;
    const TBNZ: u32 = 0x3700_0040;
    const B_EQ: u32 = 0x5400_0040;
    const LDR: u32 = 0xf940_0020;
    const STP: u32 = 0xa900_0440;
    const LDR_V: u32 = 0x3dc0_0020;
    const FADD: u32 = 0x1e62_2820;
    const MSR: u32 = 0xd518_1000;
    const SVC: u32 = 0xd400_0001;
    const ERET: u32 = 0xd69f_03e0;
    const UDF: u32 = 0;

    /// A page, and a unit of two ranges of it with a row of 4 bytes for each instruction but the last of the first
    /// range.
    fn page() -> (Vec<u32>, Unit) {
        let mut words = vec![ADD; 4096];
        words[3..11].copy_from_slice(&[MOV, B, LDR, CBZ, STP, TBNZ, FADD, LDR]);
        words[90..98].copy_from_slice(&[MSR, B_EQ, SVC, LDR_V, ERET, ADD, UDF, ADD]);
        let used = vec![3..11, 60..98];
        let row = |(n, word)| Row {
            host: n as u32 * 4,
            word,
            len: 1,
            flags: FlagsAt::Saved,
            map: MapId::PLAN,
            commit: 0,
        };
        let rows = (3..10).chain(60..98);
        let relocs = [(Stub::Lookup, 5), (Stub::Op(3), 44)];
        let unit = Unit {
            side: rows.enumerate().map(row).collect(),
            used,
            relocs: relocs
                .map(|(id, row)| Reloc::Stub {
                    at: row * 4 + 1,
                    id,
                })
                .into(),
            ..Unit::default()
        };
        (words, unit)
    }

    #[test]
    fn a_word_is_there_if_the_cpu_or_a_stub_may_ask_for_it() {
        let (words, unit) = page();
        let source = Source::new(&unit, &words);
        let there: Vec<u32> = (0..4096).filter(|&n| source.word(n).is_some()).collect();
        // The last one is arithmetic with a stub.
        assert_eq!(there, [5, 7, 9, 90, 92, 93, 94, 96, 97]);
        for n in there {
            assert_eq!(source.word(n), Some(words[n as usize]));
        }
    }

    #[test]
    fn a_page_is_the_same_if_every_word_used_is() {
        let (mut words, unit) = page();
        let source = Source::new(&unit, &words);
        for n in 0..100 {
            let used = unit.used.iter().any(|range| range.contains(&(n as u32)));
            words[n] ^= 1 << (n % 32);
            assert_eq!(source.is_of(&words), !used, "{n}");
            words[n] ^= 1 << (n % 32);
        }
        assert!(source.is_of(&words[..98]) && !source.is_of(&words[..97]));
    }
}
