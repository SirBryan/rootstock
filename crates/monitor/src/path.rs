//! A [way](crate::walk) becomes the path that better code is made along: that of a loop, one turn after the other, or a straight one.
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use a64::{Flow, decode};

const PAGE_WORDS: usize = 4096;
/// Words of one instruction of the translator's, as it makes one of some that stand together or go straight on.
const JOINED: usize = 16;
/// How often the loop has to go round to be worth it.
const TURNS: usize = 3;

/// The words of some pages, one page after the other, and where the pages are. A word has the number that it has there.
pub(crate) struct Code<'a> {
    pub(crate) words: &'a [u32],
    pub(crate) pages: &'a [u64],
    /// Whether a quick unit starts at a word: nowhere else can better code be entered.
    pub(crate) is_start: &'a dyn Fn(u16) -> bool,
    /// Whether a branch or the end of a unit is linked to a word: from there another unit is entered. It is not for one that jumps inside of
    /// its unit.
    pub(crate) is_led: &'a dyn Fn(u16, u16) -> bool,
    /// Whether a straight way is to win something, and to be known well. If not, for the tests, any does.
    pub(crate) must_pay: bool,
}

impl Code<'_> {
    fn flow(&self, word: u16) -> Flow {
        let word = self.words.get(usize::from(word));
        word.map_or(Flow::Exception, |&word| decode(word).flow())
    }

    /// The word that is so many bytes from another. `None`: it is in no page of these.
    fn from(&self, word: u16, bytes: i64) -> Option<u16> {
        const PAGE: u64 = 4 * PAGE_WORDS as u64;
        let word = usize::from(word);
        let at = self.pages.get(word / PAGE_WORDS)? + (word % PAGE_WORDS) as u64 * 4;
        let to = at.wrapping_add_signed(bytes);
        let page = self
            .pages
            .iter()
            .position(|&page| page == to & !(PAGE - 1))?;
        u16::try_from(page * PAGE_WORDS + (to % PAGE) as usize / 4).ok()
    }
}

/// Why there is no path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum No {
    /// The way went round nothing.
    Loop,
    /// It went round a loop that is entered nowhere: it is in one quick unit, and jumps inside of that.
    Door,
}

/// The loop that most of the way that was noted, with breaks in it, went round: the words from its head on until it was there for
/// the last time. It is entered at `from`, if each turn comes there once.
pub(crate) fn of(way: &[u16], gap: u16, from: u16, code: &Code<'_>) -> Result<Vec<u16>, No> {
    let goes: Vec<Vec<u16>> = way
        .split(|word| *word == gap)
        .flat_map(|go| whole(go, code))
        .collect();
    let head = head(&goes, code).ok_or(No::Loop)?;
    let head = door(&goes, head, from, code).ok_or(No::Door)?;
    let mut path = Vec::new();
    for go in &goes {
        let is_head = |word: &u16| *word == head;
        let (Some(first), Some(last)) = (go.iter().position(is_head), go.iter().rposition(is_head))
        else {
            continue;
        };
        path.extend_from_slice(&go[first..last]);
    }
    // No go came there twice: that is no turn.
    if path.is_empty() {
        return Err(No::Loop);
    }
    path.push(head);
    Ok(path)
}

/// Where a loop begins that is worth it: the shortest one of those that have at least half as many of the words as the one with the
/// most has. So neither a search that comes round now and then is taken for the loop around it, nor that one for a long loop in it.
fn head(goes: &[Vec<u16>], code: &Code<'_>) -> Option<u16> {
    // The turns of each, and the words in them.
    let mut heads: BTreeMap<u16, (usize, usize)> = BTreeMap::new();
    for go in goes {
        let mut seen: BTreeMap<u16, usize> = BTreeMap::new();
        for (at, &to) in go.iter().enumerate() {
            let before = seen.insert(to, at);
            let Some(&from) = go[..at].last() else {
                continue;
            };
            let is_back =
                matches!(code.flow(from), Flow::Jump(bytes) | Flow::Cond(bytes) if bytes <= 0);
            if is_back && to != from + 1 {
                let (turns, words) = heads.entry(to).or_default();
                (*turns, *words) = (*turns + 1, *words + before.map_or(0, |before| at - before));
            }
        }
    }
    heads.retain(|_, (turns, _)| *turns >= TURNS);
    let most = heads.values().map(|&(_, words)| words).max()?;
    let good = heads.iter().filter(|(_, (_, words))| words * 2 >= most);
    let (&head, _) = good.min_by_key(|(_, (turns, words))| words / turns)?;
    Some(head)
}

