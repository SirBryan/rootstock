//! What looks for many patterns in a file at once, as programs against malware do: an automaton goes over the bytes, and where one of
//! the patterns may begin a small program for it is tried, with a list of all the ways through it that are still open.

use core::cell::Cell;
use core::hint::black_box;

use crate::Room;
use crate::room::{Random, Zero};

/// The bytes that are looked through, and how often.
const TEXT: usize = 1 << 20;
const TIMES: usize = 5;
const PATTERNS: usize = 72;
/// The automaton knows so many bytes of each pattern's beginning.
const KNOWN: usize = 3;
/// No program has more steps, and no list more ways.
const STEPS: usize = 24;
const WAYS: usize = 64;
/// No match is longer.
const LONGEST: usize = 64;

/// Entries of the automaton's table: for a state one with where to go on if a byte doesn't fit, then one for each byte. States lie into
/// each other, so an entry says which byte it is for, in the low bits.
const TABLE: usize = 1 << 17;
const FOR: u32 = 0x1ff;
const TO: u32 = 9;

mod step {
    pub(super) const BYTE: u8 = 0;
    pub(super) const HALF: u8 = 1;
    pub(super) const ANY: u8 = 2;
    pub(super) const EITHER_CASE: u8 = 3;
    pub(super) const LETTER: u8 = 4;
    pub(super) const NOT: u8 = 5;
    /// Goes on, and at `value` steps from here as well.
    pub(super) const SPLIT: u8 = 6;
    /// Back by `value` steps, or on.
    pub(super) const AGAIN: u8 = 7;
    /// Any byte, as often as `value` says.
    pub(super) const SKIP: u8 = 8;
    pub(super) const FOUND: u8 = 9;
}

#[derive(Clone, Copy)]
struct Step {
    kind: u8,
    value: u8,
}

struct Pattern {
    steps: [Step; STEPS],
    length: u32,
    found: u32,
}
// SAFETY: numbers.
unsafe impl Zero for Pattern {}

type Link<'a> = Cell<Option<&'a Way<'a>>>;

/// One way through a pattern: at which step it is, and how often that has been done. In a list with the others.
struct Way<'a> {
    before: Link<'a>,
    after: Link<'a>,
    step: Cell<u32>,
    done: Cell<u32>,
}
// SAFETY: numbers and `None`.
unsafe impl Zero for Way<'_> {}

/// The ways that are open, and those to be used again, which are a list by `after` alone.
struct Ways<'a> {
    first: Link<'a>,
    last: Link<'a>,
    free: Link<'a>,
}

impl<'a> Ways<'a> {
    fn new(room: &'a [Way<'a>]) -> Ways<'a> {
        let free = room.iter().fold(None, |free, way| {
            way.after.set(free);
            Some(way)
        });
        Ways {
            first: Cell::new(None),
            last: Cell::new(None),
            free: Cell::new(free),
        }
    }

    /// Another one at `step`, in front of `next` or as the last. None if there are too many.
    #[inline(never)]
    fn add(&self, step: u32, next: Option<&'a Way<'a>>) -> Option<&'a Way<'a>> {
        let way = self.free.get()?;
        self.free.set(way.after.get());
        let before = next
            .map_or(&self.last, |next| &next.before)
            .replace(Some(way));
        way.step.set(step);
        way.done.set(0);
        way.after.set(next);
        way.before.set(before);
        before
            .map_or(&self.first, |before| &before.after)
            .set(Some(way));
        Some(way)
    }

    /// It leads nowhere. Gives the one behind it.
    #[inline(never)]
    fn end(&self, way: &'a Way<'a>) -> Option<&'a Way<'a>> {
        let (before, after) = (way.before.get(), way.after.get());
        before
            .map_or(&self.first, |before| &before.after)
            .set(after);
        after.map_or(&self.last, |after| &after.before).set(before);
        way.after.set(self.free.replace(Some(way)));
        after
    }

    /// Follows the steps that take no byte, those of a way that is there as this begins.
    #[inline(never)]
    fn settle(&self, steps: &[Step; STEPS], way: &'a Way<'a>) {
        self.follow(steps, way, &mut [false; 128]);
    }

    /// `been` are the steps that this has been at, or two that lead to each other would have no end.
    fn follow(&self, steps: &[Step; STEPS], way: &'a Way<'a>, been: &mut [bool; 128]) {
        let begins = way.step.get();
        loop {
            let at = way.step.get();
            let step = steps[at as usize % STEPS];
            let (on, other) = match step.kind {
                step::SPLIT => (at + 1, at + u32::from(step.value)),
                step::AGAIN => (at - u32::from(step.value), at + 1),
                _ => break,
            };
            if core::mem::replace(&mut been[at as usize % 128], true) {
                self.end(way);
                return;
            }
            way.step.set(on);
            if let Some(other) = self.add(other, way.after.get()) {
                self.follow(steps, other, been);
            }
        }
        if way.step.get() == begins {
            return;
        }
        // Of two at one place only one goes on: those behind it look for themselves.
        let mut next = self.first.get();
        while let Some(other) = next {
            if core::ptr::eq(other, way) {
                return;
            }
            next = other.after.get();
            if other.step == way.step && other.done == way.done {
                self.end(way);
                return;
            }
        }
    }
}

