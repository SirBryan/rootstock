//! Code that is found on a machine, in a file of nothing but its pages of 16 KiB.
//!
//! ```sh
//! FOUND=FILE FOUND_PAGES=0-24 cargo nextest run --profile long -p xlate --test found --run-ignored all --no-capture
//! ```
//!
//! That is without `--release` for the translator's own assertions. `FOUND_EVERY=10 FOUND_FIRST=3` runs from the
//! words 3, 13, 23 and so on of each page, and `FOUND_SEEDS=5-9` with other registers, four times each.
#![cfg(target_arch = "x86_64")]

use std::env;
use std::error::Error;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::panic::{AssertUnwindSafe, catch_unwind};

use a64::{Auth, BarrierOp, Flow, Inst, SysReg, decode};
use a64_tests::case::{Case, untestable};
use a64_tests::compare::compare_program;
use a64_tests::random::Random;
use a64_tests::values::{self, Class};
use a64_tests::{CODE_AT, State, WINDOW_AT, WINDOW_BYTES};
use run_user::{Tester, features};
use runtime::{Hints, Translate};
use state::{Features, Plan};
use unit::{Ctx, Unit};
use xlate::Translator;

const PAGE: usize = 16384;
const BRK: u32 = 0xd420_0000;
const BR_X16: u32 = 0xd61f_0200;

/// The word, or one that ends the run where it can't run here.
fn stand_in(word: u32) -> u32 {
    let inst = decode(word);
    let signs = matches!(
        inst,
        Inst::Pac { .. }
            | Inst::BranchReg {
                auth: Auth::With { .. },
                ..
            }
    );
    let exclusive = matches!(
        inst,
        Inst::LoadEx { .. }
            | Inst::LoadExPair { .. }
            | Inst::StoreEx { .. }
            | Inst::StoreExPair { .. }
            | Inst::Exc { .. }
            | Inst::Barrier {
                op: BarrierOp::Clrex,
                ..
            }
    );
    let system = matches!(inst, Inst::Msr { reg, .. } | Inst::Mrs { reg, .. }
        if ![SysReg::NZCV, SysReg::FPCR, SysReg::FPSR].contains(&reg));
    let x18 = (inst.uses().x | inst.defs().x) >> 18 & 1 != 0;
    let itself = matches!(inst.flow(), Flow::Jump(0) | Flow::Cond(0));
    let runs = (signs || untestable(&inst).is_none()) && !exclusive && !system && !x18 && !itself;
    if runs { word } else { BRK }
}

/// Mostly addresses near each other, as code that moves bytes has, some at the window's end or between two
/// host pages.
fn pointer(random: &mut Random) -> u64 {
    let edge = [4096, 8192, 12288, WINDOW_BYTES as u64][random.below(4) as usize];
    let at = match random.below(4) {
        0 => edge - random.below(96).min(edge),
        1 => 8192 - 512 + random.below(1024),
        _ => 2048 + random.below(12288),
    };
    let unit = [1, 1, 8, 16][random.below(4) as usize];
    WINDOW_AT + at / unit * unit
}

fn value(random: &mut Random) -> u64 {
    match random.below(8) {
        0..5 => pointer(random),
        5 | 6 => random.below(80),
        _ => values::integer(random, 64),
    }
}

fn case(words: &[u32], start: usize, random: &mut Random) -> Case {
    let longest = [24, 100, 800, 4096][random.below(4) as usize];
    // A loop goes back to before where it is entered. The way there is a branch that no unit looks behind.
    let first = start.saturating_sub(1 + random.below(longest as u64) as usize);
    let last = (start + longest).min(words.len());
    let mut around = words[first..last].to_vec();
    if first < start {
        around[0] = BR_X16;
    }
    let mut memory = Box::new([0; WINDOW_BYTES]);
    let bytes = random.below(3) == 0;
    for word in memory.as_chunks_mut().0 {
        *word = if bytes { random.bits() } else { value(random) }.to_le_bytes();
    }
    let vectors = [
        Class::Int(a64::Size::B),
        Class::Int(a64::Size::S),
        Class::Fp(a64::Size::S),
    ];
    Case {
        words: around,
        state: State {
            x: std::array::from_fn(|n| match n {
                16 => CODE_AT + (start - first) as u64 * 4,
                18 => 0,
                _ => value(random),
            }),
            sp: pointer(random) & !15,
            pc: CODE_AT,
            nzcv: random.word() & 0xf000_0000,
            v: std::array::from_fn(|_| {
                let class = vectors[random.below(3) as usize];
                values::vector(random, class)
            }),
            fpcr: 0,
            fpsr: 0,
        },
        memory,
    }
}

