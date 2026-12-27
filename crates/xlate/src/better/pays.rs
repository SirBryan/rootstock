//! Whether a region is worth its place: the bytes of the host's code that the path runs through in the quick version, against those of
//! the region.
//!
//! Bytes stand for time: what differs between the two versions of the same instructions is how many moves there are, and those are all
//! alike. What takes longer than its bytes say is added.

use alloc::vec::Vec;

use a64::{Flow, decode};
use unit::{Unit, Words};

use super::quick::Place;
use super::trace::Do;
use super::{Improve, Region, Turns};
use crate::maker::LIMIT;
use crate::{Buffers, Request, translate_with};

/// A way from one quick unit to another that looks the address up, or one that goes to a unit of another page.
const LOOKUP: usize = 100;
const LINK: usize = 30;
/// A way out of a loop's region and into it again, beside the code for it: a branch that was not foreseen, and the turn in front of the
/// loop.
const LEAVES: usize = 400;
/// The same of a way that is over.
const ENDS: usize = 60;

/// The quick units that a path comes through.
struct Quick<'a> {
    asked: &'a Improve<'a>,
    /// The page, the unit, and for each word of the page the first of its rows, and one behind.
    units: Vec<(u32, Unit, Vec<u16>)>,
    now: Option<usize>,
    /// Up to this word one row has them all.
    done: core::ops::Range<u32>,
    buffers: Buffers,
}

impl Quick<'_> {
    /// The bytes of the code that `word` is, behind the one before it.
    fn bytes(&mut self, before: Option<u32>, word: u32) -> usize {
        if self.done.contains(&word) && before == Some(word.wrapping_sub(1)) {
            return 0;
        }
        let page = word / Place::WORDS;
        let at = word % Place::WORDS;
        let row = |unit: &(u32, Unit, Vec<u16>)| match unit.2.get(at as usize) {
            Some(&row) if unit.0 == page && row > 0 => Some(usize::from(row) - 1),
            _ => None,
        };
        let mut more = 0;
        let known = self.now.filter(|&now| row(&self.units[now]).is_some());
        let now = known.unwrap_or_else(|| {
            let from = before.and_then(|word| self.asked.words.get(word as usize));
            let from = from.map(|&word| decode(word).flow());
            more = match from {
                Some(Flow::JumpReg | Flow::CallReg) => LOOKUP,
                Some(_) => LINK,
                None => 0,
            };
            self.enter(page, at)
        });
        self.now = Some(now);
        let Some(first) = row(&self.units[now]) else {
            return more;
        };
        let unit = &self.units[now].1;
        let rows = &unit.side[first..];
        let of = rows[0].word;
        let end = rows.iter().find(|row| row.word != of);
        let end = end.map_or(unit.code.len(), |row| row.host as usize);
        let start = page * Place::WORDS + of;
        self.done = start..start + u32::from(rows[0].len);
        more + end - rows[0].host as usize
    }

    /// The unit that is entered there.
    fn enter(&mut self, page: u32, at: u32) -> usize {
        (self.asked.breathe)();
        let has = |unit: &(u32, Unit, Vec<u16>)| {
            unit.0 == page && unit.1.entries.iter().any(|entry| entry.word == at)
        };
        if let Some(known) = self.units.iter().position(has) {
            return known;
        }
        let first = (page * Place::WORDS) as usize;
        let words = self.asked.words.get(first..).unwrap_or_default();
        let request = Request {
            words: &words[..words.len().min(Place::WORDS as usize)],
            entry: at,
            ctx: self.asked.ctx,
            tagged: &[],
            ends: &Words::NONE,
            splits: &Words::NONE,
            ways: None,
            plan: self.asked.plan,
            limit: LIMIT,
        };
        let mut unit = Unit::default();
        translate_with(
            &mut self.buffers,
            &request,
            &mut |_, _: &mut [u8]| false,
            &mut unit,
        );
        let mut rows = alloc::vec![0; Place::WORDS as usize];
        for (index, row) in (1..u16::MAX).zip(&unit.side) {
            for word in row.word..row.word + u32::from(row.len) {
                if let Some(first @ 0) = rows.get_mut(word as usize) {
                    *first = index;
                }
            }
        }
        self.units.push((page, unit, rows));
        self.units.len() - 1
    }
}

impl Region {
    /// Whether it is likely to be faster than quick units are. `bytes` are those of the main way's code, and of each beside it.
    #[inline(never)]
    pub(super) fn pays(&self, asked: &Improve<'_>, turns: &Turns<'_>, bytes: &[usize]) -> bool {
        let leaves = self.leaves();
        let mut quick = Quick {
            asked,
            units: Vec::new(),
            now: None,
            done: 0..0,
            buffers: Buffers::default(),
        };
        let mut before = None;
        let (mut was, mut is) = (0, turns.long * LEAVES);
        for (index, turn) in turns.all.iter().enumerate() {
            if !self.loops {
                (quick.now, before) = (None, None);
            }
            // Behind the end of a way without a loop there is the quick version again.
            let ran = 1 + turn.len().min(self.first.met.len() - 1);
            let of_turn = &turn[..if self.loops { turn.len() } else { ran - 1 }];
            let words = of_turn.iter().map(|&word| u32::from(word));
            (asked.breathe)();
            for word in core::iter::once(turns.head).chain(words) {
                was += quick.bytes(before, word);
                before = Some(word);
            }
            if leaves.contains(&index) {
                is += LEAVES;
            }
        }
        // The turns that leave are taken for as long in the region as those that stay.
        let mut main = turns.count();
        for (index, one) in self.beside.iter().enumerate() {
            main -= one.turns.min(main);
            is += one.turns * (bytes[index + 1] + self.in_front(index, bytes));
        }
        is += main * bytes[0];
        if !self.loops {
            is += turns.count() * ENDS;
        }
        // Nothing is gained by a few bytes.
        is + is / 16 < was
    }

    /// The bytes that a way beside another one runs through before it comes to where they part.
    fn in_front(&self, index: usize, bytes: &[usize]) -> usize {
        let (number, op) = self.beside[index].from;
        let way = number.saturating_sub(1);
        let ops = self.all().nth(number).map_or(0, |way| way.ops.len());
        let part = bytes[way] * op / ops.max(1);
        let more = way.checked_sub(1).filter(|&way| way < index);
        part + more.map_or(0, |way| self.in_front(way, bytes))
    }

    /// The turns that take a way out.
    fn leaves(&self) -> Vec<usize> {
        let mut leaves = Vec::new();
        for (number, way) in self.all().enumerate().skip(usize::from(self.loops)) {
            for (index, op) in way.ops.iter().enumerate() {
                if let Do::If { then, .. } | Do::Tests { then, .. } | Do::Is { then, .. } = &op.what
                    && !self.beside.iter().any(|one| one.from == (number, index))
                {
                    leaves.extend_from_slice(&then.turns);
                }
            }
        }
        leaves
    }
}
