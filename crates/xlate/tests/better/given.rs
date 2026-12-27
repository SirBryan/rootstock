//! Given code in place of random programs: its second versions against the quick one and against its instructions one at a time, from
//! many states with memory behind the pointers.
//!
//! One test takes the loops of `loops`. For the one that is ignored, `GIVEN=FILE:ENTRY,ENTRY..` names a page of ARM words and the
//! words, as hexadecimal numbers, where a second version begins, or none for all that branches go back to. `BETTER` is how many
//! states each gets, and `BETTER_FIRST` which.

use std::fs;

use a64::{Flow, decode};

use super::*;

const PAGE_WORDS: usize = 4096;

/// The words that can run from `entry` on, without what is on other pages.
fn reached(page: &[u32], entry: usize) -> Vec<usize> {
    let (mut all, mut next) = (Vec::new(), vec![entry]);
    while let Some(at) = next.pop() {
        if at >= page.len() || all.contains(&at) {
            continue;
        }
        all.push(at);
        let to = |bytes: i64| at.wrapping_add_signed((bytes / 4) as isize);
        match decode(page[at]).flow() {
            Flow::Next | Flow::CallReg => next.push(at + 1),
            Flow::Jump(bytes) => next.push(to(bytes)),
            Flow::Call(bytes) | Flow::Cond(bytes) => next.extend([at + 1, to(bytes)]),
            Flow::JumpReg | Flow::Ret | Flow::Exception => {}
        }
    }
    all.sort_unstable();
    all
}

/// The page's words as a program that begins with a branch to `entry` and ends where they leave the page, and which word of the page
/// comes behind that branch.
fn program_of(page: &[u32], entry: usize) -> (Vec<u32>, usize) {
    let all = reached(page, entry);
    let first = all[0];
    // At least 120, as a short program may not run long.
    let count = (all[all.len() - 1] + 2 - first).max(120);
    let leave = |at: usize| 0x1400_0000 | (count - at) as u32;
    let mut words: Vec<u32> = (0..count).map(leave).collect();
    for at in all {
        words[at + 1 - first] = page[at];
    }
    words[0] = 0x1400_0000 | (entry + 1 - first) as u32;
    (words, first)
}

fn state(random: &mut Random, count: usize) -> (State, Box<[u8; WINDOW_BYTES]>) {
    let near = |random: &mut Random| {
        let at = WINDOW_AT + 0x800 + u64::from(random.below(0x3000));
        at & random.of(&[!0, !0x7, !0xf, !0x3f, !0xfff])
    };
    let base = near(random);
    let one = |random: &mut Random| match random.below(16) {
        0..4 => near(random),
        // Not far from another one, as the end of what it begins.
        4..7 => base + u64::from(random.below(9) * random.of(&[1, 4, 8, 16, 32])),
        7..9 => u64::from(random.below(5)),
        9 => u64::from(random.below(300)),
        10 => u64::from(random.next() as u32),
        11 => u64::from(random.below(3)).wrapping_neg(),
        12 => u64::from(random.below(3)).wrapping_neg() << 32 | u64::from(random.below(4)),
        _ => random.next(),
    };
    let mut state = State {
        x: std::array::from_fn(|_| one(random)),
        sp: WINDOW_AT + 0x2000 + 16 * u64::from(random.below(4)),
        pc: CODE_AT,
        nzcv: random.below(16) << 28,
        v: std::array::from_fn(|_| match random.below(4) {
            0 => 0,
            1 => u128::from(one(random)),
            _ => u128::from(random.next()) << 64 | u128::from(random.next()),
        }),
        fpcr: 0,
        fpsr: 0,
    };
    state.x[30] = CODE_AT + 4 * count as u64;
    let mut memory = Box::new([0; WINDOW_BYTES]);
    let kind = random.below(4);
    for some in memory.as_chunks_mut::<8>().0 {
        let what = match kind {
            0 => 0,
            1 => random.next(),
            2 => one(random),
            // Few bytes, and strings of them.
            _ => random.next() & 0x0101_0301_0101_0101,
        };
        *some = what.to_le_bytes();
    }
    (state, memory)
}

type End = (Outcome, State, Box<[u8; WINDOW_BYTES]>);