struct Page {
    number: u64,
    words: Vec<u32>,
}

/// The pages to look at.
fn pages() -> Result<Vec<Page>, Box<dyn Error>> {
    let file = File::open(env::var("FOUND")?)?;
    let pages = range("FOUND_PAGES").ok_or("FOUND_PAGES=FROM-TO")??;
    let read = |number| -> io::Result<_> {
        let mut bytes = vec![0; PAGE];
        file.read_exact_at(&mut bytes, number * PAGE as u64)?;
        let words = bytes.as_chunks().0.iter();
        let words = words.map(|&word| u32::from_le_bytes(word)).collect();
        Ok(Page { number, words })
    };
    Ok(pages.map(read).collect::<Result<_, _>>()?)
}

/// `FROM-TO`, without the last.
fn range(name: &str) -> Option<Result<Range<u64>, Box<dyn Error>>> {
    let value = env::var(name).ok()?;
    let (from, to) = value.split_once('-')?;
    let both = from.parse().and_then(|from| Ok(from..to.parse()?));
    Some(both.map_err(Into::into))
}

fn number(name: &str, or: usize) -> Result<usize, Box<dyn Error>> {
    let value = env::var(name).ok();
    Ok(value.map_or(Ok(or), |value| value.parse())?)
}

/// From every word, which has the translator's assertions look at each unit: no register, memory or luck is needed
/// to meet what they are about.
#[test]
#[ignore = "needs a file of code"]
fn found_code_can_be_translated_from_every_word() -> Result<(), Box<dyn Error>> {
    let mut wrong = 0;
    for Page {
        number: page,
        words,
    } in pages()?
    {
        for features in [features(), Features::default()] {
            let mut translator = Translator::new(Plan::new(features));
            for start in 0..words.len() as u32 {
                let made = catch_unwind(AssertUnwindSafe(|| {
                    let mut unit = Unit::default();
                    let peek = &mut |_: i64, _: &mut [u8]| false;
                    translator.translate(&words, start, Ctx::TBI, &Hints::NONE, peek, &mut unit);
                }));
                if made.is_err() {
                    wrong += 1;
                    println!("page {page}, from the word {start}");
                }
            }
        }
    }
    assert_eq!(wrong, 0);
    Ok(())
}

/// With made-up registers and memory, by itself and disturbed, against what the instructions do one at a time.
#[test]
#[ignore = "needs a file of code"]
fn found_code_does_what_its_instructions_do() -> Result<(), Box<dyn Error>> {
    let (first, every) = (number("FOUND_FIRST", 0)?, number("FOUND_EVERY", 1)?);
    let seeds = range("FOUND_SEEDS").unwrap_or(Ok(0..1))?;
    let mut wrong = 0;
    for Page {
        number: page,
        words,
    } in pages()?
    {
        let words: Vec<u32> = words.into_iter().map(stand_in).collect();
        for features in [features(), Features::default()] {
            let plan = Plan::new(features);
            let mut tester = Tester::new(Translator::new(plan.clone()), plan)?;
            let starts = (first..words.len()).step_by(every);
            for (start, seed) in
                starts.flat_map(|start| seeds.clone().map(move |seed| (start, seed)))
            {
                let mut random = Random((seed + 1) << 32 | page << 16 | start as u64);
                let case = case(&words, start, &mut random);
                if let Some(what) = compare_program(&mut tester, &case) {
                    wrong += 1;
                    println!("page {page}, from the word {start}, seed {seed}: {what}");
                }
            }
        }
    }
    assert_eq!(wrong, 0);
    Ok(())
}