/// The word of the loop's where it is entered: one with a quick unit, where a branch leads once in each turn. Best is `wish`, then where a
/// call or a branch through a register does, as what leads there goes by a link or a lookup, and next best the head. `None`: there is no
/// such word, as in a loop that is in one quick unit and jumps inside of that.
fn door(goes: &[Vec<u16>], head: u16, wish: u16, code: &Code<'_>) -> Option<u16> {
    // Whether each can be come to from outside of its unit, and from afar, and how often in all.
    let mut led: BTreeMap<u16, (bool, bool, usize)> = BTreeMap::new();
    let mut counts = Vec::new();
    for go in goes {
        let mut its: BTreeMap<u16, usize> = BTreeMap::new();
        for pair in go.windows(2) {
            let &[from, to] = pair else { continue };
            // A unit ends in front of another one's start, and goes on there by a link.
            if to != from + 1 || (code.is_led)(from, to) {
                let flow = code.flow(from);
                let is_far = matches!(flow, Flow::Call(_) | Flow::CallReg | Flow::JumpReg);
                // A return comes to where the unit with the call goes on, and that leads elsewhere if the unit ends behind the call.
                let is_return = flow == Flow::Ret && to > 0;
                let by = if is_return { to - 1 } else { from };
                let is_led = is_far || !is_return && !code.must_pay || (code.is_led)(by, to);
                let known = led.entry(to).or_default();
                *known = (known.0 | is_led, known.1 | is_far, known.2 + 1);
                *its.entry(to).or_default() += 1;
            }
        }
        counts.push(its);
    }
    let turns = led.get(&head).map_or(0, |its| its.2);
    let is_once = |word: &u16, all: usize| {
        let of = |its: &BTreeMap<u16, usize>, word: &u16| its.get(word).copied().unwrap_or(0);
        // A go may begin and end anywhere in a turn.
        let fits = |its: &BTreeMap<u16, usize>| {
            let (times, turns) = (of(its, word), of(its, &head));
            times.abs_diff(turns) <= 1 + turns / 4
        };
        all * 2 >= turns && counts.iter().all(fits)
    };
    let once = led
        .iter()
        .filter(|(word, (is_led, _, all))| *is_led && is_once(word, *all));
    let doors = once.filter(|(word, _)| (code.is_start)(**word));
    let best =
        doors.max_by_key(|&(&word, &(_, is_far, all))| (word == wish, is_far, word == head, all));
    best.map(|(&word, _)| word)
}

