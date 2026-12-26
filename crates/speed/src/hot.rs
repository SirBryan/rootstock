//! Where the time of a translated program goes: its code, ARM beside x86-64, with the share of the
//! cycles at each ARM instruction.
//!
//! The CPU's counter interrupts the program every so many cycles, and the side tables say which ARM
//! instruction it was in. It is a little late: the cost of one instruction may show at the next.

use std::collections::BTreeMap;
use std::fs;
use std::process::Command;
use std::{env, process};

use cache::{Cache, Origin};

use crate::count::Sampler;
use crate::host::translated;

/// Cycles from one sample to the next: no multiple of what a loop is likely to take.
const PERIOD: u64 = 200_003;
/// Units with a smaller part of the samples are left out, in percent.
const LEAST: f64 = 2.0;

/// The rows of a unit, from its first on, and the samples in each.
struct Listed {
    rows: Vec<(Origin, usize)>,
    samples: usize,
}

pub(crate) fn show(file: &str, name: &str) -> Result<(), String> {
    let sampler = Sampler::new(PERIOD).map_err(|error| format!("counting cycles: {error}"))?;
    let (_, (units, all)) = translated(file, name, |cache| units(cache, &sampler.places()))?;
    let share = |samples: usize| 100.0 * samples as f64 / all as f64;
    println!("{all} samples, one every {PERIOD} cycles");
    for unit in units.iter().filter(|unit| share(unit.samples) >= LEAST) {
        println!(
            "\n{:.1} % in a unit of {} rows",
            share(unit.samples),
            unit.rows.len()
        );
        let code = disassembled(&unit.rows)?;
        for ((origin, samples), code) in unit.rows.iter().zip(code) {
            let share = if *samples == 0 {
                String::new()
            } else {
                format!("{:.1}", share(*samples))
            };
            let mut lines = code.lines();
            println!(
                "{share:>5} {:8x} {:<38} {}",
                origin.pc,
                a64::decode(origin.instruction).to_string(),
                lines.next().unwrap_or_default()
            );
            for line in lines {
                println!("{:54} {line}", "");
            }
        }
    }
    Ok(())
}

/// The units the samples fell into, the one with most first, and the number of all samples.
fn units(cache: &Cache, places: &[u64]) -> (Vec<Listed>, usize) {
    let mut hits = BTreeMap::new();
    for &place in places {
        // The first byte of the row, and whose it is.
        if let Some(origin) = cache.origin(place) {
            hits.entry(origin.start).or_insert((origin, 0)).1 += 1;
        }
    }
    let mut units: Vec<Listed> = Vec::new();
    while let Some((_, (hit, _))) = hits.first_key_value() {
        let mut rows = Vec::new();
        let mut next = cache.origin(hit.start - u64::from(hit.row.host));
        while let Some(origin) = next {
            next = cache.behind(&origin);
            let samples = hits.remove(&origin.start).map_or(0, |(_, samples)| samples);
            rows.push((origin, samples));
        }
        let samples = rows.iter().map(|(_, samples)| samples).sum();
        if samples == 0 {
            break;
        }
        units.push(Listed { rows, samples });
    }
    units.sort_by_key(|unit| usize::MAX - unit.samples);
    (units, places.len())
}

/// Each row's code as text, by `objdump`. The program is over, but its code is still there.
fn disassembled(rows: &[(Origin, usize)]) -> Result<Vec<String>, String> {
    let (Some((first, _)), Some((last, _))) = (rows.first(), rows.last()) else {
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
    let mut texts = vec![String::new(); rows.len()];
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((address, text)) = line.split_once(':') else {
            continue;
        };
        let Ok(address) = u64::from_str_radix(address.trim(), 16) else {
            continue;
        };
        let row = rows.partition_point(|(origin, _)| origin.start <= address);
        if let Some(to) = row.checked_sub(1).and_then(|row| texts.get_mut(row))
            && to.lines().count() < 40
        {
            to.push_str(text.trim());
            to.push('\n');
        }
    }
    Ok(texts)
}
