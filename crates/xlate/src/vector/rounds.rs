//! Finds the 80 rounds of SHA-512 where a function has all of them in a row, so that they can be done together, in general
//! registers.
//!
//! Nothing here goes by a name, an address or a digest. Each half of a vector register is followed as what it is in the
//! hash's definition: a word, a sum with a constant, a part of the state. An instruction counts only if it makes one of
//! these of others, so any choice of registers is found, and anything else is not. The values that the
//! registers have before the first round get their names from how the rounds use them.

use core::ops::Range;

use a64::{Addr, Crypto2Op, Crypto3Op, Inst, Lanes, Reg, Size, V, V3Op, Wb, decode};

/// The most instructions before the first SHA512H that belong to the rounds.
const BEFORE: u32 = 8;
/// More than any code has for all rounds.
const MOST: usize = 640;
/// The first word that is made of others, and how many rounds, words and constants there are.
const MADE: u8 = 16;
const ALL: u8 = 80;

/// What a half of a register is. The state's A and E behind round `n` are `A(n)` and `E(n)`. Those before the first are
/// of the rounds -1 to -4: B, C and D are the A of earlier rounds, and F, G and H are the E.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Half {
    /// What was there before the rounds: twice the register's number, and one more for the upper half.
    Old(u8),
    /// The sum of two of those, whose names aren't known yet.
    Olds(u8, u8),
    Word(u8),
    /// What SHA512SU0 leaves of a word that SHA512SU1 finishes.
    Begun(u8),
    Constant(u8),
    /// A word with its constant, and the same with H of its round.
    Sum(u8),
    Fed(u8),
    /// What a round adds to D: the new E without it.
    First(u8),
    A(i8),
    E(i8),
}
use Half::{A, Begun, Constant, E, Fed, First, Old, Olds, Sum, Word};

/// The rounds, and what they start from and leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rounds {
    /// Their first word, and how many there are.
    pub(crate) first: u32,
    pub(crate) length: u32,
    /// Which halves have A to H at the start, numbered as in [`Half::Old`].
    pub(crate) state: [u8; 8],
    /// Which registers have the first 16 words, and at the end the last 16; and those with the sums of the first with their constants.
    pub(crate) words: [V; 8],
    pub(crate) sums: [V; 8],
    /// Where the constants of the later words are read, one register after the other: so far from what this register is at
    /// the start, which has `moved` more at the end.
    pub(crate) base: Reg,
    pub(crate) constants: i32,
    pub(crate) moved: i32,
    /// What the registers with a bit in `written` are at the end.
    pub(crate) to: [[Half; 2]; 32],
    pub(crate) written: u32,
}

impl Rounds {
    /// The words of all but the first instruction.
    pub(crate) fn behind_first(&self) -> Range<u32> {
        self.first + 1..self.first + self.length
    }
}

/// Whether this is SHA512H, by the word alone: every unit asks for each of its own.
pub(crate) const fn is_sha512h(word: u32) -> bool {
    word & 0xffe0_fc00 == 0xce60_8000
}

/// The rounds whose first SHA512H is the word `at`. None of them is before `from`.
pub(crate) fn rounds(words: &[u32], from: u32, at: u32) -> Option<Rounds> {
    let from = from.max(at.saturating_sub(BEFORE));
    // As late as they can begin: what stands before that needn't be a part of them. Not with a load: a fault of any of the loads would
    // be told as that one's, as the first instruction speaks for all.
    (from..at).rev().find_map(|first| {
        let words = words.get(first as usize..)?;
        let is_load = matches!(decode(*words.first()?), Inst::VLoad { .. });
        (!is_load).then(|| Way::new().follow(first, words))?
    })
}

/// What is known on the way through the instructions.
struct Way {
    now: [[Half; 2]; 32],
    written: u32,
    /// The names of what the halves were at the start.
    names: [Option<Half>; 64],
    /// The next round, the next word that SHA512SU0 begins, and the next constant.
    round: u8,
    word: u8,
    constant: u8,
    base: Option<Reg>,
    constants: i32,
    moved: i32,
}