/// The straight way from a word on, with the calls and returns in it: the words from there on, each time that the way came to it, one time
/// after the other, and whether each comes to that word again, so that this is a loop all the same. `None`: nothing would be won, or it was
/// met too seldom to say where it goes.
///
/// What it is worth is counted in instructions of the host. Each word costs a region less than it does quick units, and so does each way
/// from one of these to another; and each time that it is left it costs what brings the registers back.
pub(crate) fn straight(
    way: &[u16],
    gap: u16,
    first: u16,
    code: &Code<'_>,
) -> Option<(Vec<u16>, bool)> {
    /// So many times say which way is the usual one.
    const TIMES: usize = 8;
    let goes: Vec<Vec<u16>> = way
        .split(|word| *word == gap)
        .flat_map(|go| whole(go, code))
        .collect();
    let mut all: Vec<&[u16]> = Vec::new();
    for go in &goes {
        if go.first() == Some(&first) {
            all.push(go);
        }
        for (at, pair) in go.windows(2).enumerate() {
            if pair[1] == first && pair[1] != pair[0].wrapping_add(1) {
                all.push(&go[at + 1..]);
            }
        }
    }
    if all.is_empty() || code.must_pay && all.len() < TIMES {
        return None;
    }
    // Whether it was over there, or only what was noted of it.
    let mut ways: Vec<(&[u16], bool)> = Vec::new();
    let mut rounds = 0;
    for go in &mut all {
        let over = end(go, code);
        let is_round = |over| go.get(over) == Some(&first) && code.flow(go[over - 1]) != Flow::Ret;
        rounds += usize::from(over.is_some_and(is_round));
        *go = &go[..over.unwrap_or(go.len())];
        ways.push((go, over.is_some()));
    }
    // Nobody leaves a loop at the end of a turn, so there it pays with whatever it saves. The optimizer says whether that is enough.
    let loops = 2 * rounds > all.len();
    (loops || worth(ways, code) > 0 || !code.must_pay).then(|| (all.concat(), loops))
}

/// Where the optimizer ends a way: at the return from the function that it began in, when it comes to its first word again, in front of a
/// loop that it goes round, or as it is too long. `None`: it goes on behind what was noted.
fn end(way: &[u16], code: &Code<'_>) -> Option<usize> {
    const LONGEST: usize = 256;
    let mut calls = 0;
    for (at, &word) in way.iter().enumerate().take(LONGEST) {
        if at > 0 && word == way[0] {
            return Some(at);
        }
        let back = matches!(code.flow(word), Flow::Jump(bytes) | Flow::Cond(bytes) if bytes <= 0);
        // A loop has a region of its own, which this one is linked to.
        if let Some(&to) = way.get(at + 1).filter(|&&to| back && to != word + 1)
            && let Some(before @ 1..) = way[..=at].iter().position(|&word| word == to)
        {
            return Some(before);
        }
        match code.flow(word) {
            Flow::Call(_) | Flow::CallReg => calls += 1,
            Flow::Ret if calls == 0 => return Some(at + 1),
            Flow::Ret => calls -= 1,
            _ => {}
        }
    }
    (way.len() >= LONGEST).then_some(LONGEST)
}

/// A number for a path and the optimizer that it is for: the same again for what goes the same usual way through the same instructions, however
/// often it left that. `words` are those of its pages.
pub(crate) fn sign(by: u64, path: &[u16], words: &[u32]) -> u32 {
    let mut counts: BTreeMap<u16, usize> = BTreeMap::new();
    for &word in path {
        *counts.entry(word).or_default() += 1;
    }
    let times = path.first().and_then(|first| counts.get(first));
    let times = times.copied().unwrap_or(0);
    // By the words' numbers, as it may have left its way in the first turn.
    let usual = counts.into_iter().filter(|&(_, count)| 2 * count >= times);
    let mut hash = by ^ path.first().map_or(0, |&first| u64::from(first));
    for (word, _) in usual {
        let what = words.get(usize::from(word)).copied().unwrap_or(0);
        hash ^= u64::from(word) << 32 | u64::from(what);
        hash = hash.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        hash ^= hash >> 29;
    }
    (hash >> 32) as u32
}

/// The whole, of which [`worth`] counts parts.
const ONE: usize = 1 << 16;

