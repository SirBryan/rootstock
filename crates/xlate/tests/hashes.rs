//! Rounds of a hash as programs have them, which are emitted together, against the same instructions one at a time: those are
//! held to the chip's answers in `forms`.
#![cfg(target_arch = "x86_64")]

use std::cell::RefCell;
use std::rc::Rc;

use a64_tests::random::Random;
use a64_tests::sha512::{Block, Choice};
use a64_tests::{
    CODE_AT, Disturbance, Disturbed, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window,
};
use by_hand::Translator;
use run_user::{Error, Tester, features};
use runtime::{Hints, Host, Peek, Reach, Translate, Undone};
use state::{Cpu, Features, Plan, Vcpu};
use unit::{Ctx, Home, NoPeek, Unit, Words};

fn sha512h(d: u32, n: u32, m: u32) -> u32 {
    0xce60_8000 | m << 16 | n << 5 | d
}
fn sha512h2(d: u32, n: u32, m: u32) -> u32 {
    0xce60_8400 | m << 16 | n << 5 | d
}
fn sha512su0(d: u32, n: u32) -> u32 {
    0xcec0_8000 | n << 5 | d
}
fn sha512su1(d: u32, n: u32, m: u32) -> u32 {
    0xce60_8800 | m << 16 | n << 5 | d
}
fn ext(d: u32, n: u32, m: u32) -> u32 {
    0x6e00_4000 | m << 16 | n << 5 | d
}
fn mov(d: u32, n: u32) -> u32 {
    0x4ea0_1c00 | n << 16 | n << 5 | d
}
fn add(d: u32, n: u32, m: u32) -> u32 {
    0x4ee0_8400 | m << 16 | n << 5 | d
}

struct Runs {
    tester: Tester<Translator>,
    memory: Box<[u8; WINDOW_BYTES]>,
}

impl Runs {
    fn new(features: Features) -> Result<Runs, Error> {
        let plan = Plan::new(features);
        Ok(Runs {
            tester: Tester::new(Translator::new(plan.clone()), plan)?,
            memory: Box::new([0; WINDOW_BYTES]),
        })
    }

    fn run(&mut self, words: &[u32], v: &[u128; 32]) -> [u128; 32] {
        let mut state = State {
            x: [0; 31],
            sp: 0,
            pc: CODE_AT,
            nzcv: 0,
            v: *v,
            fpcr: 0,
            fpsr: 0,
        };
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut self.memory,
        };
        let outcome = self.tester.run(words, &mut state, &mut window);
        assert_eq!(outcome, Outcome::Done);
        state.v
    }

    /// All at once, uninterrupted and interrupted anywhere, gives what one after the other does.
    fn check(&mut self, words: &[u32], from: &[u128; 32]) {
        let to = words.iter().fold(*from, |v, word| self.run(&[*word], &v));
        assert_eq!(self.run(words, from), to, "{words:08x?} from {from:x?}");
        for instructions in 1.. {
            self.tester.interrupt_after(instructions);
            let found = self.run(words, from);
            assert_eq!(found, to, "{words:08x?} from {from:x?}, {instructions}");
            if !self.tester.was_interrupted() {
                break;
            }
        }
    }
}

fn numbers(random: &mut Random) -> [u128; 32] {
    [(); 32].map(|()| u128::from(random.bits()) << 64 | u128::from(random.bits()))
}

