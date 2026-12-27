//! Which branches of translated code are taken, which of them the CPU had not foretold at all, and which it guessed wrong, by
//! what they are in our code. It takes a large core of the 12th to 14th Core: it names each such branch exactly.

use std::collections::BTreeMap;
use std::path::Path;

use cache::{Cache, Origin};

use crate::count::{Branch, Branches, Counters};
use crate::host::translated;
use crate::hot::{Elsewhere, word_at};

/// What happened to a branch: the event, what else its counter is told, and at how many the CPU says which it was.
const EVENTS: [(&str, u64, u64, u64); 3] = [
    ("taken", 0x20c4, 0, 200_003),
    ("not foretold", 0x01c6, 0x17, 503),
    ("wrong", 0x20c5, 0, 503),
];

/// Runs the program `file` once for each of them, with what it writes in the file `to`, and prints a table.
pub(crate) fn show(
    file: &str,
    arguments: &[&str],
    environment: &[&str],
    to: &Path,
) -> Result<(), String> {
    let mut all: [BTreeMap<String, f64>; 3] = [const { BTreeMap::new() }; 3];
    let mut samples = [0; 3];
    let mut instructions = 0.0;
    for ((which, &(name, event, front_end, period)), kinds) in (0..).zip(&EVENTS).zip(&mut all) {
        let which: usize = which;
        let stream = Elsewhere::new(to).map_err(|error| format!("standard output: {error}"))?;
        let counters =
            Counters::of_children(&[0xc0]).map_err(|error| format!("instructions: {error}"))?;
        let branches = Branches::new(event, front_end, period)
            .map_err(|error| format!("branches {name}: {error}"))?;
        let (_, taken, _) = translated(file, arguments, environment, |cache| {
            let taken = branches.end();
            samples[which] = taken.len();
            for branch in &taken {
                *kinds.entry(kind(cache, *branch)).or_default() += period as f64;
            }
            taken.len()
        })?;
        drop(stream);
        let _: usize = taken;
        if let Some(&count) = counters.read().ok().as_ref().and_then(|all| all.first()) {
            instructions = count;
        }
    }
    let sums = all.each_ref().map(|kinds| kinds.values().sum::<f64>());
    println!(
        "for 1000 x86 instructions: {:.1} branches taken, {:.2} of them not foretold, {:.2} guessed wrong; {samples:?} samples",
        sums[0] * 1000.0 / instructions,
        sums[1] * 1000.0 / instructions,
        sums[2] * 1000.0 / instructions,
    );
    println!(
        "| kind | % of those taken | % of those not foretold | % of those guessed wrong | not foretold, of 100 taken | wrong, of 100 taken |"
    );
    println!("|---|--:|--:|--:|--:|--:|");
    let mut names: Vec<_> = all.iter().flat_map(BTreeMap::keys).collect();
    names.sort();
    names.dedup();
    let of = |which: usize, name: &String| all[which].get(name).copied().unwrap_or(0.0);
    names.sort_by(|a, b| of(0, b).total_cmp(&of(0, a)));
    for name in names {
        let each = [0, 1, 2].map(|which| of(which, name));
        let share = [0, 1, 2].map(|which| 100.0 * each[which] / sums[which]);
        if share.iter().any(|share| *share >= 0.5) {
            // Of some kinds no sample was taken at all.
            let of_taken = |what: f64| {
                if each[0] > 0.0 {
                    format!("{:.2}", 100.0 * what / each[0])
                } else {
                    "-".to_owned()
                }
            };
            println!(
                "| {name} | {:.1} | {:.1} | {:.1} | {} | {} |",
                share[0],
                share[1],
                share[2],
                of_taken(each[1]),
                of_taken(each[2]),
            );
        }
    }
    Ok(())
}

/// What a branch is in our code.
fn kind(cache: &Cache, branch: Branch) -> String {
    // SAFETY: the program has ended, and nobody else uses the cache.
    let front = |host| unsafe { cache.front(host) };
    // SAFETY: the same.
    let origin = |host| unsafe { cache.origin(host) };
    let (from, to) = (front(branch.from), front(branch.to));
    let arm = |origin: Option<Origin>| {
        let word = origin.and_then(|origin| origin.instruction.or_else(|| word_at(origin.pc)));
        word.map_or("?", of_arm)
    };
    let of_arm = arm(origin(branch.from));
    let how = opcode(branch.from);
    let Some(from) = from else {
        return format!(
            "a stub or the runtime: {how}{}",
            if to.is_some() { " into a unit" } else { "" }
        );
    };
    let Some(to) = to else {
        return format!("unit to a stub: {how} at {of_arm}");
    };
    let same = from == to;
    match how {
        "return" => "return".to_owned(),
        "jmp reg" if same => "jmp reg inside a unit".to_owned(),
        "jmp reg" => format!("lookup: jmp reg at {of_arm}"),
        _ if same && branch.to <= branch.from => format!("inside a unit, back: {how}"),
        _ if same => format!("inside a unit, on: {how} at {of_arm}"),
        _ => {
            let entry = if branch.to == to {
                "first entry"
            } else {
                "later entry"
            };
            format!("link to a {entry}: {how} at {of_arm}")
        }
    }
}

/// The branch at an address of ours.
fn opcode(at: u64) -> &'static str {
    let word = word_at(at).unwrap_or(0);
    let mut bytes = word.to_le_bytes();
    // Prefixes: of a tracked jump, of a size, and REX.
    while matches!(bytes[0], 0x3e | 0x66 | 0xf2 | 0xf3 | 0x40..=0x4f) {
        bytes.rotate_left(1);
        bytes[3] = 0;
    }
    match (bytes[0], bytes[1] >> 3 & 7) {
        (0xe9 | 0xeb, _) => "jmp",
        (0xe8, _) => "call",
        (0xc2 | 0xc3, _) => "return",
        (0xff, 4 | 5) => "jmp reg",
        (0xff, 2 | 3) => "call reg",
        // Also a comparison that is done as one with the jump behind it.
        _ => "jcc",
    }
}

fn of_arm(word: u32) -> &'static str {
    match word {
        w if w >> 26 == 0b00_0101 => "B",
        w if w >> 26 == 0b10_0101 => "BL",
        w if w >> 24 == 0x54 => "B.cond",
        w if w & 0x7e00_0000 == 0x3400_0000 => "CBZ",
        w if w & 0x7e00_0000 == 0x3600_0000 => "TBZ",
        w if w & 0xfe00_0000 == 0xd600_0000 => match w >> 21 & 7 {
            0 => "BR",
            1 => "BLR",
            2 => "RET",
            _ => "another",
        },
        w if w >> 25 & 0b101 == 0b100 => "a load or store",
        _ => "another",
    }
}
