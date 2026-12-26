//! Where the time of a translated program goes: its code, ARM beside x86-64, with the share of the
//! cycles at each ARM instruction.
//!
//! The CPU's counter interrupts the program every so many cycles, and the side tables say which ARM
//! instruction it was in. It is a little late: the cost of one instruction may show at the next.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::ops::Range;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::process::Command;
use std::{env, process};

use cache::{Cache, Origin};

use crate::count::Sampler;
use crate::host::translated;
use crate::names::Names;

/// Units listed at most.
const UNITS: usize = 12;

/// The rows of a unit, from its first on, and the samples in it.
struct Listed {
    rows: Vec<Origin>,
    samples: usize,
}

/// Functions listed at most.
const FUNCTIONS: usize = 40;

/// Runs the program `file`, whose own output goes nowhere, and shows where its time went. Every
/// `period` cycles it looks where that is: better no multiple of what a loop is likely to take. There is
/// room for some 25 000 looks.
pub(crate) fn show(
    file: &str,
    arguments: &[&str],
    environment: &[&str],
    period: u64,
) -> Result<(), String> {
    let stream = Silent::new().map_err(|error| format!("standard output: {error}"))?;
    let sampler = Sampler::new(period).map_err(|error| format!("counting cycles: {error}"))?;
    let names = Names::of(file);
    let (_, (places, functions, units), _) = translated(file, arguments, environment, |cache| {
        let places = sampler.places();
        let functions = functions(cache, &places, &names);
        let units = units(cache, &places);
        (places, functions, units)
    })?;
    drop(stream);
    let share = |samples: usize| 100.0 * samples as f64 / places.len() as f64;
    println!(
        "{} samples, one every {period} cycles; the kernel's time is not in them",
        places.len()
    );
    for (name, samples) in functions.iter().take(FUNCTIONS) {
        println!("{:5.1} % {name}", share(*samples));
    }
    let mut at: BTreeMap<u64, usize> = BTreeMap::new();
    for place in places.iter().copied() {
        *at.entry(place).or_default() += 1;
    }
    for unit in units.iter().take(UNITS) {
        let first = unit.rows.first().map_or(0, |row| row.pc);
        println!(
            "\n{:.1} % in a unit of {} rows, in {}",
            share(unit.samples),
            unit.rows.len(),
            names.at(first).unwrap_or("?")
        );
        for (row, code) in unit.rows.iter().zip(disassembled(&unit.rows)?) {
            let arm = a64::decode(row.instruction).to_string();
            let mut arm = Some(format!("{:8x} {arm:<38}", row.pc));
            for (address, text) in code {
                // A sample names the instruction that was next.
                let share = at.get(&address).map(|samples| share(*samples));
                let share = share.map_or(String::new(), |share| format!("{share:.2}"));
                let arm = arm.take().unwrap_or_default();
                println!("{share:>6} {arm:<47} {text}");
            }
        }
    }
    Ok(())
}

/// The units the samples fell into, the one with most first, and the number of all samples.
fn units(cache: &Cache, places: &[u64]) -> Vec<Listed> {
    let mut hits = BTreeMap::new();
    for &place in places {
        // The first byte of the row, and whose it is.
        if let Some(origin) = cache.origin(place) {
            hits.entry(origin.start).or_insert((origin, 0)).1 += 1;
        }
    }
    let mut units: Vec<Listed> = Vec::new();
    while let Some((_, (hit, _))) = hits.first_key_value() {
        let (mut rows, mut all) = (Vec::new(), 0);
        let mut next = cache.origin(hit.start - u64::from(hit.row.host));
        while let Some(origin) = next {
            next = cache.behind(&origin);
            let samples = hits.remove(&origin.start).map_or(0, |(_, samples)| samples);
            all += samples;
            rows.push(origin);
        }
        if all == 0 {
            break;
        }
        units.push(Listed { rows, samples: all });
    }
    units.sort_by_key(|unit| usize::MAX - unit.samples);
    units
}