impl Way {
    fn new() -> Way {
        Way {
            now: core::array::from_fn(|v| [0, 1].map(|half| Old(2 * v as u8 + half))),
            written: 0,
            names: [None; 64],
            round: 0,
            word: MADE,
            constant: MADE,
            base: None,
            constants: 0,
            moved: 0,
        }
    }

    fn follow(mut self, first: u32, words: &[u32]) -> Option<Rounds> {
        for (at, &word) in (0..).zip(words.iter().take(MOST)) {
            let last = self.step(&decode(word))?;
            if last {
                return self.finish(first, at + 1);
            }
        }
        None
    }

    /// Goes over an instruction. True: it was the last of all rounds. `None`: it is no part of them.
    fn step(&mut self, inst: &Inst) -> Option<bool> {
        let (vd, new) = match *inst {
            Inst::VExt {
                q: true,
                vd,
                vn,
                vm,
                idx: 8,
            } => (vd, [self.of(vn)[1], self.of(vm)[0]]),
            Inst::V3 {
                op: V3Op::Orr,
                lanes: Lanes::Full,
                vd,
                vn,
                vm,
                ..
            } if vn == vm => (vd, self.of(vn)),
            Inst::V3 {
                op: V3Op::Add,
                esz: Size::D,
                lanes: Lanes::Full,
                vd,
                vn,
                vm,
            } => {
                let ([a, b], [c, d]) = (self.of(vn), self.of(vm));
                (vd, [self.sum(a, c)?, self.sum(b, d)?])
            }
            Inst::Crypto3 { op, vd, vn, vm } => (vd, self.crypto(op, vd, vn, vm)?),
            Inst::Crypto2 {
                op: Crypto2Op::Sha512su0,
                vd,
                vn,
            } => {
                let n = two_more(&mut self.word)?;
                let (old, next) = (self.of(vd), self.of(vn)[0]);
                self.are(old, [Word(n - 16), Word(n - 15)])?;
                self.is(next, Word(n - 14))?;
                (vd, [Begun(n), Begun(n + 1)])
            }
            Inst::VLoad {
                size: Size::Q,
                vt,
                addr:
                    Addr::Imm {
                        rn,
                        wb: Wb::No,
                        off,
                    },
            } => {
                self.goes_by(rn)?;
                let n = two_more(&mut self.constant)?;
                if n == MADE {
                    self.constants = self.moved + off;
                }
                let expected = self.constants + 8 * i32::from(n - MADE);
                if self.moved + off != expected {
                    return None;
                }
                (vt, [Constant(n), Constant(n + 1)])
            }
            Inst::AddSubImm {
                sf: true,
                sub,
                s: false,
                rd,
                rn,
                imm,
            } if rd == rn => {
                self.goes_by(rn)?;
                self.moved += if sub { -(imm as i32) } else { imm as i32 };
                // Far more than the table has, and an address with it still fits.
                return (self.moved.abs() < 1 << 16).then_some(false);
            }
            _ => return None,
        };
        self.now[usize::from(vd.0)] = new;
        self.written |= 1 << vd.0;
        // The last rounds' new state may be made in either order.
        let last = [[A(79), A(78)], [E(79), E(78)]];
        Some(last.contains(&new) && last.iter().all(|half| self.now.contains(half)))
    }

    /// There is one register for all addresses, and it is none that means something else.
    fn goes_by(&mut self, base: Reg) -> Option<()> {
        (base.0 < 31 && *self.base.get_or_insert(base) == base).then_some(())
    }

