//! What the code does on this CPU, against `soft`, which is held to an ARM chip's answers.
extern crate std;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};

use a64::{Cond, Fp1Op, Fp2Op, Inst, Reg, Size, V, decode};
use a64_tests::random::Random;
use a64_tests::values::{Pair, float, integer, partner, product};
use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use run_user::Tester;
use state::{Cpu, Features, Flags, Plan, to_arm};
use unit::{Ctx, FlagsAt, Unit};

use crate::{Request, Translator, soft};

const FZ16: u32 = 1 << 19;
const FZ: u32 = 1 << 24;
const DN: u32 = 1 << 25;
const AHP: u32 = 1 << 26;

const UNDERFLOW: u32 = 1 << 3;
const INEXACT: u32 = 1 << 4;
const INPUT_DENORMAL: u32 = 1 << 7;

/// The fields of an instruction's word that name registers, by their lowest bits.
#[derive(Clone, Copy)]
enum Field {
    Vector(u32),
    General(u32),
}

/// The register fields of a scalar floating-point instruction. `None`: it is another one.
fn fields(inst: &Inst) -> Option<Vec<Field>> {
    use Field::{General as X, Vector as D};
    Some(match inst {
        Inst::FmovToGp { .. } | Inst::FpToInt { .. } | Inst::Fjcvtzs { .. } => vec![X(0), D(5)],
        Inst::FmovFromGp { .. } | Inst::IntToFp { .. } => vec![D(0), X(5)],
        Inst::Fp1 { .. } | Inst::Fcvt { .. } | Inst::Bfcvt { .. } => vec![D(0), D(5)],
        Inst::Fp2 { .. } | Inst::Fcsel { .. } => vec![D(0), D(5), D(16)],
        Inst::Fp3 { .. } => vec![D(0), D(5), D(16), D(10)],
        Inst::Fcmp { .. } | Inst::Fccmp { .. } => vec![D(5), D(16)],
        Inst::FcmpZero { .. } => vec![D(5)],
        Inst::FmovImm { .. } => vec![D(0)],
        _ => return None,
    })
}

/// Every form of every scalar floating-point instruction, with all registers 0, by its name.
fn forms() -> BTreeMap<String, Vec<u32>> {
    let mut forms = BTreeMap::<String, Vec<u32>>::new();
    for bits in 0..1u32 << 21 {
        // Bits 31 and 24 to 10, and the lowest 5, which are not a register everywhere.
        let word = bits >> 20 << 31 | 0xf << 25 | (bits >> 5 & 0x7fff) << 10 | bits & 31;
        let inst = decode(word);
        let Some(fields) = fields(&inst) else {
            continue;
        };
        let register = fields.iter().fold(0, |all, field| {
            let (Field::Vector(at) | Field::General(at)) = *field;
            all | 31 << at
        });
        if word & register == 0 {
            let name = inst.to_string();
            let name = name.split(' ').next().unwrap_or_default();
            let fixed = matches!(
                inst,
                Inst::FpToInt { fbits: 1.., .. } | Inst::IntToFp { fbits: 1.., .. }
            );
            forms
                .entry(format!("{name}{}", if fixed { " fixed" } else { "" }))
                .or_default()
                .push(word);
        }
    }
    forms
}

fn low(cpu: &Cpu, register: V, size: Size) -> u64 {
    cpu.v[usize::from(register.0)][0] & u64::MAX >> (64 - size.bits())
}

fn general(cpu: &Cpu, register: Reg) -> u64 {
    cpu.x
        .get(usize::from(register.0))
        .copied()
        .unwrap_or_default()
}

fn holds(cond: Cond, nzcv: u32) -> bool {
    let [n, z, c, v] = [31, 30, 29, 28].map(|bit| nzcv >> bit & 1 != 0);
    let holds = match cond as u32 / 2 {
        0 => z,
        1 => c,
        2 => n,
        3 => v,
        4 => c && !z,
        5 => n == v,
        6 => n == v && !z,
        _ => return true,
    };
    holds != (cond as u32 % 2 == 1)
}

