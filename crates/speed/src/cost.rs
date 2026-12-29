//! Which kinds of ARM instructions cost most: how many the CPU does for each, over all the programs.
//!
//! The translator is built to count here. In front of each ARM instruction's code is some that adds one
//! to a number, which has a row of its own in the side table, and the same comes before what is off the
//! main way. So all that lies between two of them has run as often as the first one says.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs, process, ptr};

use a64::decode;
use unit::Row;

use crate::host::{Made, translated};
use crate::hot::Elsewhere;

/// Kinds that are shown.
const SHOWN: usize = 60;
/// NOPs between the units for the disassembler, which may take a constant for the start of something.
const GAP: usize = 16;
const NOP: u8 = 0x90;

/// What the instructions of one kind had of a program, or of all, as parts of all that the CPU did there.
#[derive(Clone, Copy, Default)]
struct Cost {
    /// How many of them ran.
    runs: f64,
    /// What the CPU did for them.
    done: f64,
}

/// The table over these programs, each with the same weight. `arguments` and a name have this program say
/// what [`of`] prints.
pub(crate) fn compare<'a>(
    arguments: &[&str],
    names: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    let this = env::current_exe().map_err(|error| error.to_string())?;
    let mut all: BTreeMap<String, Cost> = BTreeMap::new();
    println!("program    x86 for one ARM");
    for name in names {
        // A process of its own, as each run is.
        let output = Command::new(&this)
            .args(arguments)
            .arg(name)
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            return Err(format!("{name}: {}", error.trim()));
        }
        let mut sum = Cost::default();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut parts = line.splitn(3, '\t');
            let mut number = || parts.next()?.parse::<f64>().ok();
            if let (Some(runs), Some(done), Some(kind)) = (number(), number(), parts.next()) {
                for cost in [all.entry(kind.to_owned()).or_default(), &mut sum] {
                    cost.runs += runs;
                    cost.done += done;
                }
            }
        }
        println!("{name:<10} {:15.2}", sum.done / sum.runs);
    }
    let sum = |part: fn(&Cost) -> f64| all.values().map(part).sum::<f64>();
    let (runs, done) = (sum(|cost| cost.runs), sum(|cost| cost.done));
    println!("all        {:15.2}\n", done / runs);
    println!("over: those beyond one for each, as a part of all\n");
    println!("   over      run  x86 for one");
    let mut kinds: Vec<_> = all.iter().collect();
    kinds.sort_by(|(_, a), (_, b)| (b.done - b.runs).total_cmp(&(a.done - a.runs)));
    for (kind, cost) in kinds.iter().take(SHOWN) {
        println!(
            "{:5.2} % {:6.2} % {:10.2}   {kind}",
            100.0 * (cost.done - cost.runs) / done,
            100.0 * cost.runs / runs,
            cost.done / cost.runs,
        );
    }
    Ok(())
}

/// Prints one program's lines for [`compare`], without what the program writes.
pub(crate) fn of(file: &str, arguments: &[&str], environment: &[&str]) -> Result<(), String> {
    let elsewhere = Elsewhere::new(Path::new("/dev/null"));
    let elsewhere = elsewhere.map_err(|error| format!("standard output: {error}"))?;
    let (_, (), units) = translated(file, arguments, environment, |_| ())?;
    drop(elsewhere);
    if units.is_empty() {
        return Err("this was built without the feature `count`".to_owned());
    }
    let mut code = Vec::new();
    let mut starts = Vec::new();
    for unit in &units {
        starts.push(code.len());
        code.extend_from_slice(&unit.code);
        code.resize(code.len() + GAP, NOP);
    }
    let listing = disassembled(&code)?;
    let mut kinds: BTreeMap<String, Cost> = BTreeMap::new();
    let mut all = 0.0;
    for (unit, start) in units.iter().zip(starts) {
        let mut counters = unit.rows.iter().enumerate().filter(|(_, row)| row.len == 0);
        let mut next = counters.next();
        while let Some((at, counter)) = next {
            next = counters.next();
            let end = next.map_or(unit.rows.len(), |(end, _)| end);
            let rows = &unit.rows[at + 1..end];
            let (Some(first), Some((ran, is_one))) = (rows.first(), count(unit, counter)) else {
                continue;
            };
            let from = start + first.host as usize;
            let to = unit.rows.get(end).map(|row| row.host as usize);
            let to = start + to.unwrap_or(unit.code.len());
            let words = words(counter.word, rows);
            let length = words.len();
            let done = ran as f64 * instructions(&listing, from, to) as f64;
            let cost = kinds.entry(kind(unit.words.get(words))).or_default();
            cost.done += done;
            cost.runs += if is_one {
                ran as f64 * length as f64
            } else {
                0.0
            };
            all += done;
        }
    }
    for (kind, Cost { runs, done }) in kinds {
        println!("{}\t{}\t{kind}", runs / all, done / all);
    }
    Ok(())
}

