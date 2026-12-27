//! Who calls which code, and what a call comes to, told by the samples.
//!
//! Neither costs the code that runs anything: the host's return stack has the innermost call of a vCPU that is stopped, whatever lies
//! between it and the function that is on now: a branch by a register, a stub, the sending of a message, or a function that ended with a
//! branch to this one. So each sample says that a call led there. A vCPU with an empty return stack says nothing.
//!
//! It may be wrong now and then, and code may have changed since: it is only for speed.
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use a64::{Flow, decode};
use cache::Key;
use unit::Words;

/// Of each question so many answers are given, those with the most samples first.
pub(crate) const USUAL: usize = 2;
/// Known at one time: some 6 MiB. If there are more, all count half, and those that were met once are forgotten.
const MOST: usize = 1 << 16;

/// A word of a page, as the page was when a sample met it: it may be asleep now, or gone, or have other code.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct Site {
    pub(crate) key: Key,
    pub(crate) word: u16,
}

/// Some places, and how many of `all` samples each of them had.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Usual {
    pub(crate) sites: [Option<(Site, u32)>; USUAL],
    /// 0: nothing is known.
    pub(crate) all: u32,
}

impl Usual {
    fn of(mut sites: Vec<(Site, u32)>) -> Usual {
        let all = sites.iter().map(|(_, count)| count).sum();
        // What has as many is given in one order, however it came.
        sites.sort_by(|(a, more), (b, less)| less.cmp(more).then(a.cmp(b)));
        let mut sites = sites.into_iter();
        Usual {
            sites: core::array::from_fn(|_| sites.next()),
            all,
        }
    }
}

/// Adds a place's samples to those that it has.
fn add(to: &mut Vec<(Site, u32)>, site: Site, count: u32) {
    match to.iter_mut().find(|(known, _)| *known == site) {
        Some((_, all)) => *all += count,
        None => to.push((site, count)),
    }
}

/// Samples: the word of a page that they were at, the call that led there, and how many.
type Came = (u16, Site, u32);

/// All that is known. The page that was called into comes first, and then its words, in order.
pub(crate) struct Calls {
    into: BTreeMap<Key, Vec<Came>>,
    from: BTreeMap<Site, Vec<(Site, u32)>>,
    known: usize,
    /// [Where functions begin](starts) in the pages that somebody asked for.
    starts: BTreeMap<Key, Box<Words>>,
    /// Samples whose call was one, and all that named one.
    right: [u32; 2],
}

impl Calls {
    pub(crate) const fn new() -> Calls {
        Calls {
            into: BTreeMap::new(),
            from: BTreeMap::new(),
            known: 0,
            starts: BTreeMap::new(),
            right: [0; 2],
        }
    }

    /// A sample was at a word, and the innermost call then was this one, where the instruction `is` now. `breathe` is called every few
    /// microseconds.
    pub(crate) fn met(&mut self, at: Site, call: Site, is: u32, breathe: &mut impl FnMut()) {
        self.right[1] += 1;
        // The return stack may be wrong, and the page may have got other code since.
        if !matches!(decode(is).flow(), Flow::Call(_) | Flow::CallReg) {
            return;
        }
        self.right[0] += 1;
        if self.known == MOST {
            self.forget(breathe);
        }
        let into = self.into.entry(at.key).or_default();
        match into.binary_search_by_key(&(at.word, call), |&(word, call, _)| (word, call)) {
            Ok(its) => into[its].2 += 1,
            Err(its) => {
                into.insert(its, (at.word, call, 1));
                self.known += 1;
            }
        }
        add(self.from.entry(call).or_default(), at, 1);
    }

    fn forget(&mut self, breathe: &mut impl FnMut()) {
        self.known = 0;
        self.into.retain(|_, came| {
            breathe();
            came.iter_mut().for_each(|(_, _, count)| *count /= 2);
            came.retain(|(_, _, count)| *count > 0);
            self.known += came.len();
            !came.is_empty()
        });
        self.from.retain(|_, to| {
            breathe();
            to.iter_mut().for_each(|(_, count)| *count /= 2);
            to.retain(|(_, count)| *count > 0);
            !to.is_empty()
        });
        self.starts.clear();
    }

