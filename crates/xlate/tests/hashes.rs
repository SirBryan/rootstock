//! Rounds of a hash as programs have them, which are emitted together, against the same instructions one at a time: those are
//! held to the chip's answers in `forms`.
#![cfg(target_arch = "x86_64")]

use a64_tests::random::Random;
use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::{Error, Tester, features};
use state::{Features, Plan};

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