#[test]
fn rounds_of_sha_512_in_one_go_give_what_they_give_one_by_one() {
    let mut random = Random(3);
    for features in [Features::default(), features()] {
        let mut runs = Runs::new(features).unwrap();
        for times in 0..12 {
            let from = numbers(&mut random);
            // As two libraries have them, and without the words of later rounds.
            for words in [
                vec![
                    sha512h(27, 29, 28),
                    sha512su0(0, 1),
                    mov(28, 27),
                    sha512h2(27, 25, 24),
                    sha512su1(0, 7, 31),
                ],
                vec![
                    sha512h(27, 29, 28),
                    mov(28, 27),
                    sha512h2(27, 25, 24),
                    add(25, 25, 28),
                ],
                vec![
                    sha512h(3, 6, 7),
                    sha512su0(16, 17),
                    ext(5, 20, 21),
                    sha512su1(16, 23, 5),
                    add(4, 1, 3),
                    sha512h2(3, 1, 0),
                ],
                vec![sha512h(3, 6, 7), add(4, 3, 1), sha512h2(3, 1, 0)],
            ] {
                runs.check(&words, &from);
            }
            // Any registers, few enough that they often are the same ones.
            for _ in 0..20 {
                let mut r = || random.below(if times % 2 == 0 { 8 } else { 32 }) as u32;
                let d = r();
                let mut words = vec![sha512h(d, r(), r())];
                for _ in 0..r() % 5 {
                    words.push(match r() % 6 {
                        0 => mov(r(), d),
                        1 => add(r(), r(), d),
                        2 => add(r(), d, r()),
                        3 => sha512su0(r(), r()),
                        4 => sha512su1(r(), r(), r()),
                        _ => ext(r(), r(), r()),
                    });
                }
                words.push(sha512h2(d, r(), r()));
                runs.check(&words, &from);
            }
        }
    }
}

/// Whether two states are the same, and else what is not.
fn assert_same(found: &State, expected: &State, what: &str) {
    if found == expected {
        return;
    }
    let mut other = Vec::new();
    for n in 0..31 {
        if found.x[n] != expected.x[n] {
            other.push(format!("x{n} {:x} not {:x}", found.x[n], expected.x[n]));
        }
    }
    for n in 0..32 {
        if found.v[n] != expected.v[n] {
            other.push(format!(
                "v{n} {:032x} not {:032x}",
                found.v[n], expected.v[n]
            ));
        }
    }
    let rest = |state: &State| (state.sp, state.pc, state.nzcv, state.fpcr, state.fpsr);
    assert!(
        found == expected,
        "{what}: {other:#?}; {:x?} not {:x?}",
        rest(found),
        rest(expected)
    );
}

/// All 80 rounds of a block, which are done together, against the same instructions one at a time.
struct Together {
    choice: Choice,
    block: Block,
    from: State,
    memory: Box<[u8; WINDOW_BYTES]>,
}

/// Where a block's code finds the state, the block and the constants.
const HASH: usize = 0;
const BYTES: usize = 0x40;
const CONSTANTS: usize = 0x100;

impl Together {
    fn new(choice: Choice, random: &mut Random, constants: usize) -> Together {
        let mut memory = Box::new([0; WINDOW_BYTES]);
        memory.fill_with(|| random.bits() as u8);
        let mut x = [(); 31].map(|()| random.bits());
        for (register, at) in [
            (choice.hash, HASH),
            (choice.from, BYTES),
            (choice.base, constants),
        ] {
            x[register as usize] = WINDOW_AT + at as u64;
        }
        x[choice.blocks as usize] = 1;
        let from = State {
            x,
            sp: random.bits() & !15,
            pc: CODE_AT,
            nzcv: (random.below(16) as u32) << 28,
            v: numbers(random),
            fpcr: 0,
            fpsr: 0,
        };
        Together {
            block: Block::new(&choice),
            choice,
            from,
            memory,
        }
    }

    /// Only the rounds, from any state of the vector registers.
    fn rounds_alone(mut self) -> Together {
        let rounds = self.block.rounds.clone();
        self.block.words = self.block.words[rounds.start as usize..rounds.end as usize].to_vec();
        self.block.rounds = 0..self.block.words.len() as u32;
        self
    }

    /// The states in front of each instruction and behind the last, and how it ends.
    fn one_by_one<T: Translate>(&self, tester: &mut Tester<T>) -> (Vec<State>, Outcome) {
        let (mut state, mut memory) = (self.from, self.memory.clone());
        let mut all = vec![state];
        for &word in &self.block.words {
            let outcome = run_one(tester, word, &mut state, &mut memory);
            if outcome != Outcome::Done {
                return (all, outcome);
            }
            all.push(state);
        }
        (all, Outcome::Done)
    }