    /// The calls that led to some words of a page: BL and BLR. A return from there goes on behind one of them. The call's page
    /// [may not be awake](Site).
    pub(crate) fn callers(&self, key: &Key, has: impl Fn(u16) -> bool) -> Usual {
        let Some(came) = self.into.get(key) else {
            return Usual::default();
        };
        let mut calls = Vec::new();
        for &(word, call, count) in came {
            if has(word) {
                add(&mut calls, call, count);
            }
        }
        Usual::of(calls)
    }

    /// The functions that a call led to, by their first words, whatever lies between. `words` gives a page's. Their pages
    /// [may not be awake](Site).
    pub(crate) fn targets(
        &mut self,
        call: &Site,
        words: &mut impl FnMut(&Key) -> Vec<u32>,
    ) -> Usual {
        let Some(to) = self.from.get(call).cloned() else {
            return Usual::default();
        };
        let mut functions = Vec::new();
        for (Site { key, word }, count) in to {
            if let Some(function) = self.function(Site { key, word }, words) {
                add(&mut functions, function, count);
            }
        }
        Usual::of(functions)
    }

    /// The function that a word is in, by its first one, if that is in the page.
    fn function(
        &mut self,
        Site { key, word }: Site,
        words: &mut impl FnMut(&Key) -> Vec<u32>,
    ) -> Option<Site> {
        let its = self.starts.entry(key);
        let starts = its.or_insert_with(|| Box::new(starts(&words(&key))));
        let word = (0..=word).rev().find(|&word| starts.has(word.into()))?;
        Some(Site { key, word })
    }

    /// For the log, to see what this is worth.
    pub(crate) fn told(
        &mut self,
        words: &mut impl FnMut(&Key) -> Vec<u32>,
        breathe: &mut impl FnMut(),
    ) -> Told {
        let usual =
            |usual: &Usual| -> u32 { usual.sites.iter().flatten().map(|(_, count)| count).sum() };
        let mut told = Told {
            pairs: self.known as u32,
            right: self.right,
            ..Told::default()
        };
        let pages: Vec<Key> = self.into.keys().copied().collect();
        for key in pages {
            breathe();
            let came = self.into.get(&key).cloned().unwrap_or_default();
            let samples: u32 = came.iter().map(|(_, _, count)| count).sum();
            told.samples += samples;
            if samples < 16 {
                continue;
            }
            let mut functions: BTreeMap<Option<Site>, Vec<(Site, u32)>> = BTreeMap::new();
            for (word, call, count) in came {
                let function = self.function(Site { key, word }, words);
                add(functions.entry(function).or_default(), call, count);
            }
            for calls in functions.into_values().map(Usual::of) {
                told.hot[0] += usual(&calls);
                told.hot[1] += calls.all;
            }
        }
        let calls: Vec<Site> = self.from.keys().copied().collect();
        for call in calls {
            breathe();
            let to = self.targets(&call, words);
            if to.all < 4 {
                continue;
            }
            told.calls[0] += usual(&to);
            told.calls[1] += to.all;
        }
        told
    }
}

/// Of each pair of numbers the first is a part of the second.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Told {
    /// Of a word and a call, that are known now.
    pub(crate) pairs: u32,
    /// That they had.
    pub(crate) samples: u32,
    /// Those in pages with 16 or more: led there by one of the two most usual calls of their function.
    pub(crate) hot: [u32; 2],
    /// Those of calls with four or more: in one of the two most usual functions of their call.
    pub(crate) calls: [u32; 2],
    /// Of all that ever named a call: there was one.
    pub(crate) right: [u32; 2],
}

