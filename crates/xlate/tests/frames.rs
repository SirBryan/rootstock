//! Functions with a frame and loops, against the same instructions one at a time: what a unit does with a
//! register that some parts of it keep elsewhere than others.
//!
//! Each is run by itself, with its accesses done by hand, with an interrupt behind each host instruction, with
//! many in one run, so that units begin in the middle of its loops, and with every access faulting.
//!
//! `FRAMES=5000 FRAMES_FIRST=3` takes the fourth 5000 of them.
#![cfg(target_arch = "x86_64")]

use std::env;
use std::error::Error;

use a64_tests::case::Case;
use a64_tests::compare::compare_program;
use a64_tests::{CODE_AT, State, WINDOW_AT, WINDOW_BYTES};
use by_hand::Translator;
use run_user::{Tester, features};
use runtime::{Hints, NoPeek, Translate};
use state::{Features, Plan};
use unit::{Ctx, Unit};

struct Random(u64);

impl Random {
    fn new(number: u32) -> Random {
        let mut random = Random((u64::from(number) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        random.next();
        random
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, end: u32) -> u32 {
        ((self.next() >> 32) % u64::from(end)) as u32
    }

    fn one_in(&mut self, count: u32) -> bool {
        self.below(count) == 0
    }

    fn of<T: Copy>(&mut self, some: &[T]) -> T {
        some[self.below(some.len() as u32) as usize]
    }
}

const PACIBSP: u32 = 0xd503_237f;
const RETAB: u32 = 0xd65f_0fff;
const RET: u32 = 0xd65f_03c0;
/// `stp x29, x30, [sp, #-16]!`
const PUSH: u32 = 0xa9bf_7bfd;
/// `ldp x29, x30, [sp], #16`
const POP: u32 = 0xa8c1_7bfd;
/// `mov x29, sp`
const FRAME: u32 = 0x9100_03fd;
/// `ldr x9, [sp]` and `add x10, sp, #0`
const FROM_STACK: [u32; 2] = [0xf940_03e9, 0x9100_03ea];

/// What a part of the function works with.
struct Pool {
    general: Vec<u32>,
    vector: Vec<u32>,
}

impl Pool {
    /// X0 and X1 are addresses, X2 to X4 count the loops.
    fn new(random: &mut Random) -> Pool {
        let some = |random: &mut Random, all: &mut Vec<u32>, count| {
            (0..count)
                .map(|_| all.swap_remove(random.below(all.len() as u32) as usize))
                .collect()
        };
        let mut general = (5..18).chain(19..31).collect();
        let mut vector = (0..32).collect();
        let [x, v] = [(); 2].map(|()| 2 + random.below(6));
        Pool {
            general: some(random, &mut general, x),
            vector: some(random, &mut vector, v),
        }
    }
}

/// An instruction that has nothing to do with the frame, but may read the stack.
fn body(random: &mut Random, pool: &Pool) -> u32 {
    let mut x = || random.of(&pool.general);
    let [d, n, m] = [x(), x(), x()];
    let mut v = || random.of(&pool.vector);
    let [vd, vn, vm] = [v(), v(), v()];
    let base = random.below(2);
    let offset = random.below(64);
    match random.below(20) {
        0..3 => 0x8b00_0000 | m << 16 | n << 5 | d,        // add
        3 => 0xca00_0000 | m << 16 | n << 5 | d,           // eor
        4 => 0x9100_0000 | offset << 10 | n << 5 | d,      // add #
        5 => 0xeb00_001f | m << 16 | n << 5,               // cmp
        6 => 0x9a80_b000 | m << 16 | n << 5 | d,           // csel lt
        7 => 0x9b00_0000 | m << 16 | d << 10 | n << 5 | d, // madd
        8 => 0xf940_0000 | offset << 10 | base << 5 | d,   // ldr
        9 => 0xf900_0000 | offset << 10 | base << 5 | d,   // str
        10 => 0x3840_1400 | base << 5 | d,                 // ldrb, #1
        11 => 0x3800_1400 | base << 5 | d,                 // strb, #1
        12 if d != n => 0x6940_0000 | n << 10 | base << 5 | d, // ldpsw
        13 => 0xa900_0000 | n << 10 | base << 5 | d,       // stp
        14 => 0x3dc0_0000 | offset << 10 | base << 5 | vd, // ldr q
        15 => 0x3d80_0000 | offset << 10 | base << 5 | vd, // str q
        16 | 17 => 0x4ea0_8400 | vm << 16 | vn << 5 | vd,  // add 4s
        18 => 0x4ea0_9400 | vm << 16 | vn << 5 | vd,       // mla 4s
        _ => random.of(&FROM_STACK),
    }
}

/// A loop that goes round a few times, with others inside, down to X4.
fn turns(random: &mut Random, counter: u32, words: &mut Vec<u32>) {
    let count = 1 + random.below(4);
    words.push(0xd280_0000 | count << 5 | counter); // mov x, #
    let start = words.len();
    let pool = Pool::new(random);
    let some = |random: &mut Random, words: &mut Vec<u32>| {
        for _ in 0..random.below(12) {
            if random.one_in(10) {
                let bit = random.below(32);
                words.push(0x3600_0040 | bit << 19 | random.of(&pool.general)); // tbz, over the next
            }
            words.push(body(random, &pool));
        }
    };
    some(random, words);
    if counter < 4 {
        for _ in 0..random.below(3) {
            turns(random, counter + 1, words);
            some(random, words);
        }
    }
    words.push(0xf100_0400 | counter << 5 | counter); // subs x, x, #1
    let back = (start as u32).wrapping_sub(words.len() as u32) & 0x7_ffff;
    words.push(0x5400_0001 | back << 5); // b.ne
}

/// A function that saves X29 and X30, as compilers make them, with loops inside; mostly behind a call.
fn function(number: u32) -> Case {
    let random = &mut Random::new(number);
    let mut words = Vec::new();
    if !random.one_in(4) {
        words.extend([0x9400_0002, 0]); // bl over the next, which is put in below
    }
    let signed = random.one_in(2);
    if signed {
        words.push(PACIBSP);
    }
    words.extend([PUSH, FRAME]);
    for _ in 0..1 + random.below(2) {
        // X30 is as good as any other in there.
        turns(random, 2, &mut words);
    }
    words.extend([POP, if signed { RETAB } else { RET }]);
    if words[0] == 0x9400_0002 {
        words[1] = 0x1400_0000 | (words.len() as u32 - 1); // b behind it all
    }
    let mut state = State {
        x: std::array::from_fn(|_| random.next()),
        sp: WINDOW_AT + 0x3000 + 16 * u64::from(random.below(4)),
        pc: CODE_AT,
        nzcv: random.below(16) << 28,
        v: std::array::from_fn(|_| u128::from(random.next()) << 64 | u128::from(random.next())),
        fpcr: 0,
        fpsr: 0,
    };
    // Mostly at the end of a page, so that some accesses are in two.
    for x in [0, 1] {
        state.x[x] =
            WINDOW_AT + 0x1000 * u64::from(1 + random.below(2)) - u64::from(random.below(600));
    }
    // To nowhere, if it was not called.
    state.x[30] = CODE_AT + 0x8000;
    let mut memory = Box::new([0; WINDOW_BYTES]);
    memory.fill_with(|| random.next() as u8);
    Case {
        words,
        state,
        memory,
    }
}

fn number(name: &str) -> Result<Option<u32>, Box<dyn Error>> {
    let value = env::var(name).ok();
    Ok(value.map(|value| value.parse()).transpose()?)
}

#[test]
fn a_function_with_loops_does_what_its_instructions_do() -> Result<(), Box<dyn Error>> {
    let count = number("FRAMES")?.unwrap_or(6);
    let first = number("FRAMES_FIRST")?.unwrap_or(0) * count;
    for plan in [Plan::new(features()), Plan::for_macos(Features::default())] {
        let new = || Translator::new(plan.clone());
        let mut wrong = 0;
        for by_hand in [false, true] {
            let mut tester = if by_hand {
                Tester::by_hand(new(), plan.clone())
            } else {
                Tester::new(new(), plan.clone())
            }?;
            for number in first..first + count {
                let Some(what) = compare_program(&mut tester, &function(number)) else {
                    continue;
                };
                wrong += 1;
                if wrong < 4 {
                    println!("{number}, plan {}, by hand {by_hand}: {what}", plan.id);
                }
            }
        }
        assert_eq!(wrong, 0, "see above");
    }
    Ok(())
}

#[test]
fn a_vcpu_can_come_back_to_most_instructions_of_a_unit() {
    let mut translator = Translator::new(Plan::for_macos(Features::default()));
    let (mut words, mut ways) = (0, 0);
    for number in 0..100 {
        let mut unit = Unit::default();
        let page = function(number).words;
        assert!(translator.translate(&page, 0, Ctx::TBI, &Hints::NONE, &mut NoPeek, &mut unit));
        words += unit.used.iter().map(|range| range.len()).sum::<usize>();
        ways += unit.side.iter().filter(|row| row.enter).count();
    }
    println!("{ways} rows to enter for {words} instructions");
    // Two that are done together have one.
    assert!(ways * 100 > words * 85);
}
