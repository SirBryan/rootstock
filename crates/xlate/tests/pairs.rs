//! Vector instructions translated as one with those behind them, against the same translated one at a time.
//! Each program is also interrupted after every host instruction.
#![cfg(target_arch = "x86_64")]

use std::sync::atomic::{AtomicU32, Ordering};

use a64_tests::places::wrong;
use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use run_user::{Error, Tester};
use runtime::{Host, Peek, Reach, Translate, Undone};
use state::{Cpu, Features, Plan, Vcpu};
use unit::{Ctx, Unit};
use xlate::{Request, Translator, translate};

/// Translates as [`Translator`], or one instruction at a time where the last word is [`MARK`], which no
/// program reaches.
struct Either {
    translator: Translator,
    plan: Plan,
}

const MARK: u32 = 0xdead;

/// How many instructions were taken into the one before them.
static TAKEN_IN: AtomicU32 = AtomicU32::new(0);

impl Translate for Either {
    fn translate(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        tagged: &[u16],
        peek: &mut Peek<'_>,
        out: &mut Unit,
    ) -> bool {
        if words.contains(&MARK) {
            let request = Request {
                words,
                entry,
                ctx,
                tagged,
                plan: &self.plan,
                limit: 1,
            };
            translate(&request, peek, out);
        } else {
            self.translator
                .translate(words, entry, ctx, tagged, peek, out);
            let more = out.side.iter().map(|row| u32::from(row.len) - 1).sum();
            TAKEN_IN.fetch_add(more, Ordering::Relaxed);
        }
        assert_eq!(out.check(), Ok(()));
        assert_eq!(wrong(out, words, &self.plan.map), [], "{words:#010x?}");
        true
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

struct Random(u64);

impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 32) % u64::from(end)) as u32
    }

    /// Few registers, so that they often are the same: in either plan's homes, and beyond the smaller's.
    fn register(&mut self) -> u32 {
        [0, 1, 2, 3, 17, 30][self.below(6) as usize]
    }

    fn vector(&mut self) -> u128 {
        (0..16).fold(0, |all, _| {
            let byte = [0, 1, 0x7f, 0x80, 0xff, self.below(256), self.below(256)];
            all << 8 | u128::from(byte[self.below(7) as usize])
        })
    }
}

/// Bit 30, which says that an instruction takes the upper half.
const UPPER: u32 = 1 << 30;

/// Twice four rounds of SHA-256 as code has them: a copy of abcd, SHA256H and SHA256H2, mostly with the
/// right registers, and something before, between or behind these.
fn rounds(random: &mut Random) -> Vec<u32> {
    let mut program = Vec::new();
    for _ in 0..2 {
        let mut register = |usual: u32| match random.below(24) {
            0 => random.register(),
            _ => usual,
        };
        let [abcd, efgh, copy, words] = [0, 1, 2, 17].map(&mut register);
        let copied = register(abcd);
        let halves = [
            0x4ea0_1c00 | copied << 16 | copied << 5 | copy,
            0x5e00_4000 | register(words) << 16 | efgh << 5 | abcd,
            0x5e00_5000 | words << 16 | register(copy) << 5 | register(efgh),
        ];
        for half in halves {
            program.push(half);
            if random.below(2) == 0 {
                let mut other = |usual| match random.below(8) {
                    0 => random.register(),
                    _ => usual,
                };
                let [d, n, m] = [30, 3, 30].map(&mut other);
                // SHA256SU1, SHA256SU0, ADD, SHA512SU0
                let op = [
                    0x5e00_6000 | m << 16,
                    0x5e28_2800,
                    0x4ea0_8400 | m << 16,
                    0xcec0_8000,
                ];
                program.push(op[random.below(4) as usize] | n << 5 | d);
            }
        }
    }
    program
}

/// The two halves of something in either order, mostly with the same sources, and what may come behind.
fn program(random: &mut Random) -> Vec<u32> {
    let unsigned = random.below(2) << 29;
    let size = random.below(3);
    let first = match random.below(3) {
        0 => {
            // ADDL, SUBL, ABAL, ABDL, MLAL, MLSL, MULL
            let op = [0, 2, 5, 7, 8, 10, 12, 12][random.below(8) as usize];
            0x0e20_0000 | size << 22 | random.register() << 16 | op << 12
        }
        1 => {
            // MLAL, MLSL, MULL by a lane of 16 or 32 bits. Bits 20 and 21 are of the lane or the register.
            let op = [2, 6, 10, 10][random.below(4) as usize];
            let size = 1 + random.below(2);
            let lane = random.below(4) << 20 | random.below(2) << 11;
            0x0f00_0000 | size << 22 | lane | random.below(4) << 16 | op << 12
        }
        _ => 0x0f00_a400 | (8 << size | random.below(8 << size)) << 16,
    };
    let first = first | unsigned | random.register() << 5;
    let [one, other] = [random.register(), random.register()];
    let mut second = first;
    if random.below(8) == 0 {
        second = second & !(31 << 5) | random.register() << 5;
    }
    let order = random.below(2) * UPPER;
    let mut words = vec![first | order | one, second | (order ^ UPPER) | other];
    let (low, high) = if order == 0 {
        (one, other)
    } else {
        (other, one)
    };
    match random.below(4) {
        // UZP2, and mostly of these two, with elements of any size but D.
        0..3 => {
            let size = (first >> 22 & 3).min(2);
            words.push(0x4e00_5800 | size << 22 | high << 16 | low << 5 | random.register());
        }
        // UADDW
        _ => words.push(0x2e20_1000 | low << 16 | high << 5 | random.register()),
    }
    words
}