/// What the second version has done otherwise than the quick one.
fn unlike(one: &End, mut other: End) -> Option<String> {
    if matches!(one.0, Outcome::Fault { .. }) {
        // What a store of 16 bytes and more has written then may differ, and flags that nobody reads.
        other.2 = one.2.clone();
        other.1.nzcv = one.1.nzcv;
    }
    if *one == other {
        return None;
    }
    let registers = (0..31).map(|n| (format!("x{n}"), one.1.x[n].into(), other.1.x[n].into()));
    let vectors = (0..32).map(|n| (format!("v{n}"), one.1.v[n], other.1.v[n]));
    let others = [
        ("sp".into(), one.1.sp.into(), other.1.sp.into()),
        ("pc".into(), one.1.pc.into(), other.1.pc.into()),
        ("nzcv".into(), one.1.nzcv.into(), other.1.nzcv.into()),
    ];
    let all = registers.chain(vectors).chain(others);
    let wrong = all.filter(|(_, a, b): &(_, u128, u128)| a != b);
    let wrong: Vec<String> = wrong
        .map(|(name, a, b)| format!("{name} is {b:#x}, not {a:#x}"))
        .collect();
    let memory = if one.2 == other.2 {
        ""
    } else {
        ", the memory differs"
    };
    Some(format!(
        "{:?} for {:?}: {}{memory}",
        other.0,
        one.0,
        wrong.join(", ")
    ))
}

fn run(tester: &mut Tester<Twice>, case: &Case) -> End {
    let (mut state, mut memory) = (case.state, case.memory.clone());
    let mut window = Window {
        at: WINDOW_AT,
        bytes: &mut memory,
    };
    let outcome = tester.run(&case.words, &mut state, &mut window);
    (outcome, state, memory)
}

/// How often the words from `entry` on ran from this state, and where they went: not more than `most`.
fn way_of(tester: &mut Tester<Twice>, case: &Case, entry: u32, most: usize) -> Vec<u16> {
    let (mut at, mut memory) = (case.state, case.memory.clone());
    let mut path = Vec::new();
    while path.len() < most {
        let word = at.pc.wrapping_sub(CODE_AT) / 4;
        let Some(&inst) = case.words.get(word as usize) else {
            break;
        };
        path.push(word as u16);
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut memory,
        };
        if tester.run(&[inst], &mut at, &mut window) != Outcome::Done {
            break;
        }
    }
    let from = path.iter().position(|&word| u32::from(word) == entry);
    path.split_off(from.unwrap_or(path.len()))
}

#[test]
#[ignore = "it wants a file"]
fn what_a_file_has_does_what_its_instructions_do() -> Result<(), Box<dyn Error>> {
    let given = env::var("GIVEN")?;
    let (file, entries) = given.split_once(':').ok_or("GIVEN=FILE:ENTRY,..")?;
    let page: Vec<u32> = fs::read(file)?
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&word| u32::from_le_bytes(word))
        .collect();
    assert!(page.len() <= PAGE_WORDS, "one page");
    let named: Result<Vec<usize>, _> = entries
        .split(',')
        .filter(|entry| !entry.is_empty())
        .map(|entry| usize::from_str_radix(entry, 16))
        .collect();
    let count = number("BETTER")?.unwrap_or(1000);
    let first = number("BETTER_FIRST")?.unwrap_or(0);
    let given = Given {
        page: &page,
        start: None,
        rounds: count / 250,
        states: 250,
        first,
    };
    let bad = given.wrong(named?)?;
    assert_eq!(bad, 0, "see above");
    Ok(())
}

/// The loops of `loops` that turn no other one within.
#[test]
fn what_given_loops_do_is_what_their_instructions_do() -> Result<(), Box<dyn Error>> {
    const SOME: [&str; 7] = [
        "chain", "digits", "long", "count", "calls", "message", "keep",
    ];
    let mut bad = 0;
    for &(name, head, body) in loops::LOOPS.iter().filter(|one| SOME.contains(&one.0)) {
        println!("{name}:");
        let given = Given {
            page: body,
            start: Some(0),
            rounds: 2,
            states: 10,
            first: 0,
        };
        bad += given.wrong(vec![head.into()])?;
    }
    assert_eq!(bad, 0, "see above");
    Ok(())
}