/// What one way of these through a region is worth on average, each from the same word on: in parts of a third of an instruction. One
/// whose note ends before it is over counts as far as that goes, and the others say what comes behind it. So a long way is worth no
/// less for being cut off more often than what it has in it.
fn worth(mut ways: Vec<(&[u16], bool)>, code: &Code<'_>) -> usize {
    /// Thirds of an instruction, for a word, a call or a return, a jump that looks the address up, and the end.
    const WORD: usize = 1;
    const LINK: usize = 6;
    const LOOKUP: usize = 45;
    const LEAVES: usize = 45;
    let (mut stay, mut all, mut each, mut at) = (ONE, 0, 0, 1);
    while stay > 0 {
        let before = ways[0].0[at - 1];
        ways.retain(|(way, is_over)| way.len() > at || *is_over);
        let mut next: BTreeMap<u16, usize> = BTreeMap::new();
        for word in ways.iter().filter_map(|(way, _)| way.get(at)) {
            *next.entry(*word).or_default() += 1;
        }
        let most = next.into_iter().max_by_key(|&(_, times)| times);
        let known = ways.len();
        ways.retain(|(way, _)| most.is_some_and(|(word, _)| way.get(at) == Some(&word)));
        // Of one alone nobody knows where it goes for the most part.
        let on = if ways.len() > 1 {
            stay * ways.len() / known
        } else {
            0
        };
        // The others leave here.
        all += (stay - on) * usize::saturating_sub(each, LEAVES);
        stay = on;
        each += WORD
            + match code.flow(before) {
                Flow::JumpReg | Flow::CallReg => LOOKUP,
                Flow::Call(_) | Flow::Ret => LINK,
                _ => 0,
            };
        at += 1;
    }
    all
}

/// Has the pages of a path numbered in the order in which it comes to them, and gives their numbers before.
pub(crate) fn number_anew(path: &mut [u16]) -> Vec<usize> {
    let mut pages = Vec::new();
    for word in path {
        let (page, rest) = (
            usize::from(*word) / PAGE_WORDS,
            usize::from(*word) % PAGE_WORDS,
        );
        let known = pages.iter().position(|&known| known == page);
        let page = known.unwrap_or_else(|| {
            pages.push(page);
            pages.len() - 1
        });
        *word = (page * PAGE_WORDS + rest) as u16;
    }
    pages
}

/// A go with the words that have no code of their own put in, in parts that each go on without a gap.
fn whole(go: &[u16], code: &Code<'_>) -> Vec<Vec<u16>> {
    let mut parts = Vec::new();
    let mut part: Vec<u16> = Vec::new();
    for (n, &to) in go.iter().enumerate() {
        if let Some(&from) = part.last() {
            // What a call has behind its jump is its own, and a return comes to that first.
            let is_call = matches!(code.flow(to), Flow::Call(_) | Flow::CallReg);
            if code.flow(from) == Flow::Ret && is_call && go.get(n + 1) == Some(&(to + 1)) {
                continue;
            }
            if !between(from, to, code, &mut part) {
                parts.push(core::mem::take(&mut part));
            }
        }
        part.push(to);
    }
    parts.push(part);
    parts
}