    fn all<T: Translate>(&self, tester: &mut Tester<T>) -> (State, Outcome) {
        let (mut state, mut memory) = (self.from, self.memory.clone());
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut memory,
        };
        let outcome = tester.run(&self.block.words, &mut state, &mut window);
        (state, outcome)
    }

    /// Whether the rounds are one row of a unit that begins at the first word.
    fn are_one(&self, plan: &Plan) -> bool {
        let request = xlate::Request {
            words: &self.block.words,
            entry: 0,
            ctx: Ctx::TBI,
            tagged: &[],
            ends: &Words::NONE,
            splits: &Words::NONE,
            ways: None,
            plan,
            limit: 100,
        };
        let mut unit = Unit::default();
        xlate::translate(&request, &mut NoPeek, &mut unit);
        assert_eq!(unit.check(), Ok(()));
        have_rounds_together(&unit) == Some(self.block.rounds.start)
    }
}

/// The first word of rounds that a unit does together.
fn have_rounds_together(unit: &Unit) -> Option<u32> {
    let row = unit.side.iter().find(|row| row.len == u8::MAX);
    row.map(|row| row.word)
}

fn run_one<T: Translate>(
    tester: &mut Tester<T>,
    word: u32,
    state: &mut State,
    memory: &mut [u8; WINDOW_BYTES],
) -> Outcome {
    let mut window = Window {
        at: WINDOW_AT,
        bytes: memory,
    };
    tester.run(&[word], state, &mut window)
}

/// The plans of machines of every kind, and those of Linux and macOS.
fn plans() -> Vec<Plan> {
    let own = features();
    let few = Features(own.0 & Features::GFNI.0);
    let kinds = [Features::default(), few, own];
    kinds
        .map(|features| [Plan::new(features), Plan::for_macos(features)])
        .concat()
}

/// Any registers, with the words where the plan has a place for them.
fn any_choice(random: &mut Random, plan: &Plan) -> Choice {
    loop {
        let choice = Choice::any(random);
        let has_home = |&v: &u32| matches!(plan.map.v[v as usize], Home::Reg(_));
        // Of 13 homes the words seldom have 8 by chance.
        let mut choice = Choice { ..choice };
        let mut all = [
            &choice.words[..],
            &choice.state,
            &choice.sums,
            &choice.others,
            &choice.before,
        ]
        .concat();
        let homes: Vec<u32> = all.iter().copied().filter(has_home).collect();
        for (at, home) in homes.into_iter().take(8).enumerate() {
            if let Some(old) = all.iter().position(|&v| v == home) {
                all.swap(at, old);
            }
        }
        choice.words.copy_from_slice(&all[..8]);
        choice.state.copy_from_slice(&all[8..12]);
        choice.sums.copy_from_slice(&all[12..20]);
        choice.others.copy_from_slice(&all[20..24]);
        choice.before.copy_from_slice(&all[24..28]);
        if choice.words.iter().all(has_home) {
            return choice;
        }
    }
}

#[test]
fn a_block_of_sha_512_at_once_gives_what_its_instructions_give() {
    let mut random = Random(17);
    for plan in plans() {
        let mut tester = Tester::new(Translator::new(plan.clone()), plan.clone()).unwrap();
        for times in 0..40 {
            let choice = if times == 0 {
                Choice::USUAL
            } else {
                any_choice(&mut random, &plan)
            };
            let whole = Together::new(choice, &mut random, CONSTANTS);
            let together = if times % 4 == 3 {
                whole
            } else {
                whole.rounds_alone()
            };
            assert!(together.are_one(&plan), "{:?}", together.choice);
            let (expected, outcome) = together.one_by_one(&mut tester);
            assert_eq!(outcome, Outcome::Done);
            let (found, outcome) = together.all(&mut tester);
            assert_eq!(outcome, Outcome::Done);
            let what = format!("{:?} for {:?}", together.choice, plan.features);
            assert_same(&found, expected.last().unwrap(), &what);
        }
    }
}