/// The length of the longest match at the start of `text`.
#[inline(never)]
fn try_at(steps: &[Step; STEPS], text: &[u8], ways: &Ways<'_>) -> Option<usize> {
    let mut found = None;
    ways.add(0, None);
    for (at, &byte) in text.iter().take(LONGEST).enumerate() {
        let mut next = ways.first.get();
        while let Some(way) = next {
            next = way.after.get();
            ways.settle(steps, way);
        }
        next = ways.first.get();
        if next.is_none() {
            return found;
        }
        while let Some(way) = next {
            next = way.after.get();
            let step = steps[way.step.get() as usize % STEPS];
            let fits = match step.kind {
                step::BYTE => byte == step.value,
                step::HALF => byte & 0xf0 == step.value,
                step::ANY => true,
                step::EITHER_CASE => byte.to_ascii_lowercase() == step.value,
                step::LETTER => byte.is_ascii_alphanumeric() || byte == b'_',
                step::NOT => byte != step.value,
                step::SKIP => {
                    let done = way.done.get() + 1;
                    if done < step.value.into() {
                        way.done.set(done);
                        continue;
                    }
                    way.done.set(0);
                    true
                }
                step::FOUND => {
                    found = Some(at);
                    false
                }
                _ => false,
            };
            if fits {
                way.step.set(way.step.get() + 1);
            } else {
                next = ways.end(way);
            }
        }
    }
    let mut next = ways.first.get();
    while let Some(way) = next {
        next = ways.end(way);
    }
    found
}

/// The state behind a byte, if this one has one.
fn after(table: &[u32], state: u32, byte: u8) -> Option<u32> {
    let own = u32::from(byte) + 1;
    let entry = table[(state + own) as usize];
    (entry & FOR == own).then_some(entry >> TO)
}

/// A place in the table for one more state, which can have any byte.
fn place(taken: &mut u32) -> u32 {
    *taken += 257;
    *taken
}

struct Automaton<'a> {
    table: &'a mut [u32],
    /// For each state the pattern that begins with what leads there, and one more.
    begins: &'a mut [u32],
}

