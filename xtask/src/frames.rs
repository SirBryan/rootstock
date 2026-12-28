//! How much of its stack each function of the monitor takes, as users get it: with all that was inlined into it, which no lint
//! sees. The stacks are 64 KiB at most, and what `host::run` takes is gone for everything else that runs on its one.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::vm::{TARGET, succeeded};

/// The most for a function that isn't named below.
const MOST: u64 = 8 << 10;
/// Parts of their names as the linker has them, the most that each may take, and why it's not [`MOST`].
const NAMED: &[(&str, u64, &str)] = &[
    (
        "8selftest",
        24 << 10,
        "The tests' own, which only `vm` has in the monitor: their bench holds a host.",
    ),
    (
        "7monitor4host3run",
        3 << 10,
        "All that a vCPU does for ARM code stands on it, the translator too: `percpu::check_room`.",
    ),
];
/// So many are told of.
const TOLD: usize = 5;

pub(crate) fn run(root: &Path) -> ExitCode {
    if built(root, &[]).is_some_and(|file| are_small(&file)) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Builds the monitor as users get it, with what its functions take written into it, and says where it is.
pub(crate) fn built(root: &Path, features: &[&str]) -> Option<PathBuf> {
    // Where `cargo xtask case` has what the monitor is made of. A build waits for another one in the same directory.
    let target = root.join("target/case");
    let build = Command::new("cargo")
        .args(["rustc", "--quiet", "--locked", "--profile=dist"])
        .args(["--package=monitor", "--target", TARGET])
        .args(features)
        .args(["--", "-Zemit-stack-sizes"])
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(root)
        .status();
    succeeded("building the monitor as users get it", build)
        .then(|| target.join(TARGET).join("dist/monitor"))
}

/// Looks at the functions of a monitor from [`built`]. False if one takes too much, or nothing is known of them.
pub(crate) fn are_small(file: &Path) -> bool {
    let elf = match std::fs::read(file) {
        Ok(elf) => elf,
        Err(error) => {
            eprintln!("xtask: {}: {error}", file.display());
            return false;
        }
    };
    let Some(frames) = frames(&elf).filter(|frames| !frames.is_empty()) else {
        eprintln!(
            "xtask: {} doesn't say what its functions take",
            file.display()
        );
        return false;
    };
    println!("xtask: the monitor's largest stack frames:");
    for (size, name) in frames.iter().take(TOLD) {
        println!("  {size:6} {name}");
    }
    let bad: Vec<_> = frames
        .iter()
        .filter(|(size, name)| *size > allowed(name))
        .collect();
    for (size, name) in &bad {
        eprintln!(
            "xtask: a stack frame of {size} bytes, and {} are the most: {name}",
            allowed(name)
        );
    }
    bad.is_empty()
}

fn allowed(name: &str) -> u64 {
    let named = NAMED.iter().find(|(part, ..)| name.contains(part));
    named.map_or(MOST, |(_, most, _)| *most)
}

/// Every function's stack frame in bytes, from the largest on, by what the compiler has left in the section `.stack_sizes`: the
/// address of each, and a number in seven bits a byte. `None`: the file is not as it should be.
fn frames(elf: &[u8]) -> Option<Vec<(u64, String)>> {
    let number = |at: usize, len: usize| {
        let bytes = elf.get(at..at.checked_add(len)?)?;
        Some(
            bytes
                .iter()
                .rev()
                .fold(0, |sum, byte| sum << 8 | u64::from(*byte)),
        )
    };
    let place = |at: usize| usize::try_from(number(at, 8)?).ok();
    let text = |at: usize| {
        let bytes = elf.get(at..)?;
        std::str::from_utf8(bytes.split(|byte| *byte == 0).next()?).ok()
    };
    let headers = place(40)?;
    let header = |n: u64| headers + n as usize * 64;
    let [count, names] = [number(60, 2)?, number(62, 2)?];
    // Its name, its bytes, and the section that belongs to it.
    let section = |n: u64| {
        let at = header(n);
        let name = text(place(header(names) + 24)? + number(at, 4)? as usize)?;
        let from = place(at + 24)?;
        Some((
            name,
            from..from.checked_add(place(at + 32)?)?,
            number(at + 40, 4)?,
        ))
    };
    let sections = || (0..count).filter_map(section);
    let (_, symbols, strings) = sections().find(|(name, ..)| *name == ".symtab")?;
    let (_, strings, _) = section(strings)?;
    // By address: the last name at or before one is its function's.
    let mut known: Vec<(u64, usize)> = symbols
        .step_by(24)
        // Functions alone.
        .filter(|at| number(at + 4, 1).is_some_and(|info| info & 15 == 2))
        .filter_map(|at| Some((number(at + 8, 8)?, strings.start + number(at, 4)? as usize)))
        .collect();
    known.sort_unstable();
    let mut frames = Vec::new();
    for (_, bytes, _) in sections().filter(|(name, ..)| name.starts_with(".stack_sizes")) {
        let mut at = bytes.start;
        while at < bytes.end {
            let address = number(at, 8)?;
            at += 8;
            let (mut size, mut shift) = (0, 0);
            loop {
                let byte = number(at, 1)?;
                at += 1;
                size |= (byte & 127) << shift;
                shift += 7;
                if byte & 128 == 0 {
                    break;
                }
            }
            let named = known
                .partition_point(|(from, _)| *from <= address)
                .checked_sub(1)?;
            frames.push((size, text(known[named].1)?.to_owned()));
        }
    }
    frames.sort_unstable_by(|one, other| other.cmp(one));
    Some(frames)
}