    fn crypto(&mut self, op: Crypto3Op, vd: V, vn: V, vm: V) -> Option<[Half; 2]> {
        let (d, n, m) = (self.of(vd), self.of(vn), self.of(vm));
        Some(match op {
            Crypto3Op::Sha512h => {
                let r = two_more(&mut self.round)?;
                let round = r as i8;
                self.are(n, [E(round - 2), E(round - 3)])?;
                self.are(m, [A(round - 4), E(round - 1)])?;
                self.are(d, [Fed(r + 1), Fed(r)])?;
                [First(r + 1), First(r)]
            }
            Crypto3Op::Sha512h2 => {
                let First(r) = d[1] else { return None };
                let round = r as i8;
                self.is(d[0], First(r + 1))?;
                self.is(n[0], A(round - 3))?;
                self.are(m, [A(round - 1), A(round - 2)])?;
                [A(round + 1), A(round)]
            }
            Crypto3Op::Sha512su1 => {
                let Begun(w) = d[0] else { return None };
                self.is(d[1], Begun(w + 1))?;
                self.are(n, [Word(w - 2), Word(w - 1)])?;
                self.are(m, [Word(w - 7), Word(w - 6)])?;
                [Word(w), Word(w + 1)]
            }
            _ => return None,
        })
    }

    fn of(&self, v: V) -> [Half; 2] {
        self.now[usize::from(v.0)].map(|half| self.named(half))
    }

    fn named(&self, half: Half) -> Half {
        let name = |at: u8| self.names[usize::from(at)];
        match half {
            Old(at) => name(at).unwrap_or(half),
            _ => half,
        }
    }

    /// What comes of an addition.
    fn sum(&mut self, a: Half, b: Half) -> Option<Half> {
        if let (Old(a), Old(b)) = (a, b) {
            return Some(Olds(a, b));
        }
        let of_two = |a, b| match (a, b) {
            (Word(n), Constant(k)) if n == k => Some((Sum(n), b)),
            (E(e), Sum(n) | Old(n)) => {
                let round = (e + 4) as u8;
                (b == Old(n) || n == round).then_some((Fed(round), Sum(round)))
            }
            (First(n), A(_) | Old(_)) => Some((E(n as i8), A(n as i8 - 4))),
            _ => None,
        };
        let (both, name) = of_two(a, b)
            .map(|(both, name)| (both, (b, name)))
            .or_else(|| of_two(b, a).map(|(both, name)| (both, (a, name))))?;
        self.is(name.0, name.1)?;
        Some(both)
    }

    fn are(&mut self, [a, b]: [Half; 2], [is_a, is_b]: [Half; 2]) -> Option<()> {
        self.is(a, is_a)?;
        self.is(b, is_b)
    }

    /// Whether this half is that, or can be, as nothing was known of it: then that is its name from now on.
    fn is(&mut self, half: Half, that: Half) -> Option<()> {
        match (self.named(half), that) {
            (Old(at), _) => {
                // Two halves with one name would have to be the same, and nobody has said that they are.
                let is_free = is_from_before(that) && !self.names.contains(&Some(that));
                is_free.then(|| self.names[usize::from(at)] = Some(that))
            }
            (Olds(a, b), Fed(n)) => {
                let (h, sum) = (E(n as i8 - 4), Sum(n));
                let [e, s] = [[a, b], [b, a]]
                    .into_iter()
                    .find(|&[e, s]| self.fits(e, h) && self.fits(s, sum))?;
                self.is(Old(e), h)?;
                self.is(Old(s), sum)
            }
            (it, _) => (it == that).then_some(()),
        }
    }

    /// Whether what was here at the start is that, going by the register's other half if nothing is known.
    fn fits(&self, at: u8, that: Half) -> bool {
        let beside = match that {
            E(n) => E(n ^ 1),
            Sum(n) => Sum(n ^ 1),
            _ => return false,
        };
        match self.names[usize::from(at)] {
            Some(name) => name == that,
            None => self.names[usize::from(at ^ 1)].is_none_or(|name| name == beside),
        }
    }