#[test]
fn halves_do_together_what_they_do_alone() {
    together_as_alone(program, 6_000, Features::default()).unwrap();
}

#[test]
fn rounds_of_sha256_do_together_what_they_do_alone() {
    if is_x86_feature_detected!("sha") {
        together_as_alone(rounds, 1_500, Features::SHA).unwrap();
    }
}

/// Compares many such programs, for a host with these features and one with AVX-512 too.
fn together_as_alone(
    program: fn(&mut Random) -> Vec<u32>,
    programs: u32,
    least: Features,
) -> Result<(), Error> {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let wide = is_x86_feature_detected!("avx512vbmi2") && is_x86_feature_detected!("avx512vl");
    // A process has room for one tester at a time.
    for features in [Some(least), wide.then_some(least.with(Features::AVX512))]
        .into_iter()
        .flatten()
    {
        let plan = Plan::new(features);
        let translator = Either {
            translator: Translator::new(plan.clone()),
            plan: plan.clone(),
        };
        let mut tester = Tester::new(translator, plan)?;
        let mut run = |words: &[u32], state: &mut State, interrupted: u32| {
            let mut memory = Window {
                at: WINDOW_AT,
                bytes: &mut [0; WINDOW_BYTES],
            };
            if interrupted != 0 {
                tester.interrupt_after(interrupted);
            }
            assert_eq!(tester.run(words, state, &mut memory), Outcome::Done);
            tester.was_interrupted()
        };
        TAKEN_IN.store(0, Ordering::Relaxed);
        for count in 0..programs {
            let words = program(&mut random);
            let from = State {
                x: [0; 31],
                sp: 0,
                pc: CODE_AT,
                nzcv: 0,
                v: std::array::from_fn(|_| random.vector()),
                fpcr: 0,
                fpsr: 0,
            };
            // Both jump over the last word.
            let ending = |last: u32| -> Vec<u32> {
                words.iter().copied().chain([0x1400_0002, last]).collect()
            };
            let (one_by_one, words) = (ending(MARK), ending(0xd503_201f));
            let mut alone = from;
            run(&one_by_one, &mut alone, 0);
            let text = || -> Vec<String> {
                let decoded = words.iter().map(|&word| a64::decode(word));
                decoded.map(|inst| inst.to_string()).collect()
            };
            let mut together = from;
            run(&words, &mut together, 0);
            assert_eq!(together, alone, "{:?}", text());
            if count % 16 != 0 {
                continue;
            }
            for instructions in 1.. {
                let mut together = from;
                let interrupted = run(&words, &mut together, instructions);
                assert_eq!(together, alone, "after {instructions} of {:?}", text());
                if !interrupted {
                    break;
                }
            }
        }
        let taken_in = TAKEN_IN.load(Ordering::Relaxed);
        assert!(taken_in > programs / 2, "{taken_in}");
    }
    Ok(())
}

#[test]
fn a_lane_loaded_into_a_register_makes_it_a_long_one() {
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let mut state = State {
        x: [7; 31],
        sp: 0,
        pc: CODE_AT,
        nzcv: 0,
        v: [0; 32],
        fpcr: 0,
        fpsr: 0,
    };
    state.x[1] = WINDOW_AT;
    let mut memory = Window {
        at: WINDOW_AT,
        bytes: &mut [1; WINDOW_BYTES],
    };
    // FMOV D30, X0; LD1 {V30.D}[1], [X1]; MOV V1.8B, V30.8B
    let words = [0x9e67_001e, 0x4d40_843e, 0x0ebe_1fc1];
    assert_eq!(tester.run(&words, &mut state, &mut memory), Outcome::Done);
    assert_eq!(state.v[30] as u64, 7);
    assert_ne!(state.v[30], 7);
    assert_eq!(state.v[1], 7);
}