#[test]
fn many_blocks_of_sha_512_give_what_each_gives_alone() {
    let mut random = Random(23);
    for plan in plans() {
        let mut tester = Tester::new(Translator::new(plan.clone()), plan.clone()).unwrap();
        let choice = any_choice(&mut random, &plan);
        let mut together = Together::new(choice, &mut random, 0x800);
        // Two in a row, and both by themselves.
        together.from.x[together.choice.blocks as usize] = 2;
        let mut memory = together.memory.clone();
        let mut state = together.from;
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut memory,
        };
        assert_eq!(
            tester.run(&together.block.words, &mut state, &mut window),
            Outcome::Done
        );
        let mut apart = together.memory.clone();
        for block in 0..2 {
            let mut state = together.from;
            state.x[together.choice.blocks as usize] = 1;
            state.x[together.choice.from as usize] += 0x80 * block;
            let mut window = Window {
                at: WINDOW_AT,
                bytes: &mut apart,
            };
            assert_eq!(
                tester.run(&together.block.words, &mut state, &mut window),
                Outcome::Done
            );
        }
        assert_eq!(memory[..0x40], apart[..0x40]);
    }
}

#[test]
fn an_interrupt_in_a_block_of_sha_512_finds_the_state_of_an_instruction() {
    let mut random = Random(29);
    for plan in plans() {
        let mut tester = Tester::new(Translator::new(plan.clone()), plan.clone()).unwrap();
        let choice = any_choice(&mut random, &plan);
        let together = Together::new(choice, &mut random, CONSTANTS).rounds_alone();
        let (expected, _) = together.one_by_one(&mut tester);
        // Everywhere at the end, where the registers change, and here and there before.
        let mut length = 0;
        let mut after = 1;
        let mut found = [0; 2];
        loop {
            let mut state = together.from;
            let mut memory = together.memory.clone();
            let mut window = Window {
                at: WINDOW_AT,
                bytes: &mut memory,
            };
            let mut seen = None;
            let disturbance = Disturbance::Interrupt(after);
            let outcome = tester.run_disturbed(
                &together.block.words,
                &mut state,
                &mut window,
                disturbance,
                &mut |state, _| {
                    seen = Some(*state);
                },
            );
            assert_eq!(outcome, Outcome::Done);
            assert_same(&state, expected.last().unwrap(), &format!("after {after}"));
            let Some(seen) = seen else {
                length = length.max(after);
                break;
            };
            let at = (seen.pc - CODE_AT) as usize / 4;
            assert_same(&seen, &expected[at], &format!("after {after} at {at}"));
            found[usize::from(at != 0)] += 1;
            after += if at == 0 && after > 60 {
                1 + random.below(40) as u32
            } else {
                1
            };
        }
        assert!(found[0] > 30, "{found:?} of {length}");
        // Over the end, from the last change on, no step is left out.
        let last = length - 1;
        for after in last.saturating_sub(250)..=last {
            let mut state = together.from;
            let mut memory = together.memory.clone();
            let mut window = Window {
                at: WINDOW_AT,
                bytes: &mut memory,
            };
            tester.run_disturbed(
                &together.block.words,
                &mut state,
                &mut window,
                Disturbance::Interrupt(after),
                &mut |state, _| {
                    let at = (state.pc - CODE_AT) as usize / 4;
                    assert_same(state, &expected[at], &format!("after {after} at {at}"));
                },
            );
            assert_same(&state, expected.last().unwrap(), &format!("after {after}"));
        }
    }
}

