//! The way that hot code goes, told without running it: from a word on, by which sides of the conditional branches have run, by where
//! units are linked to, and by the samples.
//!
//! A branch of which one side has run goes there. If both have, the samples say how often it goes which way, and a side that none was
//! met in is not gone to beside one where some were. If there are none at all, a loop goes round, and any other branch goes on. It may be wrong
//! about any of this: it is only for speed.
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;

use a64::{Flow, decode};
use cache::{Key, Lead};
use unit::Words;

pub(crate) const PAGE_WORDS: usize = 4096;
/// As many as a region has, and no way comes through more.
const PAGES: usize = cache::REGION_PAGES;
/// Goes from one word, and the words of each.
const GOES: usize = 8;
const LONGEST: usize = 512;
/// So many words from where a side begins are looked at for samples: some of its first straight piece.
const PIECE: u16 = 12;
/// A loop without a sample behind it goes round so often before it is left.
const ROUNDS: u32 = 8;
/// Calls inside of one another.
const DEEPEST: usize = 32;

/// A page of code, and what is known of how it runs.
pub(crate) struct Ground {
    pub(crate) key: Key,
    pub(crate) words: Vec<u32>,
    /// The conditional branches that have gone on, and those that have jumped.
    pub(crate) ways: [Words; 2],
    /// Sorted by the word they are from.
    pub(crate) leads: Vec<Lead>,
    /// Words that samples were at, in order, and how many.
    pub(crate) met: Vec<(u16, u16)>,
}

impl Ground {
    fn flow(&self, word: u16) -> Flow {
        let word = self.words.get(usize::from(word));
        word.map_or(Flow::Exception, |&word| decode(word).flow())
    }

    /// Whether a word leads straight to one that no program goes on behind.
    fn is_the_end(&self, from: u16) -> bool {
        let mut some = (from..from + PIECE).map(|word| self.flow(word));
        some.find(|flow| *flow != Flow::Next) == Some(Flow::Exception)
    }

    /// The samples in some words.
    fn samples(&self, from: u16, until: u16) -> u32 {
        let first = self.met.partition_point(|&(word, _)| word < from);
        let its = self.met[first..]
            .iter()
            .take_while(|(word, _)| *word < until);
        its.map(|&(_, count)| u32::from(count)).sum()
    }
}

/// What a walk asks for as it goes.
pub(crate) trait Land {
    /// `None`: nothing is known of how that page runs.
    fn ground(&mut self, key: &Key) -> Option<Rc<Ground>>;

    /// Who mostly calls the function of a page that some of these words are of: where the calls are, and how many samples say so.
    fn callers(&mut self, key: &Key, has: &dyn Fn(u32) -> bool) -> Usual;

    /// Where the function mostly begins that the call at a word leads to, whatever is between.
    fn called(&mut self, key: &Key, word: u16) -> Usual;
}

/// Up to two places, and how often each was met.
pub(crate) type Usual = [Option<(Key, u16, u32)>; 2];

/// A place in the pages that a way comes through: which of them, and the word.
pub(crate) type Place = (usize, u16);

/// A way through some pages, which are looked up as it comes to them.
pub(crate) struct Walk<'a> {
    land: &'a mut dyn Land,
    pub(crate) grounds: Vec<Rc<Ground>>,
    /// Pages of which nothing was known where a way came to them.
    pub(crate) unknown: Vec<Key>,
    /// The callers of the functions that were left where a go had no call of them, by where it began in each.
    callers: BTreeMap<Place, Usual>,
    called: BTreeMap<Place, Usual>,
    chance: u64,
    /// How the last go ended that was not long enough, and where.
    pub(crate) last: (End, Place),
    /// How many goes ended in which way, by [`End`].
    pub(crate) ended: [u32; End::ALL],
}

/// Why a go is over.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum End {
    /// It was long enough.
    Long,
    /// A return without a call: nobody says who called the function that it began in.
    Return,
    /// A branch by a register that is linked to no place.
    Register,
    /// Out of the page, by a way that isn't linked.
    Link,
    /// To a page of which nothing is known, or one too many.
    Page,
    /// SVC and the like, or calls too deep.
    Other,
}

impl End {
    pub(crate) const ALL: usize = 6;
}