/// Which words a counter stands for that is in front of these rows and is of this word: those done as one.
///
/// The flags may be saved before the instruction in a row of their own, and behind it the registers may go where the next
/// one has them, in a row of that one.
fn words(word: u32, rows: &[Row]) -> Range<usize> {
    let its = rows.iter().filter(|row| row.word == word);
    let len = its.map(|row| usize::from(row.len)).max().unwrap_or(1);
    word as usize..word as usize + len
}

/// How often what follows a counter ran, and whether that is an ARM instruction's code from its start.
fn count(unit: &Made, counter: &Row) -> Option<(u64, bool)> {
    let code = unit.code.get(counter.host as usize..)?;
    // `movabs`, into `rax` or `rdx`.
    let (opcode, rest) = code.split_first_chunk()?;
    let place = u64::from_le_bytes(*rest.first_chunk()?);
    let is_one = match opcode {
        [0x48, 0xb8] => true,
        [0x48, 0xba] => false,
        _ => return None,
    };
    let place = ptr::with_exposed_provenance::<AtomicU64>(place as usize);
    // SAFETY: the translator made this number and never gives it back; code is written by it alone.
    let number = unsafe { &*place };
    Some((number.load(Ordering::Relaxed), is_one))
}

/// An x86-64 instruction of the listing.
struct Line {
    at: usize,
    /// What follows it is only reached by a jump.
    ends: bool,
    /// Where it jumps to, if it says so itself.
    to: Option<usize>,
}

/// The instructions from one place in the code up to another that the first one leads to.
///
/// Behind a unit's last instruction are constants, and behind a jump may be the rare ways of those before, which come back by one.
fn instructions(listing: &[Line], from: usize, to: usize) -> usize {
    let place = |at: usize| listing.partition_point(|line| line.at < at);
    let (first, end) = (place(from), place(to));
    let mut is_reached = vec![false; end.saturating_sub(first)];
    let mut ways = vec![first];
    while let Some(mut at) = ways.pop() {
        while (first..end).contains(&at) && !is_reached[at - first] {
            is_reached[at - first] = true;
            let line = &listing[at];
            at += 1;
            // An exit has no target yet, and so goes to what is behind it.
            let next = listing.get(at).map(|line| line.at);
            let inside = |&to: &usize| to >= from && Some(to) != next;
            ways.extend(line.to.filter(inside).map(place));
            if line.ends {
                break;
            }
        }
    }
    is_reached.iter().filter(|&&is_reached| is_reached).count()
}

fn disassembled(code: &[u8]) -> Result<Vec<Line>, String> {
    let path = env::temp_dir().join(format!("speed-{}", process::id()));
    fs::write(&path, code).map_err(|error| format!("{}: {error}", path.display()))?;
    let output = Command::new("objdump")
        .args([
            "-D",
            "-z",
            "-b",
            "binary",
            "-m",
            "i386:x86-64",
            "-M",
            "intel",
        ])
        .arg("--no-show-raw-insn")
        .arg(&path)
        .output();
    let _ = fs::remove_file(&path);
    let output = output.map_err(|error| format!("objdump: {error}"))?;
    let lines = String::from_utf8_lossy(&output.stdout);
    Ok(lines.lines().filter_map(line).collect())
}