/// Adds the words that the CPU came through from one to another. False: it can't have been by a few that say where they lead.
fn between(from: u16, to: u16, code: &Code<'_>, part: &mut Vec<u16>) -> bool {
    let len = part.len();
    let mut at = from;
    for _ in 0..JOINED {
        let next = match code.flow(at) {
            Flow::Next => code.from(at, 4),
            Flow::Jump(bytes) | Flow::Call(bytes) => code.from(at, bytes),
            Flow::Cond(bytes) if code.from(at, bytes) == Some(to) => return true,
            Flow::Cond(_) => code.from(at, 4),
            // Wherever that leads.
            Flow::JumpReg | Flow::CallReg | Flow::Ret => return true,
            Flow::Exception => None,
        };
        match next {
            Some(next) if next == to => return true,
            Some(next) => part.push(next),
            // Out of the pages.
            None => break,
        }
        at = part[part.len() - 1];
    }
    part.truncate(len);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOP: u32 = 0xd503_201f;
    const RET: u32 = 0xd65f_03c0;
    const GAP: u16 = u16::MAX;

    /// `b.ne` by so many words.
    fn b_ne(words: i32) -> u32 {
        0x5400_0001 | (words as u32 & 0x7_ffff) << 5
    }

    fn b(words: i32) -> u32 {
        0x1400_0000 | words as u32 & 0x3ff_ffff
    }

    fn of(way: &[u16], words: &[u32]) -> Option<Vec<u16>> {
        from(way, words, &|_| true)
    }

    fn from(way: &[u16], words: &[u32], is_start: &dyn Fn(u16) -> bool) -> Option<Vec<u16>> {
        let pages = &[0x4000, 0x1_c000];
        let code = Code {
            words,
            pages,
            is_start,
            is_led: &|from, to| to != from + 1,
            must_pay: true,
        };
        super::of(way, GAP, GAP, &code).ok()
    }

    #[test]
    fn a_loop_is_found_with_the_words_that_have_no_code() {
        // 1 to 4 is the loop: a jump over 3, and a branch that is one instruction with the word before it.
        let words = [NOP, NOP, b(2), NOP, NOP, b_ne(-4), RET];
        let way = [0, 1, 4, 1, 4, 1, 4, 1, 4, 6];
        let path = of(&way, &words).unwrap();
        assert_eq!(path, [1, 2, 4, 5, 1, 2, 4, 5, 1, 2, 4, 5, 1]);
    }

    #[test]
    fn a_return_is_to_the_word_behind_the_call() {
        // 1 calls 5, and 3 calls 7.
        let call = |words: u32| 0x9400_0000 | words;
        let words = [NOP, call(4), NOP, call(4), b_ne(-4), NOP, RET, RET];
        let way = [0, 1, 5, 6, 1, 2, 3, 7, 3, 4].repeat(4);
        let path = of(&way, &words).unwrap();
        // It is entered where one of the calls leads.
        assert_eq!(path[..9], [7, 4, 0, 1, 5, 6, 2, 3, 7]);
    }

    #[test]
    fn a_loop_is_entered_where_a_unit_starts_or_not_at_all() {
        // The loop from 0 to 5 jumps over 2 and over 4.
        let words = [NOP, b(2), NOP, b(2), NOP, b_ne(-5)];
        let way = [0, 1, 3, 5].repeat(5);
        assert_eq!(from(&way, &words, &|word| word == 3).unwrap()[0], 3);
        assert_eq!(from(&way, &words, &|word| word == 1), None);
    }

    #[test]
    fn a_door_that_each_go_came_to_once_is_no_loop() {
        // Round 1 and 2 three times in each go, but the only unit starts at 0, once in each.
        let words = [NOP, NOP, b_ne(-1), b(-3)];
        let go = [3, 0, 1, 2, GAP];
        let way = [&go.repeat(3)[..], &[1, 2, 1, 2, 1, 2, 1, GAP]].concat();
        assert_eq!(from(&way, &words, &|word| word == 0), None);
    }

    #[test]
    fn turns_of_several_goes_follow_one_another_and_halves_are_left_out() {
        let words = [NOP, NOP, b_ne(-2)];
        let go = [1, 2, 0, 1, 2, 0, 1, GAP];
        let path = of(&go.repeat(2), &words).unwrap();
        assert_eq!(path, [0, 1, 2, 0, 1, 2, 0]);
    }

    #[test]
    fn a_search_that_seldom_goes_round_is_not_the_loop() {
        // 1 and 2 go round twice in each turn of the loop from 0 to 5.
        let words = [NOP, NOP, b_ne(-1), NOP, NOP, b_ne(-5)];
        let turn = [0, 1, 2, 1, 2, 3, 4, 5];
        assert_eq!(of(&turn.repeat(5), &words).unwrap()[0], 0);
        // As often as this they are.
        let turn = [&[0][..], &[1, 2].repeat(9), &[3, 4, 5]].concat();
        assert_eq!(of(&turn.repeat(5), &words).unwrap()[0], 1);
    }

    #[test]
    fn a_loop_goes_through_pages_that_lie_apart() {
        // The call is from the first page to the one with the next numbers, which lies six behind it.
        let far = 6 * 4096;
        let mut words = [NOP; 2 * 4096];
        (words[8], words[9]) = (0x9400_0000 | far as u32, b_ne(-2));
        words[4096 + 8] = NOP;
        words[4096 + 9] = RET;
        let way = [7, 8, 4104, 4105, 9].repeat(4);
        let path = of(&way, &words).unwrap();
        assert_eq!(path[0], 4104);
        assert_eq!(path.len(), 3 * 5 + 1);
    }

    #[test]
    fn the_page_of_the_loops_head_becomes_the_first() {
        let mut path = [3 * 4096 + 1, 5, 3 * 4096 + 2, 4096, 3 * 4096 + 1];
        assert_eq!(number_anew(&mut path), [3, 0, 1]);
        assert_eq!(path, [1, 4096 + 5, 2, 2 * 4096, 1]);
    }

    /// Functions of 40 words at 100, 200 and 300. The first calls the second, that the third, and the ways come from elsewhere.
    fn functions() -> [u32; 400] {
        let call = |from: u32, to: u32| 0x9400_0000 | (to - from);
        let mut words = [NOP; 400];
        (words[110], words[210]) = (call(110, 200), call(210, 300));
        (words[139], words[239], words[339]) = (RET, RET, RET);
        // br x0
        words[50] = 0xd61f_0000;
        words
    }

    fn through(first: u16) -> Vec<u16> {
        let all: Vec<u16> = (100..=110)
            .chain(200..=210)
            .chain(300..=339)
            .chain(211..=239)
            .chain(111..=139)
            .collect();
        let at = all.iter().position(|&word| word == first).unwrap();
        all[at..].to_vec()
    }

    #[test]
    fn a_way_through_calls_begins_where_something_jumps_to() {
        let words = functions();
        let code = Code {
            words: &words,
            pages: &[0x4000],
            is_start: &|word| word % 100 == 0,
            is_led: &|_, _| true,
            must_pay: true,
        };
        // Each go begins somewhere in the third function, and comes to the first one from elsewhere after that.
        let mut way = Vec::new();
        for _ in 0..8 {
            way.extend(through(305));
            way.push(50);
            way.extend(through(100));
            way.push(GAP);
        }
        let (path, loops) = straight(&way, GAP, 100, &code).unwrap();
        assert!(!loops);
        assert_eq!(path[..through(100).len()], through(100));
        assert_eq!(path.iter().filter(|&&word| word == 100).count(), 8);
    }

    #[test]
    fn a_way_is_worth_no_less_for_notes_that_end_in_the_middle_of_it() {
        let words = functions();
        let code = Code {
            words: &words,
            pages: &[0x4000],
            is_start: &|word| word % 100 == 0,
            is_led: &|_, _| true,
            must_pay: true,
        };
        // Each go has 150 words, and begins anywhere. All three functions run equally often.
        let round = [&[50][..], &through(100)].concat();
        let goes = (0..round.len()).map(|at| [&round.repeat(3)[at..at + 150], &[GAP]].concat());
        let way: Vec<u16> = goes.flatten().collect();
        let (path, loops) = straight(&way, GAP, 100, &code).unwrap();
        assert!(!loops);
        assert_eq!(path[0], 100);
    }

    #[test]
    fn a_way_that_was_met_too_seldom_has_no_path_unless_any_does() {
        let words = functions();
        let mut code = Code {
            words: &words,
            pages: &[0x4000],
            is_start: &|word| word % 100 == 0,
            is_led: &|_, _| true,
            must_pay: true,
        };
        let go = [&[50][..], &through(100), &[GAP]].concat();
        assert_eq!(straight(&go.repeat(7), GAP, 100, &code), None);
        let path = straight(&go.repeat(8), GAP, 100, &code);
        assert_eq!(path, Some((through(100).repeat(8), false)));
        code.must_pay = false;
        let path = straight(&go, GAP, 100, &code);
        assert_eq!(path, Some((through(100), false)));
    }

    #[test]
    fn a_path_has_the_same_sign_for_the_same_usual_way() {
        let words = functions();
        let way = through(100);
        let by = |by, way: &[&[u16]], words: &[u32]| sign(by, &way.concat(), words);
        let its = by(7, &[&way, &way, &way], &words);
        assert_eq!(by(7, &[&way, &way], &words), its);
        // Once it went elsewhere.
        assert_eq!(by(7, &[&way, &[100, 390], &way], &words), its);
        assert_ne!(by(8, &[&way, &way], &words), its);
        assert_ne!(by(7, &[&way[1..], &way[1..]], &words), its);
        let mut others = words;
        others[215] ^= 1;
        assert_ne!(by(7, &[&way, &way], &others), its);
    }

    #[test]
    fn a_way_ends_in_front_of_a_loop() {
        let mut words = functions();
        // 305 to 320.
        words[320] = b_ne(-15);
        let code = Code {
            words: &words,
            pages: &[0x4000],
            is_start: &|word| word % 100 == 0,
            is_led: &|_, _| true,
            must_pay: true,
        };
        let all = through(100);
        let at = |word| all.iter().position(|&its| its == word).unwrap();
        let (loops, behind) = (at(305)..at(321), at(321)..all.len());
        let go = [
            &all[..loops.start],
            &all[loops.clone()].repeat(5),
            &all[behind],
            &[GAP],
        ];
        let path = straight(&go.concat().repeat(8), GAP, 100, &code);
        // Too short to be worth it.
        assert_eq!(path, None);
        let code = Code {
            must_pay: false,
            ..code
        };
        let path = straight(&go.concat(), GAP, 100, &code);
        assert_eq!(path, Some((all[..loops.start].to_vec(), false)));
    }

    #[test]
    fn a_loop_is_entered_only_where_something_leads_into_it_from_outside_of_its_unit() {
        // The loop from 0 to 5 jumps over 2 and over 4.
        let words = [NOP, b(2), NOP, b(2), NOP, b_ne(-5)];
        let way = [0, 1, 3, 5].repeat(5);
        let enters = |wish, is_led: &dyn Fn(u16, u16) -> bool| {
            let code = Code {
                words: &words,
                pages: &[0x4000],
                is_start: &|_| true,
                is_led,
                must_pay: true,
            };
            super::of(&way, GAP, wish, &code).map(|path| path[0])
        };
        assert_eq!(enters(3, &|_, _| true), Ok(3));
        assert_eq!(enters(3, &|_, to| to == 5), Ok(5));
        assert_eq!(enters(3, &|_, _| false), Err(No::Door));
    }

    #[test]
    fn a_short_way_that_comes_to_its_begin_again_is_a_loop() {
        let mut words = functions();
        (words[329], words[50]) = (b(50 - 329), b(320 - 50));
        let code = Code {
            words: &words,
            pages: &[0x4000],
            is_start: &|_| true,
            is_led: &|_, _| true,
            must_pay: true,
        };
        let turn: Vec<u16> = (320..330).chain([50]).collect();
        let go = [&turn.repeat(3)[..], &[GAP]].concat();
        let (path, loops) = straight(&go.repeat(4), GAP, 320, &code).unwrap();
        assert!(loops);
        assert_eq!(path, turn.repeat(12));
    }

    #[test]
    fn a_short_way_is_worth_nothing() {
        let words = functions();
        let code = Code {
            words: &words,
            pages: &[0x4000],
            is_start: &|word| word % 100 == 0,
            is_led: &|_, _| true,
            must_pay: true,
        };
        let go = [50, 100, 101, 102, 103, GAP];
        assert_eq!(straight(&go.repeat(9), GAP, 100, &code), None);
    }

    #[test]
    fn a_way_without_a_loop_has_none() {
        assert_eq!(of(&[0, 1, 2], &[NOP; 3]), None);
        // It has gone where nothing leads.
        assert_eq!(of(&[0, 90, 0, 90, 0, 90], &[NOP; 100]), None);
    }
}