/// Does an instruction, those that `soft` leaves out included. Gives the bits of FPSR that may be
/// otherwise, as docs/plan.md says.
fn step(cpu: &mut Cpu, word: u32) -> u32 {
    let inst = decode(word);
    let mut write = |vd: V, value| cpu.v[usize::from(vd.0)] = value;
    match inst {
        Inst::FmovToGp {
            size, top, rd, vn, ..
        } => {
            let value = match top {
                true => cpu.v[usize::from(vn.0)][1],
                false => low(cpu, vn, size),
            };
            if let Some(to) = cpu.x.get_mut(usize::from(rd.0)) {
                *to = value;
            }
        }
        Inst::FmovFromGp {
            top: true, vd, rn, ..
        } => {
            cpu.v[usize::from(vd.0)][1] = general(cpu, rn);
        }
        Inst::FmovFromGp { size, vd, rn, .. } => {
            let value = general(cpu, rn) & u64::MAX >> (64 - size.bits());
            cpu.v[usize::from(vd.0)] = [value, 0];
        }
        Inst::FmovImm { vd, bits, .. } => write(vd, [bits, 0]),
        Inst::Fcsel {
            size,
            vd,
            vn,
            vm,
            cond,
        } => {
            let nzcv = to_arm(FlagsAt::Saved, cpu.flags, 0);
            let from = if holds(cond, nzcv) { vn } else { vm };
            cpu.v[usize::from(vd.0)] = [low(cpu, from, size), 0];
        }
        _ => assert!(soft::operate(cpu, 0, word), "{inst}"),
    }
    let flushed = if cpu.fpcr & FZ != 0 {
        INEXACT | INPUT_DENORMAL
    } else {
        0
    };
    let result = match inst {
        Inst::Fp2 {
            op: Fp2Op::Mul | Fp2Op::Nmul,
            size,
            vd,
            ..
        }
        | Inst::Fp3 { size, vd, .. }
        | Inst::Fcvt { to: size, vd, .. } => Some((vd, size)),
        _ => None,
    };
    let least = result.is_some_and(|(vd, size)| {
        let least = match size {
            Size::H => 1 << 10,
            Size::S => 1 << 23,
            _ => 1 << 52,
        };
        low(cpu, vd, size) & u64::MAX >> (65 - size.bits()) == least
    });
    flushed | if least { UNDERFLOW } else { 0 }
}

/// A few words in a row, on few registers, so that one reads what another wrote.
struct Program {
    words: Vec<u32>,
    vectors: [u8; 4],
    generals: [u8; 3],
    /// The size to make numbers of.
    size: Size,
}

fn program(random: &mut Random, forms: &[&Vec<u32>]) -> Program {
    let vectors = [(); 4].map(|()| random.below(32) as u8);
    let generals = [random.below(31) as u8, random.below(31) as u8, 31];
    let mut size = Size::D;
    let words = (0..=random.below(3))
        .map(|_| {
            let form = forms[random.below(forms.len() as u64) as usize];
            let word = form[random.below(form.len() as u64) as usize];
            let inst = decode(word);
            size = match inst {
                Inst::Fp1 { size, .. }
                | Inst::Fp2 { size, .. }
                | Inst::Fp3 { size, .. }
                | Inst::Fcmp { size, .. }
                | Inst::Fccmp { size, .. }
                | Inst::FcmpZero { size, .. }
                | Inst::FpToInt { size, .. }
                | Inst::Fcvt { from: size, .. } => size,
                Inst::Bfcvt { .. } => Size::S,
                _ => size,
            };
            let fields = fields(&inst).unwrap_or_default();
            fields.into_iter().fold(word, |word, field| match field {
                Field::Vector(at) => word | u32::from(vectors[random.below(4) as usize]) << at,
                Field::General(at) => word | u32::from(generals[random.below(3) as usize]) << at,
            })
        })
        .collect();
    Program {
        words,
        vectors,
        generals,
        size,
    }
}

fn fpcr(random: &mut Random) -> u32 {
    let rounding = (random.below(8).saturating_sub(4) as u32) << 22;
    let modes = [FZ, DN, FZ16, AHP];
    let modes = modes.into_iter().filter(|_| random.below(5) == 0);
    rounding | modes.fold(0, |all, mode| all | mode)
}

fn start(random: &mut Random, program: &Program) -> State {
    let mut state = State {
        x: core::array::from_fn(|_| random.bits()),
        sp: random.bits(),
        pc: CODE_AT,
        nzcv: (random.below(16) as u32) << 28,
        v: core::array::from_fn(|_| u128::from(random.bits()) << 64 | u128::from(random.bits())),
        fpcr: fpcr(random),
        fpsr: if random.below(2) == 0 { 0 } else { 1 << 27 },
    };
    for register in program.generals {
        if let Some(x) = state.x.get_mut(usize::from(register)) {
            *x = integer(random, 64);
        }
    }
    let size = program.size;
    let n = float(random, size);
    let m = if random.below(2) == 0 {
        float(random, size)
    } else {
        let pair = [Pair::Sum, Pair::Product, Pair::Quotient][random.below(3) as usize];
        partner(random, size, pair, n)
    };
    let values = [n, m, product(random, size, n, m), float(random, size)];
    for (register, value) in program.vectors.into_iter().zip(values) {
        // What is beside the number is anything, or zero as behind another scalar instruction.
        let beside = !0 << size.bits();
        let v = &mut state.v[usize::from(register)];
        *v = *v & beside & if random.below(2) == 0 { !0 } else { 0 } | u128::from(value);
    }
    state
}