impl Automaton<'_> {
    fn new<'a>(patterns: &[Pattern], room: &mut Room<'a>) -> Automaton<'a> {
        let (table, begins) = (room.take::<u32>(TABLE), room.take::<u32>(TABLE));
        let mut taken = 0;
        for (number, pattern) in (1..).zip(patterns) {
            let mut state = 0;
            for step in &pattern.steps[..KNOWN] {
                state = after(table, state, step.value).unwrap_or_else(|| {
                    let own = u32::from(step.value) + 1;
                    let new = place(&mut taken);
                    table[(state + own) as usize] = new << TO | own;
                    new
                });
            }
            begins[state as usize] = number;
        }
        // Where a byte doesn't fit, what fits of the bytes before it goes on. A level needs the one above.
        for level in 2..=KNOWN {
            for pattern in patterns {
                let known = |from: usize, to: usize| {
                    let steps = &pattern.steps[from..to];
                    (steps.iter()).try_fold(0, |state, step| after(table, state, step.value))
                };
                let from = (1..level).find_map(|from| known(from, level));
                if let (Some(state), Some(other)) = (known(0, level), from) {
                    table[state as usize] = other << TO;
                }
            }
        }
        Automaton { table, begins }
    }

    #[inline(never)]
    fn scan(&self, text: &[u8], patterns: &mut [Pattern], ways: &Ways<'_>) -> u64 {
        let mut state = 0;
        let mut sum = 0_u64;
        for (at, &byte) in text.iter().enumerate() {
            state = loop {
                if let Some(next) = after(self.table, state, byte) {
                    break next;
                }
                if state == 0 {
                    break 0;
                }
                state = self.table[state as usize] >> TO;
            };
            let number = self.begins[state as usize];
            if number != 0
                && let Some(pattern) = patterns.get_mut(number as usize - 1)
                && let Some(length) = try_at(&pattern.steps, &text[at + 1 - KNOWN..], ways)
            {
                pattern.found += 1;
                sum = (sum.rotate_left(7)).wrapping_add((at + length) as u64);
            }
        }
        sum
    }
}

/// A few kinds of steps behind the bytes that the automaton knows.
fn make(patterns: &mut [Pattern], random: &mut Random) {
    for pattern in patterns {
        let mut at = 0;
        let mut add = |kind: u8, value: u8| {
            pattern.steps[at] = Step { kind, value };
            at += 1;
        };
        // Seldom ones first, or most of the text would begin a pattern.
        add(step::BYTE, b'a' + (random.next() >> 20 & 15) as u8);
        for _ in 1..KNOWN {
            add(step::BYTE, letter(random));
        }
        for _ in 0..3 {
            let letter = letter(random);
            match random.next() % 6 {
                0 => {
                    add(step::LETTER, 0);
                    add(step::AGAIN, 1);
                }
                1 => {
                    add(step::SPLIT, 2);
                    add(step::ANY, 0);
                }
                2 => add(step::NOT, letter),
                3 => {
                    add(step::SKIP, 2 + (letter & 7));
                    add(step::HALF, letter & 0xf0);
                }
                4 => {
                    add(step::EITHER_CASE, letter);
                    add(step::ANY, 0);
                }
                _ => add(step::EITHER_CASE, letter),
            }
        }
        add(step::BYTE, letter(random));
        add(step::FOUND, 0);
        pattern.length = at as u32;
    }
}

/// Some letters come more often than others.
fn letter(random: &mut Random) -> u8 {
    let word = random.next() >> 20;
    b'a' + ((word & 15) * (word >> 4 & 15) / 16) as u8
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let mut random = Random(29);
    let text = room.take::<u8>(TEXT);
    for (at, byte) in text.iter_mut().enumerate() {
        *byte = if at & 15 < 11 {
            letter(&mut random)
        } else {
            (random.next() >> 24) as u8
        };
    }
    let patterns = room.take::<Pattern>(PATTERNS);
    make(patterns, &mut random);
    let automaton = Automaton::new(patterns, room);
    let ways = Ways::new(room.take::<Way<'_>>(WAYS));
    let mut result = 0_u64;
    for _ in 0..TIMES {
        let sum = automaton.scan(black_box(text), patterns, &ways);
        result = result.wrapping_mul(31).wrapping_add(sum);
    }
    patterns.iter().fold(result, |result, pattern| {
        result.rotate_left(3) ^ u64::from(pattern.found) << 8 ^ u64::from(pattern.length)
    })
}