    fn finish(self, first: u32, length: u32) -> Option<Rounds> {
        // Everything that they start from has been read by now, and so has a name.
        let place = |name: Half| {
            let at = self.names.iter().position(|&known| known == Some(name));
            at.map(|at| at as u8)
        };
        let mut state = [0; 8];
        for (at, half) in (0..).zip(&mut state) {
            let round = -1 - at % 4;
            *half = place(if at < 4 { A(round) } else { E(round) })?;
        }
        let (mut words, mut sums) = ([V(0); 8], [V(0); 8]);
        for n in 0..8 {
            for (kind, to) in [(Word as fn(u8) -> Half, &mut words), (Sum, &mut sums)] {
                let [low, high] = [place(kind(2 * n))?, place(kind(2 * n + 1))?];
                if low % 2 != 0 || high != low + 1 {
                    return None;
                }
                to[usize::from(n)] = V(low / 2);
            }
        }
        let mut to = self.now;
        for (v, halves) in to.iter_mut().enumerate() {
            *halves = halves.map(|half| self.named(half));
            let is_written = self.written >> v & 1 != 0;
            if is_written && !is_kept(*halves) {
                return None;
            }
        }
        let have_last =
            |(n, v): (u8, &V)| to[usize::from(v.0)] == [Word(64 + 2 * n), Word(65 + 2 * n)];
        if !(0..).zip(&words).all(have_last) {
            return None;
        }
        Some(Rounds {
            first,
            length,
            state,
            words,
            sums,
            base: self.base?,
            constants: self.constants,
            moved: self.moved,
            to,
            written: self.written,
        })
    }
}

/// The number, which is one of a pair's first, and goes on to the next pair.
fn two_more(number: &mut u8) -> Option<u8> {
    let now = *number;
    *number += 2;
    (now < ALL).then_some(now)
}

/// Whether the rounds start from this, and don't make it.
fn is_from_before(half: Half) -> bool {
    match half {
        A(n) | E(n) => n < 0,
        Word(n) | Sum(n) => n < MADE,
        _ => false,
    }
}

/// Whether a register with these halves can be made of what the last rounds leave: two words, or two of the others.
fn is_kept(halves: [Half; 2]) -> bool {
    let is_there = |half| match half {
        Word(n) | Sum(n) => n >= 64,
        First(n) => n >= 76,
        A(n) | E(n) => n >= 72,
        _ => false,
    };
    let [a, b] = halves.map(|half| matches!(half, Word(_)));
    a == b && halves.into_iter().all(is_there)
}

#[cfg(test)]
mod tests {
    use a64_tests::random::Random;
    use a64_tests::sha512::{Block, Choice};

    use super::*;

    fn found(block: &Block) -> Option<Rounds> {
        let words = &block.words;
        let at = words.iter().position(|&word| is_sha512h(word))? as u32;
        rounds(words, 0, at)
    }

    /// Those between the first and the last instruction that `block` says are the rounds'.
    fn is_all(found: &Rounds, block: &Block) -> bool {
        (found.first, found.first + found.length) == (block.rounds.start, block.rounds.end)
    }

    #[test]
    fn rounds_are_found_whatever_registers_they_use() {
        let mut random = Random(11);
        for _ in 0..300 {
            let choice = Choice::any(&mut random);
            let block = Block::new(&choice);
            let found = found(&block).unwrap_or_else(|| panic!("not found: {choice:?}"));
            assert!(is_all(&found, &block), "{found:?} of {choice:?}");
            assert_eq!(found.words.map(|v| u32::from(v.0)), choice.words);
            assert_eq!(found.sums.map(|v| u32::from(v.0)), choice.sums);
            let [ab, cd, ef, gh] = choice.state.map(|v| 2 * v as u8);
            let state = [ab, ab + 1, cd, cd + 1, ef, ef + 1, gh, gh + 1];
            assert_eq!(found.state, state);
            assert_eq!((found.base.0, found.moved), (choice.base as u8, 0x200));
            assert_eq!(found.constants, 0);
        }
    }