impl<'a> Walk<'a> {
    /// It begins in this page.
    pub(crate) fn new(first: Rc<Ground>, land: &'a mut dyn Land) -> Walk<'a> {
        Walk {
            chance: first.key.va_page | 1,
            grounds: alloc::vec![first],
            land,
            callers: BTreeMap::new(),
            called: BTreeMap::new(),
            unknown: Vec::new(),
            last: (End::Long, (0, 0)),
            ended: [0; End::ALL],
        }
    }

    /// Some goes from a word of one of its pages, one after the other with `gap` behind each. The words of a page follow those of the one
    /// before it by number.
    pub(crate) fn goes(&mut self, from: Place, gap: u16) -> Vec<u16> {
        let mut words = Vec::new();
        for _ in 0..GOES {
            self.go(from, &mut words);
            words.push(gap);
        }
        words
    }

    fn go(&mut self, from: Place, words: &mut Vec<u16>) {
        let mut at = from;
        // Where it began in a function that it has no call of, and with which of the words.
        let mut since = (from, words.len());
        // And whether it was asked yet where that call leads: whoever jumps on by a register twice would come to the same place for ever.
        let mut calls: Vec<(Place, bool)> = Vec::new();
        // How often each loop that is on now went round.
        let mut rounds: Vec<(Place, u32)> = Vec::new();
        for _ in 0..LONGEST {
            let (page, word) = at;
            words.push((page * PAGE_WORDS) as u16 + word);
            let ground = &self.grounds[page];
            let flow = ground.flow(word);
            let next = match flow {
                Flow::Next => self.on(at),
                Flow::Jump(bytes) => self.by(at, bytes),
                Flow::Call(bytes) => {
                    calls.push((at, false));
                    self.by(at, bytes)
                }
                Flow::CallReg => {
                    calls.push((at, false));
                    self.usual(at, calls.last_mut())
                }
                Flow::JumpReg => self.usual(at, calls.last_mut()),
                Flow::Ret => {
                    let call = calls.pop().map(|(call, _)| call);
                    let call = call.or_else(|| self.caller(since, words));
                    let next = call.and_then(|call| self.on(call));
                    if let (true, Some(next)) = (calls.is_empty(), next) {
                        since = (next, words.len());
                    }
                    next
                }
                Flow::Cond(bytes) if self.jumps(at, bytes, &mut rounds) => self.by(at, bytes),
                Flow::Cond(_) => self.on(at),
                Flow::Exception => None,
            };
            match next {
                Some(next) if calls.len() <= DEEPEST => at = next,
                _ => {
                    let end = match flow {
                        Flow::Ret => End::Return,
                        Flow::Exception => End::Other,
                        _ if next.is_some() => End::Other,
                        // It is linked, so that page is what was wrong.
                        _ if !self.leads(at).is_empty() => End::Page,
                        Flow::JumpReg | Flow::CallReg => End::Register,
                        _ => End::Link,
                    };
                    self.ended[end as usize] += 1;
                    self.last = (end, at);
                    return;
                }
            }
        }
        self.ended[End::Long as usize] += 1;
    }

    /// The word behind this one.
    fn on(&mut self, at: Place) -> Option<Place> {
        self.by(at, 4)
    }

    /// The word so many bytes from this one. `None`: it is in a page that nobody went to from here, or of which nothing is known.
    fn by(&mut self, (page, word): Place, bytes: i64) -> Option<Place> {
        let ground = &self.grounds[page];
        let to = i64::from(word) + bytes / 4;
        if (0..ground.words.len() as i64).contains(&to) {
            return Some((page, to as u16));
        }
        let pc = ground.key.pc(word.into()).wrapping_add_signed(bytes);
        let leads = self.leads((page, word));
        let lead = *leads
            .iter()
            .find(|lead| lead.to.pc(lead.word.into()) == pc)?;
        self.come_to(lead)
    }

    fn leads(&self, (page, word): Place) -> &[Lead] {
        let leads = &self.grounds[page].leads;
        let first = leads.partition_point(|lead| lead.from < word);
        let its = leads[first..].partition_point(|lead| lead.from == word);
        &leads[first..first + its]
    }

    /// Where a branch by a register goes: to one of the places that it is linked to, or else to where the function begins that the last
    /// `call` leads to, if this is on the way there.
    fn usual(&mut self, at: Place, call: Option<&mut (Place, bool)>) -> Option<Place> {
        let leads = self.leads(at);
        if let Some(&lead) = leads.get(self.chance as usize % leads.len().max(1)) {
            self.toss();
            return self.come_to(lead);
        }
        let &mut (call, ref mut is_asked) = call?;
        if core::mem::replace(is_asked, true) {
            return None;
        }
        let (page, word) = call;
        let called = if let Some(called) = self.called.get(&(page, word)) {
            *called
        } else {
            let called = self.land.called(&self.grounds[page].key, word);
            self.called.insert((page, word), called);
            called
        };
        let (to, word) = self.one_of(&called)?;
        self.come_to(Lead {
            from: at.1,
            to,
            word,
        })
    }

    /// Where the function was called that a go began in, at a place and with one of the words.
    fn caller(&mut self, (from, first): (Place, usize), words: &[u16]) -> Option<Place> {
        let callers = if let Some(callers) = self.callers.get(&from) {
            *callers
        } else {
            let mut its = Words::NONE;
            for word in words[first..].iter().map(|word| usize::from(*word)) {
                if word / PAGE_WORDS == from.0 {
                    its.add((word % PAGE_WORDS) as u32);
                }
            }
            let its = |word: u32| its.has(word);
            let callers = self.land.callers(&self.grounds[from.0].key, &its);
            self.callers.insert(from, callers);
            callers
        };
        let (to, word) = self.one_of(&callers)?;
        self.come_to(Lead {
            from: from.1,
            to,
            word,
        })
    }

    /// One of them, as often as it was met.
    fn one_of(&mut self, usual: &Usual) -> Option<(Key, u16)> {
        let all: u32 = usual.iter().flatten().map(|&(_, _, times)| times).sum();
        self.toss();
        let mut chance = (self.chance >> 32) as u32 % all.max(1);
        for &(key, word, times) in usual.iter().flatten() {
            if chance < times {
                return Some((key, word));
            }
            chance -= times;
        }
        None
    }

    fn come_to(&mut self, lead: Lead) -> Option<Place> {
        let known = self.grounds.iter().position(|ground| ground.key == lead.to);
        if let Some(page) = known {
            return Some((page, lead.word));
        }
        if self.grounds.len() == PAGES || self.unknown.contains(&lead.to) || lead.to.frame & 1 != 0
        {
            return None;
        }
        let Some(ground) = self.land.ground(&lead.to) else {
            self.unknown.push(lead.to);
            return None;
        };
        self.grounds.push(ground);
        Some((self.grounds.len() - 1, lead.word))
    }

    /// Whether a conditional branch jumps this time.
    ///
    /// If nobody has said of either side that it ran, it is not known, as a way that came here ran: then the samples say it alone, or else
    /// where its unit is linked to.
    fn jumps(&mut self, at: Place, bytes: i64, rounds: &mut Vec<(Place, u32)>) -> bool {
        let (page, word) = at;
        let ground = &self.grounds[page];
        let [on, jumped] = &ground.ways;
        let is_known = match (on.has(word.into()), jumped.has(word.into())) {
            (false, false) => false,
            (true, true) => true,
            (_, jumps) => return jumps,
        };
        let to = i64::from(word) + bytes / 4;
        // What both sides come to is in neither.
        let behind = word + 1;
        let end = match u16::try_from(to) {
            Ok(to) if to > behind => to.min(behind + PIECE),
            _ => behind + PIECE,
        };
        let goes_on = ground.samples(behind, end);
        // It may lead far out of the page, where none of the samples are.
        let jumps = u16::try_from(to).map_or(0, |to| ground.samples(to, to.saturating_add(PIECE)));
        match (goes_on, jumps) {
            (0, 0) if !is_known && self.leads(at).len() == 1 => {
                let pc = ground.key.pc(word.into()).wrapping_add_signed(bytes);
                let lead = self.leads(at)[0];
                lead.to.pc(lead.word.into()) == pc
            }
            (0, 0) if !is_known && ground.is_the_end(behind) => true,
            (0, 0) if bytes < 0 => {
                let place = rounds.iter().position(|(loops, _)| *loops == at);
                let place = place.unwrap_or_else(|| {
                    rounds.push((at, 0));
                    rounds.len() - 1
                });
                rounds[place].1 += 1;
                let is_over = rounds[place].1 == ROUNDS;
                if is_over {
                    rounds.truncate(place);
                }
                !is_over
            }
            (_, 0) => false,
            (0, _) => true,
            (on, jumps) => {
                // Over some words that lead to where it jumps: that ran either way, so they ran as often as their share of its samples says.
                let is_over = end > behind
                    && i64::from(end) == to
                    && !matches!(
                        ground.flow(end - 1),
                        Flow::Jump(_) | Flow::JumpReg | Flow::Ret
                    );
                let (on, all) = if is_over {
                    let length = u32::from(end - behind);
                    (on * u32::from(PIECE), jumps * length)
                } else {
                    (on, on + jumps)
                };
                self.toss();
                (self.chance >> 32) as u32 % all >= on
            }
        }
    }

    fn toss(&mut self) {
        self.chance = self
            .chance
            .wrapping_mul(0x5851_f42d_4c95_7f2d)
            .wrapping_add(0x1405_7b7e_f767_814f);
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use unit::Ctx;

    const NOP: u32 = 0xd503_201f;
    const RET: u32 = 0xd65f_03c0;
    const BR: u32 = 0xd61f_0200;
    const BLR: u32 = 0xd63f_0200;
    const GAP: u16 = u16::MAX;

    fn b_ne(words: i32) -> u32 {
        0x5400_0001 | (words as u32 & 0x7_ffff) << 5
    }
    fn bl(words: i32) -> u32 {
        0x9400_0000 | words as u32 & 0x3ff_ffff
    }
    fn key(number: u64) -> Key {
        Key {
            frame: number << 14,
            va_page: number << 14,
            ctx: Ctx(0),
        }
    }
    fn some(words: &[u32]) -> Words {
        let mut some = Words::NONE;
        words.iter().for_each(|&word| some.add(word));
        some
    }

    fn page(number: u64, words: &[u32], [on, jumped]: [&[u32]; 2]) -> Ground {
        let mut words = words.to_vec();
        words.resize(PAGE_WORDS, 0);
        Ground {
            key: key(number),
            words,
            ways: [some(on), some(jumped)],
            leads: vec![],
            met: vec![],
        }
    }

    /// Some pages, and who calls and is called.
    #[derive(Default)]
    struct Lands {
        pages: Vec<Rc<Ground>>,
        callers: Usual,
        called: Usual,
    }
    impl Land for Lands {
        fn ground(&mut self, key: &Key) -> Option<Rc<Ground>> {
            self.pages.iter().find(|page| page.key == *key).cloned()
        }
        fn callers(&mut self, _: &Key, has: &dyn Fn(u32) -> bool) -> Usual {
            assert!(self.callers == [None; 2] || has(1) && !has(9));
            self.callers
        }
        fn called(&mut self, _: &Key, word: u16) -> Usual {
            assert_eq!(word, 1);
            self.called
        }
    }

    /// The first go from a word.
    fn go(from: u16, first: Ground, land: &mut Lands) -> Vec<u16> {
        let words = Walk::new(Rc::new(first), land).goes((0, from), GAP);
        words.split(|word| *word == GAP).next().unwrap().to_vec()
    }

    #[test]
    fn a_way_goes_by_the_side_that_ran() {
        let words = [NOP, b_ne(2), NOP, NOP, b_ne(2), RET, RET];
        let first = page(1, &words, [&[1], &[4]]);
        assert_eq!(go(0, first, &mut Lands::default()), [0, 1, 2, 3, 4, 6]);
        // Of a branch of which nothing is known the samples say it, or else it goes on.
        let mut first = page(1, &words, [&[1], &[]]);
        assert_eq!(go(0, first, &mut Lands::default()), [0, 1, 2, 3, 4, 5]);
        first = page(1, &words, [&[1], &[]]);
        first.met = vec![(6, 1)];
        assert_eq!(go(0, first, &mut Lands::default()), [0, 1, 2, 3, 4, 6]);
    }

    #[test]
    fn a_branch_may_lead_as_far_as_words_have_numbers() {
        for to in [i32::from(u16::MAX) - 1, i32::from(u16::MAX), 1 << 17] {
            let first = page(1, &[b_ne(to), RET], [&[0], &[0]]);
            assert_eq!(go(0, first, &mut Lands::default()), [0, 1]);
        }
    }

    #[test]
    fn where_both_sides_ran_it_goes_where_samples_were() {
        let words = [b_ne(3), NOP, RET, NOP, RET];
        let sides = |met: &[(u16, u16)]| {
            let mut first = page(1, &words, [&[0], &[0]]);
            first.met = met.to_vec();
            let words = Walk::new(Rc::new(first), &mut Lands::default()).goes((0, 0), GAP);
            words.iter().filter(|word| **word == 3).count()
        };
        assert_eq!(sides(&[(1, 3)]), 0);
        assert_eq!(sides(&[(4, 3)]), GOES);
        assert_eq!(sides(&[]), 0);
        let both = sides(&[(1, 40), (3, 40)]);
        assert!(both > 0 && both < GOES, "{both}");
    }

    #[test]
    fn words_that_a_branch_leaves_out_run_as_often_as_their_samples_say() {
        let words = [b_ne(2), NOP, NOP, RET];
        let run_it = |behind: u16| {
            let mut first = page(1, &words, [&[0], &[0]]);
            first.met = vec![(1, 1), (2, behind)];
            let words = Walk::new(Rc::new(first), &mut Lands::default()).goes((0, 0), GAP);
            words.iter().filter(|word| **word == 1).count()
        };
        // One word has one sample, and the twelve behind it as many each: all goes come through it.
        assert_eq!(run_it(12), GOES);
        assert!(run_it(240) < GOES);
    }

    #[test]
    fn a_loop_without_samples_goes_round_and_is_left() {
        // Two loops, one in the other.
        let words = [NOP, NOP, b_ne(-1), b_ne(-3), RET];
        let first = page(1, &words, [&[2, 3], &[2, 3]]);
        let way = go(0, first, &mut Lands::default());
        let times = |word: u16| way.iter().filter(|its| **its == word).count();
        assert_eq!((times(1), times(0), times(4)), (64, 8, 1));
    }

    #[test]
    fn calls_and_branches_by_registers_go_to_other_pages_and_back() {
        let mut first = page(1, &[NOP, bl(4096), NOP, RET], [&[], &[]]);
        first.leads = vec![Lead {
            from: 1,
            to: key(2),
            word: 1,
        }];
        let mut second = page(2, &[NOP, BR], [&[], &[]]);
        second.leads = vec![Lead {
            from: 1,
            to: key(3),
            word: 7,
        }];
        let mut third = page(3, &[NOP; 9], [&[], &[]]);
        third.words[8] = RET;
        let mut land = Lands {
            pages: [second, third].map(Rc::new).to_vec(),
            ..Lands::default()
        };
        let way = go(0, first, &mut land);
        assert_eq!(way, [0, 1, 4097, 8192 + 7, 8192 + 8, 2, 3]);
    }

    #[test]
    fn it_says_which_pages_it_knows_nothing_of() {
        let lead = Lead {
            from: 0,
            to: key(2),
            word: 0,
        };
        let mut first = page(1, &[bl(4096), RET], [&[], &[]]);
        first.leads = vec![lead];
        let mut land = Lands::default();
        let mut walk = Walk::new(Rc::new(first), &mut land);
        assert_eq!(walk.goes((0, 0), GAP), [0, GAP].repeat(GOES));
        assert_eq!(walk.unknown, [key(2)]);
    }

    #[test]
    fn a_return_without_a_call_is_to_who_calls_most() {
        let first = page(1, &[NOP, NOP, RET], [&[], &[]]);
        let second = page(2, &[NOP, bl(-4096), NOP, 0], [&[], &[]]);
        let mut land = Lands {
            pages: vec![Rc::new(second)],
            callers: [Some((key(2), 1, 5)), None],
            ..Lands::default()
        };
        assert_eq!(go(0, first, &mut land), [0, 1, 2, 4096 + 2, 4096 + 3]);
    }

    #[test]
    fn a_branch_without_a_link_goes_where_the_last_call_was_met() {
        let mut first = page(1, &[NOP, bl(4096), 0], [&[], &[]]);
        first.leads = vec![Lead {
            from: 1,
            to: key(2),
            word: 1,
        }];
        let second = page(2, &[NOP, BR], [&[], &[]]);
        let third = page(3, &[RET], [&[], &[]]);
        let mut land = Lands {
            pages: [second, third].map(Rc::new).to_vec(),
            called: [Some((key(3), 0, 1)), None],
            ..Lands::default()
        };
        assert_eq!(go(0, first, &mut land), [0, 1, 4097, 8192, 2]);
    }

    #[test]
    fn where_a_call_leads_is_asked_once() {
        let first = page(1, &[NOP, BLR, 0], [&[], &[]]);
        let mut land = Lands {
            pages: vec![Rc::new(page(3, &[BR], [&[], &[]]))],
            called: [Some((key(3), 0, 1)), None],
            ..Lands::default()
        };
        assert_eq!(go(0, first, &mut land), [0, 1, 4096]);
    }
}
