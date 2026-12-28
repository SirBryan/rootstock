//! Records what this machine's ARM chip answers to the cases. For an ARM Mac.
//!
//! ```sh
//! cargo run --release -p a64-tests --bin record NUMBERS [GROUP...]
//! cargo run --release -p a64-tests --bin record show KIND NUMBER
//! ```
//!
//! NUMBERS is how many case numbers each encoding gets, and GROUP a file of
//! `crates/a64-tests/answers/`, such as `integer`, `blocks` or `halves`, or `forms` for the four of those:
//! all of them, if none is named. It is an ordinary process: no privileges, a few minutes of one core. It prints
//! the encodings without a recording, and why.
//!
//! The second form records nothing. It prints what each instruction of a block does, such as `Memory 7`,
//! or what the chip makes of a form, such as `ADD_64_addsub_imm 7`.
//!
//! It holds the decoder to the chip as well, and writes nothing where one goes against the other.
//! Every case runs three times. The second run must answer as the first. The third has other values
//! in all that the instruction does not read, as the decoder says it, and must still write the same;
//! so `uses` forgets nothing, and `defs` names nothing that is not written. And 100,000 words the
//! decoder calls undefined must be so. A block must end as its instructions do one at a time.

use std::error::Error;
use std::process::ExitCode;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn main() -> Result<ExitCode, Box<dyn Error>> {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::{env, fs};

    use a64::{Inst, decode};
    use a64_tests::answers::{Encoding, Group, Writer, cases, run};
    use a64_tests::case::untestable;
    use a64_tests::chip::Chip;
    use a64_tests::random::Random;
    use a64_tests::table::Table;
    use a64_tests::{Machine, Outcome};

    let mut arguments = env::args().skip(1);
    if env::args().nth(1).as_deref() == Some("show") {
        let named = (env::args().nth(2), env::args().nth(3));
        let (Some(kind), Some(number)) = named else {
            return Err("record show KIND NUMBER".into());
        };
        println!("{}", show(&kind, number.parse()?)?);
        return Ok(ExitCode::SUCCESS);
    }
    let numbers: u32 = arguments
        .next()
        .ok_or("record NUMBERS [GROUP...]")?
        .parse()?;
    let named: Vec<String> = arguments.collect();
    if let Some(name) = named.iter().find(|name| {
        !["blocks", "forms", "halves"].contains(&name.as_str())
            && Group::ALL.iter().all(|g| g.name() != **name)
    }) {
        return Err(format!("there is no group {name}").into());
    }
    let table = Table::new();
    let mut chip = Chip::new()?;
    let mut without: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut wrong = 0;
    for group in Group::ALL {
        if !named.is_empty() && !named.iter().any(|name| name == group.name()) {
            continue;
        }
        let mut writer = Writer::default();
        let (mut encodings, mut count) = (0, 0);
        let leaves = table
            .leaves
            .iter()
            .filter(|leaf| leaf.decoded() && Group::of(leaf) == group);
        for leaf in leaves {
            let mut random = Random(0);
            let sample = (0..1000).map(|_| random.word() & !(leaf.mask | leaf.loose) | leaf.value);
            let sample = sample
                .map(decode)
                .find(|inst| !matches!(inst, Inst::Undefined(_)));
            let (cases, hash) = cases(leaf, numbers);
            if cases.is_empty() {
                let why = sample.map_or(Some("undefined"), |inst| untestable(&inst));
                without
                    .entry(why.unwrap_or("no case").into())
                    .or_default()
                    .push(leaf.name);
                continue;
            }
            let mut answers = Vec::new();
            let mut complaint = None;
            for case in &cases {
                let answer = run(&mut chip, case);
                if complaint.is_none() {
                    let what = against(&mut chip as &mut dyn Machine, case, &answer);
                    let word = case.words[0];
                    complaint = what.map(|what| format!("{word:08x} {}: {what}", decode(word)));
                }
                answers.push(answer);
            }
            let undefined = answers
                .iter()
                .filter(|a| a.outcome == Outcome::Undefined)
                .count();
            if undefined == answers.len() {
                let need = sample.map(|inst| inst.need());
                let why = format!("undefined on this chip: {need:?}");
                without.entry(why).or_default().push(leaf.name);
                continue;
            }
            if undefined > 0 {
                let which = cases
                    .iter()
                    .zip(&answers)
                    .find(|(_, a)| a.outcome == Outcome::Undefined);
                let word = which.map_or(0, |(case, _)| case.words[0]);
                complaint.get_or_insert(format!("{undefined} undefined, as {word:08x}"));
            }
            if let Some(complaint) = complaint {
                wrong += 1;
                println!("WRONG {}: {complaint}", leaf.name);
            }
            encodings += 1;
            count += cases.len();
            let name = leaf.name.into();
            writer.add(
                &Encoding {
                    name,
                    numbers,
                    hash,
                    answers,
                },
                &cases,
            );
        }
        let (name, bytes) = (group.name(), writer.finish());
        println!(
            "{name}: {encodings} encodings, {count} cases, {} bytes",
            bytes.len()
        );
        if wrong == 0 {
            let file = format!("{}/answers/{name}.bin", env!("CARGO_MANIFEST_DIR"));
            fs::write(Path::new(&file), bytes).map_err(|e| format!("writing {file}: {e}"))?;
        }
    }
    if (named.is_empty() || named.iter().any(|name| name == "blocks"))
        && let Some(complaint) = blocks(&mut chip)?
    {
        wrong += 1;
        println!("WRONG {complaint}");
    }
    if named.is_empty() || named.iter().any(|name| name == "forms") {
        wrong += forms(&mut chip, &table)?;
    }
    if named.is_empty() || named.iter().any(|name| name == "halves") {
        wrong += halves(&mut chip)?;
    }
    if let Some(complaint) = reserved(&mut chip, &table) {
        wrong += 1;
        println!("WRONG {complaint}");
    }
    for (why, names) in &without {
        println!("without a recording, {why}: {}", names.join(" "));
    }
    Ok(if wrong == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// What each instruction of a block does.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn show(kind: &str, number: u32) -> Result<String, Box<dyn Error>> {
    use a64_tests::answers::run;
    use a64_tests::block::{Kind, Maker, trace};
    use a64_tests::chip::Chip;
    use a64_tests::forms::{form, tell};
    use a64_tests::table::Table;

    let table = Box::leak(Box::new(Table::new()));
    if let Some(leaf) = table.leaves.iter().find(|leaf| leaf.name == kind) {
        let case = form(leaf, number).ok_or("it is not compared")?;
        return Ok(tell(&case, &run(&mut Chip::new()?, &case)));
    }
    let kind = Kind::ALL.into_iter().find(|k| format!("{k:?}") == kind);
    let kind = kind.ok_or("there is no such kind or encoding")?;
    let block = Maker::new(table).block(kind, number);
    let trace = trace(&mut Chip::new()?, &block, true);
    Ok(trace.map_or("it is not compared".into(), |trace| trace.tell()))
}

/// Records the forms, and tells how many encodings have one that goes against the decoder.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn forms(
    chip: &mut dyn a64_tests::Machine,
    table: &a64_tests::table::Table,
) -> Result<u32, Box<dyn Error>> {
    use std::fs;

    use a64_tests::Outcome;
    use a64_tests::answers::{Group, run};
    use a64_tests::forms::{digest, encodings, file, form, forms, tell};

    let mut wrong = 0;
    for group in Group::ALL {
        let mut all = Vec::new();
        for leaf in encodings(table, group) {
            let mut complaint = None;
            let answers = (0..forms(leaf)).map(|number| {
                let Some(case) = form(leaf, number) else {
                    return 0;
                };
                let answer = run(chip, &case);
                if complaint.is_none() {
                    let undefined = answer.outcome == Outcome::Undefined;
                    let what = undefined.then(|| "undefined on the chip".into());
                    let what = what.or_else(|| against(chip, &case, &answer));
                    complaint =
                        what.map(|what| format!("{number}: {what}\n{}", tell(&case, &answer)));
                }
                digest(&answer)
            });
            let answers: Vec<u8> = answers.collect();
            if let Some(complaint) = complaint {
                wrong += 1;
                println!("WRONG {} {complaint}", leaf.name);
            }
            all.push((leaf, answers));
        }
        let (name, bytes) = (group.name(), file(&all));
        let count = all.iter().flat_map(|(_, answers)| answers);
        let count = count.filter(|answer| **answer != 0).count();
        println!(
            "{name}: {} encodings, {count} forms, {} bytes",
            all.len(),
            bytes.len()
        );
        let path = format!("{}/answers/forms-{name}.bin", env!("CARGO_MANIFEST_DIR"));
        fs::write(&path, bytes).map_err(|e| format!("writing {path}: {e}"))?;
    }
    Ok(wrong)
}