#[test]
fn a_fault_in_a_block_of_sha_512_is_the_loads_own() {
    let mut random = Random(31);
    for plan in plans() {
        for missing in [1, 2, 9, 17, 31, 32] {
            let mut tester = Tester::new(Translator::new(plan.clone()), plan.clone()).unwrap();
            let choice = any_choice(&mut random, &plan);
            // So many of the constants' registers lie behind the window.
            let constants = WINDOW_BYTES - (32 - missing) * 16;
            let together = Together::new(choice, &mut random, constants).rounds_alone();
            assert!(together.are_one(&plan));
            let (expected, how) = together.one_by_one(&mut tester);
            assert!(matches!(how, Outcome::Fault { write: false, .. }));
            for _ in 0..3 {
                let (state, outcome) = together.all(&mut tester);
                assert_eq!(outcome, how);
                assert_same(
                    &state,
                    expected.last().unwrap(),
                    &format!("{missing} missing"),
                );
            }
        }
        // Each load may fault for a time.
        for disturbance in [Disturbance::Faults, Disturbance::Pages] {
            let mut tester = Tester::new(Translator::new(plan.clone()), plan.clone()).unwrap();
            let choice = any_choice(&mut random, &plan);
            let together = Together::new(choice, &mut random, 4096 - 0x100).rounds_alone();
            let (expected, _) = together.one_by_one(&mut tester);
            let (mut state, mut memory) = (together.from, together.memory.clone());
            let mut window = Window {
                at: WINDOW_AT,
                bytes: &mut memory,
            };
            let mut times = 0;
            let outcome = tester.run_disturbed(
                &together.block.words,
                &mut state,
                &mut window,
                disturbance,
                &mut |state, _| {
                    let at = (state.pc - CODE_AT) as usize / 4;
                    assert_same(state, &expected[at], &format!("at {at}"));
                    times += 1;
                },
            );
            assert_eq!(outcome, Outcome::Done);
            assert_same(&state, expected.last().unwrap(), "behind all faults");
            assert_eq!(times, 32, "one for each load");
        }
        // Or be done by hand, as from a device.
        let mut tester = Tester::by_hand(Translator::new(plan.clone()), plan.clone()).unwrap();
        let choice = any_choice(&mut random, &plan);
        let together = Together::new(choice, &mut random, CONSTANTS).rounds_alone();
        let (expected, _) = together.one_by_one(&mut tester);
        let (state, outcome) = together.all(&mut tester);
        assert_eq!(outcome, Outcome::Done);
        assert_same(&state, expected.last().unwrap(), "by hand");
    }
}

/// The first instruction speaks for all that are done together, so it may be none that accesses memory by itself.
#[test]
fn a_fault_of_a_later_constant_is_not_told_as_the_first_ones() {
    let mut random = Random(43);
    for plan in plans() {
        for missing in [1, 2, 17, 31, 32] {
            let mut tester = Tester::new(Translator::new(plan.clone()), plan.clone()).unwrap();
            let choice = any_choice(&mut random, &plan);
            let constants = WINDOW_BYTES - (32 - missing) * 16;
            let mut together = Together::new(choice, &mut random, constants).rounds_alone();
            // The first constant is loaded before all else.
            let words = &mut together.block.words;
            let is_load = |word: &u32| word & 0xffc0_0000 == 0x3dc0_0000;
            let at = words.iter().position(is_load).unwrap();
            words[..=at].rotate_right(1);
            let (expected, how) = together.one_by_one(&mut tester);
            assert!(matches!(how, Outcome::Fault { write: false, .. }));
            for _ in 0..3 {
                let (state, outcome) = together.all(&mut tester);
                assert_eq!(outcome, how);
                let what = format!("{missing} missing");
                assert_same(&state, expected.last().unwrap(), &what);
            }
        }
    }
}

/// Where each unit begins, and the first word of the rounds that it does together.
type MadeUnits = Vec<(u32, Option<u32>)>;

/// The translator where a unit ends in front of a word, as others have been entered there, or second versions are to be.
struct Ending {
    translator: Translator,
    ends: Words,
    splits: Words,
    made: Rc<RefCell<MadeUnits>>,
}

impl Translate for Ending {
    fn translate(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        hints: &Hints<'_>,
        peek: &mut dyn Peek,
        out: &mut Unit,
    ) -> bool {
        let mut ends = hints.ends.clone();
        for (all, own) in ends.0.iter_mut().zip(self.ends.0) {
            *all |= own;
        }
        let hints = Hints {
            ends: &ends,
            splits: &self.splits,
            ..*hints
        };
        let made = self
            .translator
            .translate(words, entry, ctx, &hints, peek, out);
        self.made
            .borrow_mut()
            .push((entry, have_rounds_together(out)));
        made
    }

    fn goes_on(&self, word: u32, ctx: Ctx) -> bool {
        self.translator.goes_on(word, ctx)
    }

    fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32) {
        self.translator.operate(number, cpu, word);
    }

    fn access(
        &mut self,
        number: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), Undone> {
        self.translator.access(number, vcpu, word, host)
    }

    fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
        self.translator.reach(vcpu, word)
    }
}

#[test]
fn rounds_of_sha_512_are_apart_where_another_unit_begins_in_them() {
    let mut random = Random(47);
    for plan in plans() {
        let choice = any_choice(&mut random, &plan);
        let together = Together::new(choice, &mut random, CONSTANTS);
        let first = together.block.rounds.start;
        let last = together.block.rounds.end - 1;
        for at in [first, first + 1, first + 7, (first + last) / 2, last] {
            for by_split in [false, true] {
                let mut here = Words::NONE;
                here.add(at);
                let [ends, splits] = if by_split {
                    [Words::NONE, here]
                } else {
                    [here, Words::NONE]
                };
                let made = Rc::default();
                let ending = Ending {
                    translator: Translator::new(plan.clone()),
                    ends,
                    splits,
                    made: Rc::clone(&made),
                };
                let mut tester = Tester::new(ending, plan.clone()).unwrap();
                let (expected, outcome) = together.one_by_one(&mut tester);
                assert_eq!(outcome, Outcome::Done);
                made.borrow_mut().clear();
                let (state, outcome) = together.all(&mut tester);
                assert_eq!(outcome, Outcome::Done);
                let what = format!("word {at} of {first} to {last}, split: {by_split}");
                assert_same(&state, expected.last().unwrap(), &what);
                let made = made.borrow();
                assert!(
                    made.iter().any(|&(entry, _)| entry == at),
                    "{what}: {made:?}"
                );
                // In front of their first word it is the other unit that has them, whole.
                let expected = (at == first).then_some((first, Some(first)));
                let have: Vec<_> = made.iter().filter(|(_, rounds)| rounds.is_some()).collect();
                assert_eq!(have, Vec::from_iter(&expected), "{what}: {made:?}");
            }
        }
    }
}

/// With a tag in the constants' address, which ARM ignores, and x86 has no page for it.
#[test]
fn the_constants_of_sha_512_may_have_a_tag_in_their_address() {
    let mut random = Random(37);
    for plan in plans() {
        let mut tester = Tester::new(Translator::new(plan.clone()), plan.clone()).unwrap();
        let choice = any_choice(&mut random, &plan);
        let mut together = Together::new(choice, &mut random, CONSTANTS).rounds_alone();
        together.from.x[together.choice.base as usize] |= 0x5a << 56;
        let (expected, how) = together.one_by_one(&mut tester);
        for _ in 0..3 {
            let (state, outcome) = together.all(&mut tester);
            assert_eq!(outcome, how);
            assert_same(&state, expected.last().unwrap(), "with a tag");
        }
    }
}

/// Whether changed rounds are found or not: they give what each instruction gives.
#[test]
fn rounds_of_sha_512_with_a_word_changed_give_what_they_say() {
    let mut random = Random(41);
    let plan = Plan::for_macos(features());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan.clone()).unwrap();
    let mut found = 0;
    for _ in 0..300 {
        let choice = any_choice(&mut random, &plan);
        let mut together = Together::new(choice, &mut random, CONSTANTS).rounds_alone();
        let words = &mut together.block.words;
        let at = random.below(words.len() as u64) as usize;
        // Two bits of a register's number; or an instruction done twice, or two in the other order.
        match random.below(4) {
            0 => words[at] ^= 1 << random.below(10),
            1 => words[at] ^= 1 << (16 + random.below(5)),
            2 => words.insert(at, words[at]),
            _ => {
                let next = (at + 1) % words.len();
                words.swap(at, next);
            }
        }
        let (expected, how) = together.one_by_one(&mut tester);
        let (state, outcome) = together.all(&mut tester);
        assert_eq!(outcome, how);
        let are_one = together.are_one(&plan);
        let what = format!("changed at {at}, together: {are_one}");
        assert_same(&state, expected.last().unwrap(), &what);
        found += u32::from(are_one);
    }
    // Most of those whose order alone is another one.
    assert!((20..200).contains(&found), "{found}");
}