    /// What such rounds give is compared in `tests/hashes.rs`, whether they are found or not.
    #[test]
    fn rounds_with_one_word_changed_are_not_found_or_are_others() {
        let block = Block::new(&Choice::USUAL);
        let as_it_is = found(&block).unwrap();
        // The addition behind the last constant may be of any number, and what is behind that may leave its result in another
        // register. The last 16 rounds are 8 instructions for each two.
        let may_differ = block.rounds.end - 8 * 8 - 1;
        let mut random = Random(5);
        for at in block.rounds.clone() {
            for _ in 0..40 {
                let mut other = block.clone();
                // Of a register's number, of what the instruction is, or of anything.
                let bit = random.below(32);
                let word = &mut other.words[at as usize];
                let before = decode(*word);
                *word ^= 1 << bit;
                // LDUR of the same address is no other instruction.
                if decode(*word) != before {
                    let is_right = |found: Rounds| at >= may_differ && found != as_it_is;
                    assert!(found(&other).is_none_or(is_right), "word {at}, bit {bit}");
                }
            }
        }
    }

    #[test]
    fn rounds_with_a_word_too_few_or_too_many_are_not_found() {
        let block = Block::new(&Choice::USUAL);
        for at in block.rounds.clone() {
            let mut less = block.clone();
            less.words.remove(at as usize);
            assert!(
                found(&less).is_none_or(|found| !is_all(&found, &block)),
                "without word {at}"
            );
            let mut more = block.clone();
            more.words.insert(at as usize, 0xd503_201f);
            assert!(
                found(&more).is_none_or(|found| found.first > at),
                "one more at {at}"
            );
        }
    }

    #[test]
    fn rounds_do_not_begin_with_a_load() {
        let mut block = Block::new(&Choice::USUAL);
        // The first constant's load goes before all else.
        let first = block.rounds.start as usize;
        block.words[first..first + 6].rotate_right(1);
        assert!(matches!(decode(block.words[first]), Inst::VLoad { .. }));
        // What moves the constants' address stands before it, and is a part of them then.
        assert_eq!(found(&block).unwrap().first, block.rounds.start - 1);
        block.words[first - 1] = 0xd503_201f;
        assert!(found(&block).is_none());
        // Behind another part of them it may stand anywhere.
        block.words.swap(first, first + 1);
        assert!(is_all(&found(&block).unwrap(), &block));
    }

    #[test]
    fn rounds_that_leave_a_constant_or_the_last_words_elsewhere_are_not_found() {
        let Choice {
            words: [first, second, ..],
            others: [.., constant, free],
            ..
        } = Choice::USUAL;
        let mov = |d: u32, n: u32| 0x4ea0_1c00 | n << 16 | n << 5 | d;
        let block = Block::new(&Choice::USUAL);
        let with = |at: u32, more: &[u32]| {
            let (mut other, at) = (block.clone(), at as usize);
            other.words.splice(at..at, more.iter().copied());
            found(&other)
        };
        let last = block.rounds.end - 1;
        assert!(
            with(last, &[mov(free, first)]).is_some(),
            "a word twice is well"
        );
        let turned = [mov(free, first), mov(first, second), mov(second, free)];
        assert!(
            with(last, &turned).is_none(),
            "two registers changed places"
        );
        // The last 16 rounds are 8 instructions for each two, and need no constant.
        let behind_constants = block.rounds.end - 8 * 8;
        assert!(
            with(behind_constants, &[mov(free, constant)]).is_none(),
            "a constant"
        );
    }

    #[test]
    fn rounds_that_begin_or_end_elsewhere_are_not_found() {
        let block = Block::new(&Choice::USUAL);
        let end = block.rounds.end as usize;
        let mut short = block.clone();
        short.words.truncate(end - 1);
        assert!(found(&short).is_none());
        let at = block
            .words
            .iter()
            .position(|&word| is_sha512h(word))
            .unwrap() as u32;
        assert!(rounds(&block.words, block.rounds.start + 1, at).is_none());
        assert!(
            rounds(&block.words, 0, at + 13).is_none(),
            "the second pair of rounds"
        );
    }
}