/// A line of what `objdump` says. Prefixes that only make an instruction longer stand before its name.
fn line(line: &str) -> Option<Line> {
    let (at, text) = line.split_once(':')?;
    let at = usize::from_str_radix(at.trim(), 16).ok()?;
    let mut words = text.split_whitespace().filter(|&word| word != "cs");
    let name = words.next()?;
    let to = words.next().and_then(|to| to.strip_prefix("0x"));
    let to = to.filter(|_| name.starts_with('j'));
    Some(Line {
        at,
        ends: matches!(name, "jmp" | "ret"),
        to: to.and_then(|to| usize::from_str_radix(to, 16).ok()),
    })
}

/// The instructions, which are done as one, without the numbers of registers and without constants.
fn kind(words: Option<&[u32]>) -> String {
    let texts = words.unwrap_or_default().iter();
    let kinds: Vec<_> = texts
        .map(|&word| shape(&decode(word).to_string()))
        .collect();
    kinds.join(" + ")
}

fn shape(text: &str) -> String {
    let mut shape = String::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let is_part = |letter: char| letter.is_ascii_alphanumeric();
        let length = if first == '#' {
            1 + rest[1..]
                .find(|c| c != '-' && !is_part(c))
                .unwrap_or(rest.len() - 1)
        } else {
            rest.find(|c| !is_part(c))
                .unwrap_or(rest.len())
                .max(first.len_utf8())
        };
        let numbered = length > 1 && rest[1..length].bytes().all(|byte| byte.is_ascii_digit());
        match first {
            '#' => shape.push_str("#n"),
            'b' | 'd' | 'h' | 'q' | 's' | 'v' | 'w' | 'x' if numbered => shape.push(first),
            _ => shape.push_str(&rest[..length]),
        }
        rest = &rest[length..];
    }
    shape
}

#[cfg(test)]
mod tests {
    use unit::{FlagsAt, MapId, Row};

    use super::{instructions, line, shape, words};

    #[test]
    fn what_goes_to_the_next_instructions_place_is_no_instruction_of_its_own() {
        let row = |word, len| Row {
            host: 0,
            word,
            len,
            flags: FlagsAt::Saved,
            map: MapId::PLAN,
            commit: 0,
            enter: false,
        };
        assert_eq!(words(3, &[row(3, 1), row(3, 2), row(5, 1)]), 3..5);
        assert_eq!(words(3, &[row(3, 1), row(4, 1)]), 3..4);
    }

    #[test]
    fn only_what_an_instruction_leads_to_is_its_own() {
        let listing = "
             0:	test   eax,eax
             2:	je     0xb
             4:	inc    ecx
             6:	cs cs jmp 0x40
             b:	dec    ecx
             d:	jmp    0x12
            12:	movabs rax,0x0
            1c:	jmp    0x4
            1e:	(bad)
        ";
        let listing: Vec<_> = listing.lines().filter_map(line).collect();
        assert_eq!(
            instructions(&listing, 0, 0x20),
            6,
            "a way that comes back, and no exit's"
        );
        assert_eq!(
            instructions(&listing, 4, 0x20),
            2,
            "a jump with prefixes ends it"
        );
        assert_eq!(
            instructions(&listing, 0x12, 0x20),
            2,
            "a way back to before it"
        );
    }

    #[test]
    fn a_kind_has_neither_numbers_of_registers_nor_constants() {
        for (text, kind) in [
            ("add x1, x20, x3, lsl #4", "add x, x, x, lsl #n"),
            ("ldp x29, x30, [sp], #32", "ldp x, x, [sp], #n"),
            ("fmla v0.4s, v1.4s, v2.s[3]", "fmla v.4s, v.4s, v.s[3]"),
            ("ldur w0, [x1, #-0x10]", "ldur w, [x, #n]"),
            ("csel wzr, w1, w2, hs", "csel wzr, w, w, hs"),
            ("ret", "ret"),
        ] {
            assert_eq!(shape(text), kind);
        }
    }
}