/// What `soft` makes of the program, and the bits of FPSR that may be otherwise.
fn expected(state: &State, words: &[u32]) -> (State, u32) {
    let mut cpu = Cpu::RESET;
    cpu.x = state.x;
    cpu.v = state.v.map(|v| [v as u64, (v >> 64) as u64]);
    cpu.flags = Flags::from_arm(state.nzcv);
    cpu.fpcr = state.fpcr;
    cpu.set_fpsr(state.fpsr);
    let loose = words
        .iter()
        .fold(0, |all, &word| all | step(&mut cpu, word));
    let after = State {
        x: cpu.x,
        pc: state.pc + 4 * words.len() as u64,
        nzcv: to_arm(FlagsAt::Saved, cpu.flags, 0),
        v: cpu.v.map(|[a, b]| u128::from(b) << 64 | u128::from(a)),
        fpsr: cpu.fpsr(),
        ..*state
    };
    (after, loose)
}

#[test]
fn programs_give_what_arm_arithmetic_gives() {
    const PROGRAMS: usize = 30_000;
    let forms = forms();
    let names: Vec<&String> = forms.keys().collect();
    let all: Vec<&Vec<u32>> = forms.values().collect();
    assert!(names.len() > 50, "{names:?}");
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let mut random = Random(1);
    let mut window = Box::new([0; WINDOW_BYTES]);
    for _ in 0..PROGRAMS {
        let program = program(&mut random, &all);
        for _ in 0..6 {
            let before = start(&mut random, &program);
            let (after, loose) = expected(&before, &program.words);
            let mut now = before;
            let mut memory = Window {
                at: WINDOW_AT,
                bytes: &mut window,
            };
            let outcome = tester.run(&program.words, &mut now, &mut memory);
            let text: Vec<String> = program
                .words
                .iter()
                .map(|&word| format!("{word:08x} {}", decode(word)))
                .collect();
            assert_eq!(outcome, Outcome::Done, "{text:#?}");
            now.fpsr = now.fpsr & !loose | after.fpsr & loose;
            assert!(
                now == after,
                "{text:#?}\nbefore {before:x?}\nexpected {after:x?}\ncame {now:x?}"
            );
        }
    }
}

/// The plan with 32 vector registers knows fewer instructions, and the assembler says so.
#[test]
fn every_form_has_code_for_every_register_and_mode() {
    let forms = forms();
    for features in [Features::default(), Features::AVX512] {
        let plan = Plan::new(features);
        for word in forms.values().flatten() {
            let fields = fields(&decode(*word)).unwrap_or_default();
            // V8 to V15 are the last to get a register: 31 is in one, and 15 in memory without AVX-512.
            for register in [0, 15, 31] {
                let word = fields.iter().fold(*word, |word, field| {
                    let (Field::Vector(at) | Field::General(at)) = *field;
                    word | register << at
                });
                for ctx in [Ctx(0), Ctx::FP_FLUSH, Ctx::FP_ONE_NAN, Ctx::FP_HALF] {
                    let mut unit = Unit::default();
                    let request = Request {
                        words: &[word],
                        entry: 0,
                        ctx,
                        plan: &plan,
                        limit: 1,
                    };
                    crate::translate(&request, &mut unit);
                    let undefined = |reloc: &unit::Reloc| {
                        matches!(
                            reloc,
                            unit::Reloc::Stub {
                                id: unit::Stub::Undefined,
                                ..
                            }
                        )
                    };
                    assert!(!unit.relocs.iter().any(undefined), "{}", decode(word));
                }
            }
        }
    }
}

/// A number that is not special costs a call of the runtime nowhere in FPCR's default state.
#[test]
fn moves_and_signs_never_ask_the_runtime() {
    let plan = Plan::new(Features::default());
    for word in forms().into_values().flatten() {
        let inst = decode(word);
        let plain = matches!(
            inst,
            Inst::FmovToGp { .. }
                | Inst::FmovFromGp { .. }
                | Inst::FmovImm { .. }
                | Inst::Fcsel { .. }
                | Inst::Fp1 {
                    op: Fp1Op::Mov | Fp1Op::Abs | Fp1Op::Neg,
                    ..
                }
        );
        if plain {
            let mut unit = Unit::default();
            let request = Request {
                words: &[word],
                entry: 0,
                ctx: Ctx::FP_FLUSH.with(Ctx::FP_ONE_NAN).with(Ctx::FP_HALF),
                plan: &plan,
                limit: 1,
            };
            crate::translate(&request, &mut unit);
            assert!(unit.relocs.is_empty(), "{inst}");
        }
    }
}