/// The words of a page that a function begins at, as far as one can tell.
///
/// What a call of the page goes to does. Else it is a word behind one that goes nowhere but away, or one that signs the address to
/// return to, if no branch leads from in front of it to behind it or back: such a branch stays in its function, unless it goes over the
/// start of another.
fn starts(words: &[u32]) -> Words {
    let to = |word: usize, bytes: i64| {
        let to = usize::try_from(word as i64 + bytes / 4).ok()?;
        (to < words.len()).then_some(to)
    };
    let flows: Vec<Flow> = words.iter().map(|&word| decode(word).flow()).collect();
    let mut called = Words::NONE;
    for (word, flow) in flows.iter().enumerate() {
        if let Flow::Call(bytes) = flow
            && let Some(to) = to(word, *bytes)
        {
            called.add(to as u32);
        }
    }
    let is_end = |flow: &Flow| matches!(flow, Flow::Jump(_) | Flow::JumpReg | Flow::Ret);
    let ends = |word: usize| is_end(&flows[word]) || is_over(words[word]);
    // How many such starts there are up to a word, and with it.
    let mut sure = Vec::with_capacity(words.len());
    let mut count = 0_u32;
    for (word, &its) in words.iter().enumerate() {
        let behind = word > 0 && (ends(word - 1) || matches!(flows[word - 1], Flow::Call(_)));
        count += u32::from(called.has(word as u32) || signs(its) && behind);
        sure.push(count);
    }
    // Of each word, how many more branches lead over what is in front of it than over what is in front of the one before.
    let mut over = alloc::vec![0_i32; words.len() + 1];
    for (word, flow) in flows.iter().enumerate() {
        let (bytes, is_sure) = match flow {
            Flow::Cond(bytes) => (*bytes, true),
            Flow::Jump(bytes) => (*bytes, false),
            _ => continue,
        };
        let to = match to(word, bytes) {
            Some(to) => to,
            None if !is_sure => continue,
            None if bytes < 0 => 0,
            None => words.len() - 1,
        };
        let (first, last) = (word.min(to), word.max(to));
        if is_sure || sure[last] == sure[first] {
            over[first + 1] += 1;
            over[last + 1] -= 1;
        }
    }
    let mut starts = called;
    let (mut lead, mut is_behind) = (0, false);
    for (word, &its) in words.iter().enumerate() {
        lead += over[word];
        let fills = its == 0 || its == NOP;
        if lead == 0 && (is_behind && !fills || signs(its)) {
            starts.add(word as u32);
        }
        is_behind = ends(word) || is_behind && fills;
    }
    starts
}

const NOP: u32 = 0xd503_201f;

/// PACIASP or PACIBSP.
const fn signs(word: u32) -> bool {
    word | 0x40 == 0xd503_237f
}