/// The samples of each function of the program, and of what else runs: the one with most first.
fn functions(cache: &Cache, places: &[u64], names: &Names) -> Vec<(String, usize)> {
    let own = Names::of("/proc/self/exe");
    let maps = fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let this = fs::read_link("/proc/self/exe").unwrap_or_default();
    // Where this program's file begins, and the file that is mapped at an address.
    let base = maps
        .lines()
        .filter(|line| line.ends_with(&*this.to_string_lossy()))
        .find_map(|line| Some(range(line)?.start));
    let file = |place| {
        let line = maps
            .lines()
            .find(|line| range(line).is_some_and(|range| range.contains(&place)))?;
        line.split_whitespace().nth(5)
    };
    let mut functions: BTreeMap<String, usize> = BTreeMap::new();
    for &place in places {
        let name = match cache.origin(place) {
            Some(origin) => names.at(origin.pc).unwrap_or("?").to_owned(),
            None => {
                let name = base.and_then(|base| own.at(place.checked_sub(base)?));
                let name = name.or_else(|| file(place));
                format!("[{}]", name.unwrap_or("a stub"))
            }
        };
        *functions.entry(name).or_default() += 1;
    }
    let mut functions: Vec<_> = functions.into_iter().collect();
    functions.sort_by_key(|(_, samples)| usize::MAX - samples);
    functions
}

/// The addresses of a line of `/proc/self/maps`.
fn range(line: &str) -> Option<Range<u64>> {
    let (start, end) = line.split(' ').next()?.split_once('-')?;
    Some(u64::from_str_radix(start, 16).ok()?..u64::from_str_radix(end, 16).ok()?)
}

/// Sends standard output nowhere for as long as it lives.
struct Silent(OwnedFd);

impl Silent {
    fn new() -> io::Result<Silent> {
        let kept = io::stdout().as_fd().try_clone_to_owned()?;
        let nowhere = File::options().write(true).open("/dev/null")?;
        replace(nowhere.as_fd());
        Ok(Silent(kept))
    }
}

impl Drop for Silent {
    fn drop(&mut self) {
        replace(self.0.as_fd());
    }
}

/// Makes `by` standard output.
fn replace(by: BorrowedFd<'_>) {
    // SAFETY: both are open, and this process goes on using standard output by its number alone.
    unsafe { libc::dup2(by.as_raw_fd(), 1) };
}

/// An address, and the instruction there.
type Line = (u64, String);

/// Each row's code as text, by `objdump`. The program is over, but its code is still there.
fn disassembled(rows: &[Origin]) -> Result<Vec<Vec<Line>>, String> {
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return Ok(Vec::new());
    };
    /// More than the last row has.
    const REST: u64 = 64;
    let length = (last.start - first.start + REST) as usize;
    // SAFETY: code of a unit and what lies behind it in the same area, which lives as long as this process.
    let code = unsafe { std::slice::from_raw_parts(first.start as *const u8, length) };
    let path = env::temp_dir().join(format!("speed-{}", process::id()));
    fs::write(&path, code).map_err(|error| format!("{}: {error}", path.display()))?;
    let output = Command::new("objdump")
        .args([
            "-D",
            "-b",
            "binary",
            "-m",
            "i386:x86-64",
            "-M",
            "intel",
            "--no-show-raw-insn",
        ])
        .arg(format!("--adjust-vma={:#x}", first.start))
        .arg(&path)
        .output();
    let _ = fs::remove_file(&path);
    let output = output.map_err(|error| format!("objdump: {error}"))?;
    let mut texts = vec![Vec::new(); rows.len()];
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((address, text)) = line.split_once(':') else {
            continue;
        };
        let Ok(address) = u64::from_str_radix(address.trim(), 16) else {
            continue;
        };
        let row = rows.partition_point(|origin| origin.start <= address);
        if let Some(to) = row.checked_sub(1).and_then(|row| texts.get_mut(row))
            && to.len() < 40
        {
            to.push((address, text.trim().to_owned()));
        }
    }
    Ok(texts)
}