/// Records the sums of halves, and tells how many go against the model of them.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn halves(chip: &mut dyn a64_tests::Machine) -> Result<u32, Box<dyn Error>> {
    use std::fs;

    use a64_tests::halves::{Case, RECORDED, digest, file};
    use a64_tests::{Outcome, WINDOW_AT, WINDOW_BYTES, Window};

    let mut memory = Box::new([0; WINDOW_BYTES]);
    let mut run = |case: &Case| {
        let mut state = case.state;
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut memory,
        };
        (chip.run(&[case.word], &mut state, &mut window), state)
    };
    let (mut wrong, mut answers) = (0, Vec::new());
    for number in 0..RECORDED {
        let case = Case::new(number);
        let (outcome, state) = run(&case);
        if (outcome, state) != (Outcome::Done, case.answer()) || run(&case) != (outcome, state) {
            wrong += 1;
            if wrong <= 20 {
                println!("WRONG {number}, {outcome:x?}: {}", case.tell(&state));
            }
        }
        answers.push(digest(&case, &state));
    }
    println!("halves: {RECORDED} cases, {wrong} against the model");
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/answers/halves.bin");
    fs::write(path, file(&answers)).map_err(|e| format!("writing {path}: {e}"))?;
    Ok(wrong)
}

/// Records the blocks, or says what goes against what a block should be.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn blocks(chip: &mut dyn a64_tests::Machine) -> Result<Option<String>, Box<dyn Error>> {
    use std::fs;

    use a64::decode;
    use a64_tests::block::{Kind, Maker, file, settled, trace};
    use a64_tests::table::Table;
    use a64_tests::{Outcome, WINDOW_AT, Window};

    let maker = Maker::new(Box::leak(Box::new(Table::new())));
    let mut all = Kind::ALL.map(|_| Vec::new());
    for (kind, answers) in Kind::ALL.into_iter().zip(&mut all) {
        let (mut words, mut length, mut without, mut faults) = (0, 0, 0, 0);
        for number in 0..kind.blocks() {
            let block = maker.block(kind, number);
            let Some(trace) = trace(chip, &block, false) else {
                without += 1;
                answers.push(0);
                continue;
            };
            let listing = || {
                let words = block.words.iter();
                let lines = words.map(|&word| format!("\n{word:08x} {}", decode(word)));
                lines.collect::<String>()
            };
            if !matches!(trace.outcome, Outcome::Done | Outcome::Fault { .. }) {
                let (outcome, pc) = (trace.outcome, trace.state.pc);
                let text = format!("{kind:?} {number}: {outcome:x?} at {pc:#x}{}", listing());
                return Ok(Some(text));
            }
            let (mut state, mut memory) = (block.state, block.memory.clone());
            let mut window = Window {
                at: WINDOW_AT,
                bytes: &mut memory,
            };
            let outcome = chip.run(&block.words, &mut state, &mut window);
            // What a load that faults left in its registers is undone for the first instruction only.
            let last = (state.pc - block.state.pc) as usize / 4;
            if let (Outcome::Fault { .. }, Some(&word)) = (outcome, block.words.get(last)) {
                for n in (0..32).filter(|&n| decode(word).defs().v >> n & 1 != 0) {
                    state.v[n] = trace.state.v[n];
                }
            }
            let same = (outcome, &state) == (trace.outcome, &trace.state)
                && settled(outcome, &memory) == settled(outcome, &trace.memory);
            if !same {
                return Ok(Some(format!(
                    "{kind:?} {number} ends otherwise than its instructions: {outcome:x?} \
                     {state:x?} {:x?} {:x?}{}",
                    trace.outcome,
                    trace.state,
                    listing()
                )));
            }
            words += block.words.len();
            length += trace.length;
            faults += u32::from(outcome != Outcome::Done);
            answers.push(trace.hash.max(1));
        }
        let count = kind.blocks();
        println!(
            "{kind:?}: {count} blocks, {words} words, {length} instructions run, {faults} fault, \
             {without} not compared"
        );
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/answers/blocks.bin");
    fs::write(path, file(&maker, &all)).map_err(|e| format!("writing {path}: {e}"))?;
    Ok(None)
}