struct Given<'a> {
    page: &'a [u32],
    /// Where a program begins that has an address in X0 and a count in X2. `None`: it is entered where the second version is.
    start: Option<usize>,
    /// Each entry gets so many paths, and each of them so many states.
    rounds: u32,
    states: u32,
    first: u32,
}

impl Given<'_> {
    /// How often a second version did something else, of those that begin at `entries`, or if there are none where branches go back to.
    fn wrong(&self, mut entries: Vec<usize>) -> Result<u32, Box<dyn Error>> {
        let &Given {
            page,
            start,
            rounds,
            states,
            first,
        } = self;
        if entries.is_empty() {
            for (at, &word) in page.iter().enumerate() {
                if let Flow::Cond(bytes) | Flow::Jump(bytes) = decode(word).flow()
                    && bytes < 0
                    && let Some(to) = at.checked_add_signed((bytes / 4) as isize)
                {
                    entries.push(to);
                }
            }
            entries.sort_unstable();
            entries.dedup();
        }
        let mut bad = 0;
        let plans = [
            Plan::for_macos(features()),
            Plan::for_macos(Features::default()),
        ];
        for (plan, &entry) in plans
            .iter()
            .flat_map(|plan| entries.iter().map(move |entry| (plan, entry)))
        {
            let (words, first_word) = program_of(page, start.unwrap_or(entry));
            let head = (entry + 1 - first_word) as u32;
            let mut random = Random::new(first << 16 | entry as u32);
            let any = |random: &mut Random| {
                let (mut state, memory) = state(random, words.len());
                if start.is_some() {
                    state.x[0] = WINDOW_AT + 0x1000 + 8 * u64::from(random.below(64));
                    state.x[2] = u64::from(1 + random.below(6));
                }
                Case {
                    words: words.clone(),
                    state,
                    memory,
                }
            };
            let (mut made, mut none, mut whole, mut ran, mut left) = (0, None, 0, 0, 0);
            for round in 0..rounds {
                // One tester after the other, as they have the same addresses.
                let mut quick = Tester::new(Twice::new(plan, Wish::default()), plan.clone())?;
                // A way that some state takes, which the others don't have to.
                let mut path = Vec::new();
                for _ in 0..200 {
                    let one = way_of(&mut quick, &any(&mut random), head, 2000);
                    let turns = one.iter().filter(|&&word| u32::from(word) == head).count();
                    if turns > 3 || path.is_empty() {
                        path = one;
                    }
                    if turns > 3 {
                        break;
                    }
                }
                if round % 4 == 3 {
                    // Once through is a way.
                    let once = path.iter().skip(1);
                    let once = once.take_while(|&&word| u32::from(word) != head).count();
                    path.truncate(1 + once);
                }
                let cases: Vec<Case> = (0..states).map(|_| any(&mut random)).collect();
                let first: Vec<_> = cases.iter().map(|case| run(&mut quick, case)).collect();
                drop(quick);
                let wish = Wish {
                    words: words.clone(),
                    entry: head,
                    path,
                    ..Wish::default()
                };
                let twice = Twice::new(plan, wish);
                let wish = twice.wish.clone();
                let mut second = Tester::new(twice, plan.clone())?;
                for (number, (case, one)) in cases.iter().zip(&first).enumerate() {
                    let mut what = Vec::new();
                    if number % 25 == 0 && round % 4 == 0 {
                        whole += 1;
                        what.extend(compare_program(&mut second, case));
                    }
                    // One that never ends has no answer.
                    if one.0 == Outcome::Endless {
                        left += 1;
                    } else {
                        ran += 1;
                        what.extend(unlike(one, run(&mut second, case)));
                    }
                    bad += what.len() as u32;
                    for what in what {
                        println!("at {entry:x}, round {round}, state {number}: {what}");
                    }
                    if bad > 3 {
                        return Ok(bad);
                    }
                }
                let wish = wish.borrow();
                made += usize::from(wish.made[0] > 0);
                none = none.or(wish.no);
            }
            println!(
                "at {entry:x}, plan {}: {made} regions of {rounds} rounds ({none:?}), {ran} states, {whole} in all ways, {left} without an end",
                plan.id
            );
        }
        Ok(bad)
    }
}
