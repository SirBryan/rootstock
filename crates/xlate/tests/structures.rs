//! LD2 to LD4 and ST2 to ST4 of every size, from any register on, at any address and over the end of the last page.
#![cfg(target_arch = "x86_64")]

use std::error::Error;

use a64_tests::random::Random;
use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::{Tester, features};
use state::{Features, Plan};

const END: u64 = WINDOW_AT + WINDOW_BYTES as u64;

/// An access by X0, which goes on by its length.
#[derive(Clone, Copy, Debug)]
struct Form {
    load: bool,
    /// Whole registers, not halves.
    q: bool,
    /// The registers of a structure, from this one on. V0 comes after V31.
    regs: usize,
    first: usize,
    /// Of an element, the logarithm of its bytes.
    esz: usize,
}

impl Form {
    fn all() -> impl Iterator<Item = Form> {
        (0..2 * 2 * 3 * 32 * 4).map(|n| Form {
            load: n % 2 != 0,
            q: n / 2 % 2 != 0,
            regs: 2 + n / 4 % 3,
            first: n / 12 % 32,
            esz: n / 384,
        })
    }

    /// Halves have no elements of 64 bits.
    fn is_one(self) -> bool {
        self.q || self.esz != 3
    }

    fn word(self) -> u32 {
        let op: u32 = [0b1000, 0b0100, 0b0000][self.regs - 2];
        let flags = u32::from(self.q) << 30 | u32::from(self.load) << 22;
        0x0c9f_0000 | flags | op << 12 | (self.esz as u32) << 10 | self.first as u32
    }

    fn bytes(self) -> usize {
        self.regs * self.length()
    }

    /// Of a register.
    fn length(self) -> usize {
        if self.q { 16 } else { 8 }
    }

    /// Which register the byte at this place in memory belongs to, and which of its bytes it is.
    fn place(self, at: usize) -> (usize, usize) {
        let (element, byte) = (at >> self.esz, at % (1 << self.esz));
        let register = (self.first + element % self.regs) % 32;
        (register, ((element / self.regs) << self.esz) + byte)
    }
}

fn tester(features: Features) -> Result<Tester<Translator>, run_user::Error> {
    let plan = Plan::new(features);
    Tester::new(Translator::new(plan.clone()), plan)
}

fn start(base: u64, random: &mut Random) -> (State, Box<[u8; WINDOW_BYTES]>) {
    let state = State {
        x: std::array::from_fn(|n| if n == 0 { base } else { n as u64 }),
        sp: 0,
        pc: CODE_AT,
        nzcv: 0,
        v: std::array::from_fn(|_| u128::from(random.bits()) << 64 | u128::from(random.bits())),
        fpcr: 0,
        fpsr: 0,
    };
    let mut memory = Box::new([0; WINDOW_BYTES]);
    memory.fill_with(|| random.below(256) as u8);
    (state, memory)
}

#[test]
fn each_element_goes_to_its_register_and_back() -> Result<(), Box<dyn Error>> {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for features in [Features::default(), features()] {
        let mut tester = tester(features)?;
        for form in Form::all().filter(|form| form.is_one()) {
            for offset in [64, 72, 65 + random.below(64)] {
                let base = WINDOW_AT + offset;
                let (mut state, mut memory) = start(base, &mut random);
                let (mut then, mut stored) = (state, *memory);
                then.x[0] += form.bytes() as u64;
                if form.load {
                    for r in 0..form.regs {
                        then.v[(form.first + r) % 32] = 0;
                    }
                }
                for at in 0..form.bytes() {
                    let (register, byte) = form.place(at);
                    let there = &mut stored[offset as usize + at];
                    if form.load {
                        then.v[register] |= u128::from(*there) << (8 * byte);
                    } else {
                        *there = (state.v[register] >> (8 * byte)) as u8;
                    }
                }
                let mut window = Window {
                    at: WINDOW_AT,
                    bytes: &mut memory,
                };
                let outcome = tester.run(&[form.word()], &mut state, &mut window);
                let what = format!("{form:?} at {offset}, {features:?}");
                assert_eq!(outcome, Outcome::Done, "{what}");
                assert_eq!((state.x, state.v), (then.x, then.v), "{what}");
                assert!(*memory == stored, "{what}");
            }
        }
    }
    Ok(())
}

/// Wherever in the structure the last page ends, no register has changed. Of what a store has in that page, bytes may be stored.
#[test]
fn a_fault_in_the_next_page_changes_no_register() -> Result<(), Box<dyn Error>> {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for features in [Features::default(), features()] {
        let mut tester = tester(features)?;
        for form in Form::all().filter(|form| form.is_one()) {
            for inside in [1 + random.below(form.bytes() as u64 - 1), 8, 16, 32, 48] {
                if inside >= form.bytes() as u64 {
                    continue;
                }
                let base = END - inside;
                let (mut state, mut memory) = start(base, &mut random);
                let (before, old) = (state, *memory);
                let mut window = Window {
                    at: WINDOW_AT,
                    bytes: &mut memory,
                };
                let outcome = tester.run(&[form.word()], &mut state, &mut window);
                let what = format!("{form:?}, {inside} bytes inside, {features:?}");
                let write = !form.load;
                assert_eq!(outcome, Outcome::Fault { va: END, write }, "{what}");
                assert_eq!((state.x, state.v), (before.x, before.v), "{what}");
                for (at, (&now, &old)) in memory.iter().zip(&old).enumerate() {
                    let inside = (WINDOW_AT + at as u64).checked_sub(base);
                    let new = inside.filter(|_| !form.load).map(|at| {
                        let (register, byte) = form.place(at as usize);
                        (before.v[register] >> (8 * byte)) as u8
                    });
                    assert!(now == old || Some(now) == new, "{what}: byte {at}");
                }
            }
        }
    }
    Ok(())
}
