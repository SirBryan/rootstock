//! Compares the decoder with LLVM's disassembler, on every 32-bit word outside SVE and SME.
//!
//! ```sh
//! cargo run --release -p a64-tests --bin against-llvm            # all of them
//! cargo run --release -p a64-tests --bin against-llvm 0xd5000000 0xd5ffffff
//! ```
//!
//! It needs LLVM with its headers (`llvm-config` on the path) and a C++ compiler, builds
//! `llvm/llvm-words.cpp` and runs one copy of it on each core. All words take a few minutes on 16
//! cores. Run it after a change to the decoder or to how an instruction is printed.
//!
//! Both sides print an instruction, and the texts must be equal once what [`a64::Inst`] rightly
//! does not tell apart is taken out of LLVM's ([`canonical`]). A word only LLVM knows passes where
//! Arm's own table gives it to an extension the decoder leaves out, or to nobody ([`excuse`]).

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, thread};

use a64::{Inst, LogicOp, MovOp, Reg, decode};
use a64_tests::table::{Leaf, Table};

/// Words are handed out in pieces of this many.
const CHUNK: u64 = 1 << 22;

/// How often a kind of difference was met, and its first example.
type Differences = BTreeMap<(Kind, String), (u64, String)>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    /// Both know the word, as different instructions.
    Text,
    /// Only LLVM knows it, as [`excuse`] allows.
    Excused,
    /// Only LLVM knows it.
    OnlyLlvm,
    /// Only the decoder knows it.
    OnlyUs,
}

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let mut range = env::args()
        .skip(1)
        .map(|a| u64::from_str_radix(a.trim_start_matches("0x"), 16));
    let first = range.next().transpose()?.unwrap_or(0);
    let last = range.next().transpose()?.unwrap_or(0xffff_ffff);

    let tool = build()?;
    let table = Table::new();
    let next = AtomicU64::new(first);
    let workers = thread::available_parallelism()?.get();
    let results: Vec<Result<(Differences, u64), String>> = thread::scope(|scope| {
        let workers: Vec<_> = (0..workers)
            .map(|_| scope.spawn(|| work(&tool, &table, &next, last)))
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap_or(Err("a worker panicked".into())))
            .collect()
    });
    let (mut all, mut same) = (Differences::new(), 0);
    for result in results {
        let (differences, equal) = result?;
        same += equal;
        for (key, (count, example)) in differences {
            all.entry(key).or_insert((0, example)).0 += count;
        }
    }
    let (mut excused, mut unknown) = (0, 0);
    for ((kind, name), (count, example)) in &all {
        if *kind == Kind::Excused {
            excused += count;
        } else {
            unknown += 1;
            println!("DIFFERS {kind:?} {name} {count}: {example}");
        }
    }
    println!("{same} words alike, {excused} of extensions left out, {unknown} kinds of difference");
    Ok(if unknown == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Compiles `llvm-words.cpp` into the target directory this program was built in.
fn build() -> Result<PathBuf, Box<dyn Error>> {
    let config = |flags: &[&str]| -> Result<Vec<String>, Box<dyn Error>> {
        let config = env::var("LLVM_CONFIG").unwrap_or("llvm-config".into());
        let output = Command::new(config).args(flags).output()?;
        Ok(String::from_utf8(output.stdout)?
            .split_whitespace()
            .map(str::to_owned)
            .collect())
    };
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("llvm/llvm-words.cpp");
    let tool = env::current_exe()?.with_file_name("llvm-words");
    let libraries = config(&["--libdir"])?.join("");
    let status = Command::new(env::var("CXX").unwrap_or("c++".into()))
        .arg("-O2")
        .args(config(&["--cxxflags"])?)
        .arg("-std=c++20")
        .arg(source)
        .args(config(&["--ldflags", "--libs"])?)
        .arg(format!("-Wl,-rpath,{libraries}"))
        .arg("-o")
        .arg(&tool)
        .status()?;
    if status.success() {
        Ok(tool)
    } else {
        Err("llvm-words did not compile".into())
    }
}

fn work(
    tool: &Path,
    table: &Table,
    next: &AtomicU64,
    last: u64,
) -> Result<(Differences, u64), String> {
    let (mut differences, mut same) = (Differences::new(), 0);
    loop {
        let start = next.fetch_add(CHUNK, Ordering::Relaxed);
        if start > last {
            return Ok((differences, same));
        }
        let end = last.min(start + CHUNK - 1);
        // SVE has bits 28 to 25 at 0010; a chunk is a whole number of such blocks or inside one.
        if CHUNK <= 1 << 25 && start >> 25 & 15 == 0b0010 {
            continue;
        }
        compare(tool, table, start, end, &mut differences, &mut same)
            .map_err(|e| format!("words {start:#x} to {end:#x}: {e}"))?;
    }
}

fn compare(
    tool: &Path,
    table: &Table,
    start: u64,
    end: u64,
    differences: &mut Differences,
    same: &mut u64,
) -> Result<(), Box<dyn Error>> {
    let mut child = Command::new(tool)
        .args([start.to_string(), end.to_string()])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut lines = BufReader::with_capacity(1 << 18, child.stdout.take().ok_or("no output")?);
    let (mut line, mut ours, mut theirs) = (String::new(), String::new(), String::new());
    for word in start..=end {
        line.clear();
        if lines.read_line(&mut line)? == 0 {
            return Err("llvm-words ended early".into());
        }
        let word = u32::try_from(word)?;
        let text = line.trim_end().trim_start_matches('?').trim_start();
        let inst = decode(word);
        let (kind, name) = match inst {
            Inst::Sve(_) | Inst::Sme(_) | Inst::Amx(_) => continue,
            Inst::Undefined(_) if text.is_empty() || text.starts_with("udf") => {
                *same += 1;
                continue;
            }
            Inst::Undefined(_) => (Kind::OnlyLlvm, text),
            _ if text.is_empty() => (Kind::OnlyUs, ""),
            _ => (Kind::Text, text),
        };
        ours.clear();
        print(&mut ours, inst, text)?;
        let name = if kind == Kind::OnlyUs { &ours } else { name };
        if kind == Kind::Text {
            canonical(text, &mut theirs);
            if ours == theirs || other_register(&ours, &theirs) {
                *same += 1;
                continue;
            }
        }
        let name = name
            .split([' ', '\t'])
            .next()
            .unwrap_or_default()
            .to_owned();
        let kind = if kind == Kind::OnlyLlvm && excuse(table.find(word), &name, text) {
            Kind::Excused
        } else {
            kind
        };
        let example = || (0, format!("{word:08x} ours `{ours}`, LLVM `{text}`"));
        differences.entry((kind, name)).or_insert_with(example).0 += 1;
    }
    child.wait()?;
    Ok(())
}

/// Whether LLVM alone may know a word: Arm's table gives it to extensions the decoder leaves out, or
/// it is a move to or from a register with op0 0 or 1. LLVM prints any of those by number, where
/// Arm's table has no such registers. PM is a field of PSTATE no CPU here has.
fn excuse(leaf: Option<&Leaf>, name: &str, text: &str) -> bool {
    let is_move = matches!(name, "msr" | "mrs" | "msrr" | "mrrs");
    // LLVM does not look at the bits that tell these from no instruction.
    let is_unprivileged_cas = name.starts_with("cas") && name.ends_with('t');
    leaf.map_or(is_unprivileged_cas, |leaf| !leaf.decoded())
        || is_move && (text.contains("S0_") || text.contains("S1_") || text.contains("\tPM,"))
}

/// Whether the two differ in the name of a system register alone. Arm's table has dropped or changed
/// some names of trace registers, and each side has names for registers the other gives by number:
/// LLVM for those of the R profile and of ThumbEE. The number is the word's own, so it can't be wrong.
fn other_register(ours: &str, theirs: &str) -> bool {
    let is_same = |(ours, theirs): (&str, &str)| {
        let numbered = |name: &str| name.starts_with("s2_") || name.starts_with("s3_");
        ours == theirs
            || numbered(ours)
            || numbered(theirs)
            || ours.starts_with("trc") && theirs.starts_with("trc")
    };
    let words = |text: &str| text.split([' ', ',']).count();
    let pairs = ours.split([' ', ',']).zip(theirs.split([' ', ',']));
    words(ours) == words(theirs) && pairs.into_iter().all(is_same)
}

/// Prints an instruction as LLVM does, whose text is `theirs`: SYS by its numbers where LLVM has no
/// name for the operation, and names of registers and operations in LLVM's case.
fn print(out: &mut String, inst: Inst, theirs: &str) -> std::fmt::Result {
    match inst {
        Inst::Sys { op, rt } if theirs.starts_with("sys\t") => {
            write!(
                out,
                "sys #{}, c{}, c{}, #{}, {rt}",
                op.op1(),
                op.crn(),
                op.crm(),
                op.op2()
            )
        }
        // Constants moved, whichever instruction does it.
        Inst::MovWide {
            sf,
            op,
            rd,
            imm,
            shift,
        } if theirs.starts_with("mov\t") => {
            let imm = u64::from(imm) << shift;
            constant(out, sf, rd, if op == MovOp::Movn { !imm } else { imm })
        }
        Inst::LogicImm {
            sf,
            op: LogicOp::Orr,
            rd,
            rn: Reg::ZR,
            imm,
        } if theirs.starts_with("mov\t") => constant(out, sf, rd, imm),
        // A prefetch of a range is a hint among the prefetches with an index.
        Inst::Prefetch { op: 24.., .. } if theirs.starts_with("rprfm") => {
            write!(out, "{theirs}")
        }
        // The few operations with a result have names in LLVM.
        Inst::Sysl { rt, op } if !theirs.starts_with("sysl") => {
            let name = op.name().unwrap_or_default().to_ascii_lowercase();
            match name.split_once(' ') {
                Some((name, what)) => write!(out, "{name} {rt}, {what}"),
                None => write!(out, "{name} {rt}"),
            }
        }
        Inst::Sys { .. } | Inst::Mrs { .. } | Inst::Msr { .. } | Inst::MsrImm { .. } => {
            write!(out, "{inst}")?;
            out.make_ascii_lowercase();
            Ok(())
        }
        _ => write!(out, "{inst}"),
    }
}

/// `mov w0, #-1`: signed, in the register's width.
fn constant(out: &mut String, sf: bool, rd: Reg, value: u64) -> std::fmt::Result {
    let value = if sf {
        value as i64
    } else {
        i64::from(value as i32)
    };
    match (sf, rd) {
        (true, _) => write!(out, "mov {rd}, #{value}"),
        (false, Reg::SP) => write!(out, "mov wsp, #{value}"),
        (false, Reg::ZR) => write!(out, "mov wzr, #{value}"),
        (false, _) => write!(out, "mov w{}, #{value}", rd.0),
    }
}

/// LLVM's text with what [`Inst`] does not keep taken out: whether an offset was stored scaled, a
/// vector constant's form, a zero's shift, a hint's number.
fn canonical(text: &str, out: &mut String) {
    out.clear();
    let (name, rest) = text.split_once(['\t', ' ']).unwrap_or((text, ""));
    let rest = rest.split(" // ").next().unwrap_or_default().trim();
    // LLVM shows the shift of a byte's index, or a zero offset, in some forms and not in others.
    let shorter = rest
        .strip_suffix(", lsl #0]")
        .or(rest.strip_suffix(", #0]"));
    let shorter = shorter.or(rest.strip_suffix(" #0]"));
    if let Some(start) = shorter {
        canonical(&format!("{name} {start}]"), out);
        return;
    }
    match name {
        "rprfm" => return out.push_str(text),
        "prfm" | "prfum" => {
            // Operations of a newer extension, all hints, have names here alone.
            let (op, address) = rest.split_once(", ").unwrap_or((rest, ""));
            const NAMES: [(&str, u8); 7] = [
                ("pldslckeep", 6),
                ("pldslcstrm", 7),
                ("plislckeep", 14),
                ("plislcstrm", 15),
                ("pstslckeep", 22),
                ("pstslcstrm", 23),
                ("ir", 24),
            ];
            let number = NAMES.iter().find(|(name, _)| *name == op).map(|n| n.1);
            let _ = match number {
                Some(number) => write!(out, "prfm #{number}, {address}"),
                None => write!(out, "prfm {rest}"),
            };
            return;
        }
        "msr" | "mrs" => {
            let _ = write!(out, "{name} {}", rest.to_ascii_lowercase());
            return;
        }
        "svc" | "hvc" | "smc" | "brk" | "hlt" | "dcps1" | "dcps2" | "dcps3" if rest == "#0" => {
            let _ = write!(out, "{name} #0x0");
            return;
        }
        "at" | "cfp" | "cosp" | "cpp" | "dc" | "dvp" | "gcspushm" | "gcsss1" | "gic" | "ic"
        | "plbi" | "tlbi" => {
            out.push_str(name);
            if rest != "xzr" {
                let _ = write!(out, " {}", rest.strip_suffix(", xzr").unwrap_or(rest));
            }
            return;
        }
        "isb" if rest == "sy" => return out.push_str("isb"),
        "clrex" if rest == "#15" => return out.push_str("clrex"),
        "hint" => {
            let name = rest.trim_start_matches('#').parse().ok().and_then(hint);
            out.push_str(name.unwrap_or(text));
            if name.is_none() {
                out.clear();
                let _ = write!(out, "hint {rest}");
            }
            return;
        }
        "movi" | "mvni" | "orr" | "bic" | "fmov" => {
            if let Some((register, imm)) = vector_constant(name, rest) {
                let name = if name == "mvni" || name == "fmov" {
                    "movi"
                } else {
                    name
                };
                let _ = write!(out, "{name} {register}, #{imm:#x}");
                return;
            }
        }
        _ => {}
    }
    let name = name.replacen("ldur", "ldr", 1).replacen("stur", "str", 1);
    let name = if name == "ins" { "mov".into() } else { name };
    out.push_str(
        &name
            .replacen("ldapur", "ldapr", 1)
            .replacen("stlur", "stlr", 1),
    );
    if !rest.is_empty() {
        out.push(' ');
        out.push_str(match name.as_str() {
            "add" | "adds" | "sub" | "subs" => rest
                .strip_suffix("#0, lsl #12")
                .map_or(rest, |r| &rest[..r.len() + 2]),
            _ => rest,
        });
    }
}

/// `v3.2s, #66, lsl #8` as `v3.1d` and the constant of 64 bits.
fn vector_constant(name: &str, rest: &str) -> Option<(String, u64)> {
    let mut parts = rest.split(", ");
    let (register, imm, shift) = (parts.next()?, parts.next()?, parts.next());
    let imm = imm.strip_prefix('#')?;
    let (register, arrangement) = match register.split_once('.') {
        Some((register, arrangement)) => (register, arrangement),
        // MOVI of a scalar D.
        None if name == "movi" => (register.strip_prefix('d')?, "1d"),
        None => return None,
    };
    let number = register.trim_start_matches('v');
    let (count, size) = arrangement.split_at(arrangement.len() - 1);
    let bits: u32 = match size {
        "b" => 8,
        "h" => 16,
        "s" => 32,
        _ => 64,
    };
    let mut value = if name == "fmov" {
        let value: f64 = imm.parse().ok()?;
        match bits {
            64 => value.to_bits(),
            32 => u64::from((value as f32).to_bits()),
            _ => half(value),
        }
    } else if let Some(hex) = imm.strip_prefix("0x") {
        u64::from_str_radix(hex, 16).ok()?
    } else {
        imm.parse().ok()?
    };
    if let Some(shift) = shift {
        let (kind, by) = shift.split_once(" #")?;
        let by: u32 = by.parse().ok()?;
        value <<= by;
        if kind == "msl" {
            value |= (1 << by) - 1;
        }
    }
    if name == "mvni" {
        value = !value & (u64::MAX >> (64 - bits));
    }
    let mut width = bits;
    while width < 64 {
        value |= value << width;
        width *= 2;
    }
    let lanes = if count.parse::<u32>().ok()? * bits == 128 {
        2
    } else {
        1
    };
    Some((format!("v{number}.{lanes}d"), value))
}

/// A constant FMOV can hold, in half precision.
fn half(value: f64) -> u64 {
    let bits = value.to_bits();
    let exponent = (bits >> 52 & 0x7ff) + 15 - 1023;
    bits >> 63 << 15 | exponent << 10 | bits >> 42 & 0x3ff
}

fn hint(number: u8) -> Option<&'static str> {
    Some(match number {
        0 => "nop",
        1 => "yield",
        2 => "wfe",
        3 => "wfi",
        4 => "sev",
        5 => "sevl",
        6 => "dgh",
        7 => "xpaclri",
        8 => "pacia1716",
        10 => "pacib1716",
        12 => "autia1716",
        14 => "autib1716",
        16 => "esb",
        17 => "psb csync",
        18 => "tsb csync",
        20 => "csdb",
        22 => "clrbhb",
        24 => "paciaz",
        25 => "paciasp",
        26 => "pacibz",
        27 => "pacibsp",
        28 => "autiaz",
        29 => "autiasp",
        30 => "autibz",
        31 => "autibsp",
        32 => "bti",
        34 => "bti c",
        36 => "bti j",
        38 => "bti jc",
        _ => return None,
    })
}