/// A word the decoder calls undefined, and the chip does not. Half of those tried are one bit from
/// an encoding, where the reserved values are.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn reserved(chip: &mut dyn a64_tests::Machine, table: &a64_tests::table::Table) -> Option<String> {
    use a64::{Inst, decode};
    use a64_tests::random::Random;
    use a64_tests::{CODE_AT, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};

    const WORDS: usize = 100_000;
    let mut random = Random(0);
    let mut memory = Box::new([0; WINDOW_BYTES]);
    let words = std::iter::from_fn(|| {
        let leaf = &table.leaves[random.below(table.leaves.len() as u64) as usize];
        let near = random.word() & !(leaf.mask | leaf.loose) | leaf.value;
        let near = near ^ 1 << random.below(32);
        Some(if random.below(2) == 0 {
            near
        } else {
            random.word()
        })
    });
    // Of the group with bits 28 to 25 zero, some are Apple's own.
    let words = words.filter(|word| word >> 25 & 15 != 0);
    let mut words = words.filter(|&word| matches!(decode(word), Inst::Undefined(_)));
    words.by_ref().take(WORDS).find_map(|word| {
        let mut state = State {
            x: [WINDOW_AT + WINDOW_BYTES as u64 / 2; 31],
            sp: WINDOW_AT + WINDOW_BYTES as u64 / 2,
            pc: CODE_AT,
            nzcv: 0,
            v: [0; 32],
            fpcr: 0,
            fpsr: 0,
        };
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut memory,
        };
        let outcome = chip.run(&[word], &mut state, &mut window);
        let what = || format!("{word:08x} is undefined, and the chip says {outcome:x?}");
        (outcome != Outcome::Undefined).then(what)
    })
}