/// BRK, or no instruction: nothing goes on behind it.
const fn is_over(word: u32) -> bool {
    word >> 21 == 0x6a1 || word >> 16 == 0
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use unit::Ctx;

    const RET: u32 = 0xd65f_03c0;
    const BR: u32 = 0xd61f_0200;
    const PACIBSP: u32 = 0xd503_237f;
    const ADD: u32 = 0x9100_0400;

    fn b(words: i32) -> u32 {
        0x1400_0000 | words as u32 & 0x3ff_ffff
    }
    fn bl(words: i32) -> u32 {
        b(words) | 1 << 31
    }
    fn cbz(words: i32) -> u32 {
        0xb400_0000 | (words as u32 & 0x7_ffff) << 5
    }
    fn page(number: u64) -> Key {
        Key {
            frame: number << 14,
            va_page: number << 14,
            ctx: Ctx(0),
        }
    }
    fn at(number: u64, word: u16) -> Site {
        Site {
            key: page(number),
            word,
        }
    }
    fn some(words: &[u32]) -> Vec<u32> {
        let its = starts(words);
        (0..words.len() as u32)
            .filter(|&word| its.has(word))
            .collect()
    }
    fn known(samples: &[(Site, Site, u32)]) -> Calls {
        let mut calls = Calls::new();
        for &(to, call, count) in samples {
            (0..count).for_each(|_| calls.met(to, call, bl(9), &mut || {}));
        }
        calls
    }

    #[test]
    fn a_function_begins_behind_the_end_of_another() {
        // Up to the first end nobody can tell: that function may have begun in the page in front.
        assert_eq!(
            some(&[ADD, RET, ADD, ADD, RET, ADD, BR, NOP, ADD]),
            [2, 5, 8]
        );
        // One that returns in its middle, by branches on and back.
        assert_eq!(
            some(&[RET, ADD, cbz(3), ADD, RET, ADD, cbz(-3), RET, ADD]),
            [1, 8]
        );
        // It looks whether there is something to do before it signs.
        assert_eq!(some(&[RET, cbz(4), PACIBSP, ADD, RET, ADD, RET]), [1]);
    }

    #[test]
    fn a_branch_to_another_function_joins_none() {
        // To one that signs, and to one that is called.
        assert_eq!(some(&[RET, ADD, b(3), ADD, RET, PACIBSP, RET]), [1, 3, 5]);
        assert_eq!(some(&[RET, ADD, b(3), bl(2), RET, ADD, RET]), [1, 3, 5]);
        // But one to its own end does.
        assert_eq!(some(&[RET, ADD, b(3), ADD, RET, ADD, RET]), [1]);
        // One that signs behind a call that doesn't come back.
        assert_eq!(some(&[RET, bl(90), PACIBSP, RET]), [1, 2]);
    }

    #[test]
    fn a_call_goes_to_the_functions_that_its_samples_were_in() {
        let words = [RET, ADD, ADD, RET, ADD, ADD, RET];
        let call = at(1, 7);
        let mut calls = known(&[
            (at(2, 2), call, 3),
            (at(2, 1), call, 2),
            (at(2, 5), call, 4),
            (at(3, 2), call, 1),
            // In front of all that begins in its page.
            (at(2, 0), call, 9),
            (at(2, 5), at(1, 8), 1),
        ]);
        let mut reads = 0;
        let mut read = |_: &Key| {
            reads += 1;
            words.to_vec()
        };
        let to = calls.targets(&call, &mut read);
        assert_eq!(to.sites, [Some((at(2, 1), 5)), Some((at(2, 4), 4))]);
        assert_eq!(to.all, 10);
        assert_eq!(calls.targets(&at(1, 9), &mut read), Usual::default());
        assert_eq!(
            calls.targets(&at(1, 8), &mut read).sites,
            [Some((at(2, 4), 1)), None]
        );
        assert_eq!(reads, 2);
    }

    #[test]
    fn a_function_is_called_from_where_its_samples_came() {
        let calls = known(&[
            (at(2, 1), at(1, 7), 2),
            (at(2, 2), at(1, 7), 1),
            (at(2, 2), at(4, 7), 5),
            (at(2, 3), at(5, 7), 1),
            (at(2, 9), at(6, 7), 8),
        ]);
        let of =
            |words: core::ops::Range<u16>| calls.callers(&page(2), |word| words.contains(&word));
        assert_eq!(of(1..4).sites, [Some((at(4, 7), 5)), Some((at(1, 7), 3))]);
        assert_eq!(of(1..4).all, 9);
        assert_eq!(of(4..9), Usual::default());
        assert_eq!(calls.callers(&page(3), |_| true), Usual::default());
    }

    #[test]
    fn what_was_met_once_is_forgotten_when_there_is_too_much() {
        let mut calls = known(&[(at(2, 1), at(1, 7), 4)]);
        for number in 0..MOST as u64 {
            calls.met(
                at(3 + number / 4096, (number % 4096) as u16),
                at(1, 8),
                bl(9),
                &mut || {},
            );
        }
        assert_eq!(calls.known, 2);
        assert_eq!(calls.callers(&page(2), |_| true).all, 2);
        assert_eq!((calls.into.len(), calls.from.len()), (2, 2));
    }

    #[test]
    fn it_tells_how_usual_the_most_usual_ones_are() {
        let words = vec![RET, ADD, bl(3), ADD, RET, ADD, ADD, RET];
        let mut calls = known(&[
            (at(1, 6), at(1, 2), 12),
            (at(2, 1), at(1, 2), 3),
            (at(1, 6), at(2, 2), 2),
            (at(1, 5), at(3, 2), 2),
        ]);
        // No call is there: the page has other code by now.
        calls.met(at(1, 6), at(1, 3), ADD, &mut || {});
        let told = calls.told(&mut |_| words.clone(), &mut || {});
        let is = Told {
            pairs: 4,
            samples: 19,
            hot: [14, 16],
            calls: [15, 15],
            right: [19, 20],
        };
        assert_eq!(told, is);
    }
}
