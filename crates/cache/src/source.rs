//! The words that units were made from: enough to know them again, and those that someone asks for.
//!
//! Many units are kept that nobody runs for a while, and their words took a fifth of what is kept about one.
//! So of all of them there is a SHA-256 digest alone, which is as good as the words to compare with. The words
//! themselves are there for the instructions that the runtime may have to do, or tell of, by hand.
use alloc::vec::Vec;

use unit::{Reloc, Stub, Unit, locate};

use crate::reader::{Reader, Short, list, number};
use crate::sha256::Hash;

/// The digest of all words of its ranges. The start and end of each range, in 2 bytes each. For each word a bit, set if it
/// is kept. The words that are.
#[derive(Clone, Copy)]
pub(crate) struct Source<'a> {
    digest: &'a [u8; DIGEST],
    ranges: &'a [[u8; 4]],
    bits: &'a [[u8; 4]],
    kept: &'a [[u8; 4]],
}

const DIGEST: usize = 32;

/// Adds the source of a unit to `bytes`. `words` is the page's, and holds all that the unit uses: 65,535 at most.
pub(crate) fn pack(bytes: &mut Vec<u8>, unit: &Unit, words: &[u32]) {
    let used = || unit.used.iter().flat_map(Clone::clone);
    let its = unit.used.iter();
    let its = its.map(|range| &words[range.start as usize..range.end as usize]);
    bytes.extend(digest(its));
    let ranges = unit.used.iter();
    list(
        bytes,
        ranges.map(|range| (range.end << 16 | range.start).to_le_bytes()),
    );

    let count: usize = unit.used.iter().map(|range| range.len()).sum();
    let mut bits = alloc::vec![0_u32; count.div_ceil(32)];
    let mut keep = |word: u32| {
        if let Some(n) = place(unit.used.iter().map(|range| (range.start, range.end)), word) {
            bits[n / 32] |= 1 << (n % 32);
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
    list(bytes, bits.iter().map(|bits| bits.to_le_bytes()));
    let start = bytes.len();
    bytes.extend([0; 4]);
    for (n, word) in used().enumerate() {
        if bits[n / 32] >> (n % 32) & 1 != 0 {
            bytes.extend(words[word as usize].to_le_bytes());
        }
    }
    let kept = (bytes.len() - start - 4) / 4;
    bytes[start..start + 4].copy_from_slice(&(kept as u32).to_le_bytes());
}

impl<'a> Source<'a> {
    pub(crate) fn read(read: &mut Reader<'a>) -> Result<Source<'a>, Short> {
        let digest = read.bytes(DIGEST)?.as_array().ok_or(Short)?;
        Ok(Source {
            digest,
            ranges: read.list()?,
            bits: read.list()?,
            kept: read.list()?,
        })
    }

    /// Whether the ranges are sorted, end at `most` or before it, and have as many bits as words.
    pub(crate) fn is_sound(&self, most: u32) -> bool {
        let mut before = 0;
        let mut count = 0;
        for (start, end) in self.ranges() {
            if start < before || end <= start || end > most {
                return false;
            }
            (before, count) = (end, count + end - start);
        }
        count > 0 && self.bits.len() == count.div_ceil(32) as usize
    }

    /// The start and end of each range of words.
    pub(crate) fn ranges(&self) -> impl Iterator<Item = (u32, u32)> + use<'a> {
        let ranges = self.ranges.iter();
        ranges.map(|range| (number(range, 0) & 0xffff, number(range, 0) >> 16))
    }

    /// Whether the unit was made from `word`.
    pub(crate) fn uses(&self, word: u32) -> bool {
        place(self.ranges(), word).is_some()
    }

    /// Whether `page` has the same words where these are from.
    pub(crate) fn is_of(&self, page: &[u32]) -> bool {
        let its = |(start, end)| page.get(start as usize..end as usize);
        self.ranges().all(|range| its(range).is_some())
            && digest(self.ranges().filter_map(its)) == *self.digest
    }

    /// A number for the words and where they are from. Others have another, nearly always.
    pub(crate) fn number(&self) -> u32 {
        self.ranges
            .iter()
            .fold(number(self.digest, 0), |sum, range| {
                (sum ^ number(range, 0)).wrapping_mul(0x0100_0193)
            })
    }

    /// A word, if it is of an instruction that a row begins with and that somebody may ask for.
    pub(crate) fn word(&self, word: u32) -> Option<u32> {
        let n = place(self.ranges(), word)?;
        let bits = |at: usize| self.bits.get(at).map(|bits| u32::from_le_bytes(*bits));
        let last = bits(n / 32)?;
        if last >> (n % 32) & 1 == 0 {
            return None;
        }
        let below = (last & ((1 << (n % 32)) - 1)).count_ones();
        let before = (0..n / 32).filter_map(bits).map(u32::count_ones);
        let index = below + before.sum::<u32>();
        self.kept
            .get(index as usize)
            .map(|word| u32::from_le_bytes(*word))
    }
}

fn digest<'a>(words: impl Iterator<Item = &'a [u32]>) -> [u8; DIGEST] {
    let mut hash = Hash::new();
    words.for_each(|words| hash.add(words));
    let mut bytes = [0; DIGEST];
    for (to, word) in bytes.as_chunks_mut().0.iter_mut().zip(hash.end()) {
        *to = u32::to_le_bytes(word);
    }
    bytes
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
        let mut bytes = Vec::new();
        pack(&mut bytes, &unit, &words);
        let source = Source::read(&mut Reader(&bytes)).unwrap();
        assert!(source.is_sound(98) && !source.is_sound(97));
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
        let mut bytes = Vec::new();
        pack(&mut bytes, &unit, &words);
        let source = Source::read(&mut Reader(&bytes)).unwrap();
        assert!(source.is_sound(98) && !source.is_sound(97));
        for n in 0..100 {
            let used = unit.used.iter().any(|range| range.contains(&(n as u32)));
            words[n] ^= 1 << (n % 32);
            assert_eq!(source.is_of(&words), !used, "{n}");
            words[n] ^= 1 << (n % 32);
        }
        assert!(source.is_of(&words[..98]) && !source.is_of(&words[..97]));
    }
}