/// What in a chip's answer goes against the decoder, or against the same case run again.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn against(
    chip: &mut dyn a64_tests::Machine,
    case: &a64_tests::case::Case,
    answer: &a64_tests::answers::Answer,
) -> Option<String> {
    use a64::{Mask, decode};
    use a64_tests::Outcome;
    use a64_tests::answers::run;
    use a64_tests::random::Random;

    let again = run(chip, case);
    if again != *answer {
        return Some(format!("{answer:x?} and then {again:x?}"));
    }
    let insts = || case.words.iter().map(|&word| decode(word));
    let all = |mask: fn(&a64::Inst) -> Mask| insts().fold(Mask::default(), |a, i| a | mask(&i));
    let (uses, mut defs) = (all(a64::Inst::uses), all(a64::Inst::defs));
    if answer.outcome != Outcome::Done {
        defs = Mask::default();
    }

    let mut other = case.clone();
    let mut random = Random(case.hash());
    // The system clears x18 when it likes, and code needs SP for nothing but what names it.
    for n in (0..31).filter(|&n| n != 18 && uses.x >> n & 1 == 0) {
        other.state.x[n] = random.bits();
    }
    for n in (0..32).filter(|&n| uses.v >> n & 1 == 0) {
        other.state.v[n] = u128::from(random.bits()) << 64 | u128::from(random.bits());
    }
    other.state.nzcv ^= (u32::from(!uses.nzcv) & 15) << 28;
    if uses.x >> 31 == 0 {
        other.state.sp ^= 0x100;
    }
    let result = run(chip, &other);
    if (result.outcome, &result.stored) != (answer.outcome, &answer.stored) {
        return Some(format!(
            "depends on what {uses:x?} leaves out: {answer:x?}, {result:x?}"
        ));
    }

    // Each register holds what the instruction wrote, in both runs, or what it held before.
    let (one, two) = (&answer.state, &result.state);
    let (from, other) = (&case.state, &other.state);
    let fits = |written: bool, now: [u128; 2], before: [u128; 2]| {
        if written {
            now[0] == now[1]
        } else {
            now == before
        }
    };
    let x = (0..32).find(|&n| {
        let value = |s: &a64_tests::State| u128::from(s.x.get(n).copied().unwrap_or(s.sp));
        !fits(
            defs.x >> n & 1 != 0,
            [one, two].map(value),
            [from, other].map(value),
        )
    });
    let v = (0..32).find(|&n| {
        !fits(
            defs.v >> n & 1 != 0,
            [one.v[n], two.v[n]],
            [from.v[n], other.v[n]],
        )
    });
    let flag = (0..4).find(|&n| {
        let value = |s: &a64_tests::State| u128::from(s.nzcv >> (28 + n) & 1);
        !fits(
            defs.nzcv >> n & 1 != 0,
            [one, two].map(value),
            [from, other].map(value),
        )
    });
    if (x, v, flag) != (None, None, None) {
        return Some(format!(
            "x{x:?} v{v:?} flag {flag:?} go against uses {uses:x?}, defs {defs:x?}: \
             {one:x?}, {two:x?}"
        ));
    }

    // Memory changes only by what the decoder calls a store, and by no more bytes.
    let access = insts().filter_map(|inst| inst.access());
    let bytes: usize = access
        .clone()
        .filter(|a| a.store)
        .map(|a| usize::from(a.bytes))
        .sum();
    let ends = (answer.stored.first(), answer.stored.last());
    if let (Some((first, _)), Some((last, end))) = ends
        && usize::from(last - first) + end.len() > bytes
    {
        return Some(format!(
            "stores {:x?}, more than {bytes} bytes",
            answer.stored
        ));
    }
    match answer.outcome {
        Outcome::Fault { write, .. }
            if !access.clone().any(|a| if write { a.store } else { a.load }) =>
        {
            Some(format!("faults, write {write}, against its access"))
        }
        _ => None,
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn main() -> Result<ExitCode, Box<dyn Error>> {
    Err("this records on an ARM Mac only".into())
}
