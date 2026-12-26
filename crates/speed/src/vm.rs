//! The third place: the same ARM file in Linux on the monitor, in a virtual machine of `run-vm`, beside this
//! CPU's own code and the translated process.
//!
//! The ARM file is the machine's first program, and the only one. In each turn both processes run every
//! program, and then one machine does.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use run_vm::{End, Linux, Machine, flat};
use speed::PROGRAMS;

use crate::host::{child, mean};

/// Turns of all three.
const TURNS: u32 = 5;

/// The least nanoseconds of a program, by this CPU, translated in a process, and in the machine.
type Best = [u64; 3];

pub(crate) fn compare(file: &str, names: &[&str]) -> Result<(), String> {
    let machine = Files::find(file)?;
    let wanted = |name: &&str| names.is_empty() || names.contains(name);
    let names: Vec<&str> = PROGRAMS
        .iter()
        .map(|program| program.name)
        .filter(wanted)
        .collect();
    let mut best: BTreeMap<&str, Best> = BTreeMap::new();
    println!("load before: {}", load());
    for _ in 0..TURNS {
        let mut inside = machine.run(&names)?;
        for name in &names {
            let (expected, native) = child(&["--native", name])?;
            let (process, translated) = child(&["--translated", file, name])?;
            let (vm, nanoseconds) = inside
                .remove(*name)
                .ok_or_else(|| format!("{name} said nothing in the machine"))?;
            if [&process, &vm] != [&expected; 2] {
                return Err(format!(
                    "{name}: {expected} by this CPU, {process} translated, {vm} in the machine"
                ));
            }
            let times = [native.nanoseconds, translated.nanoseconds, nanoseconds];
            let least = best.entry(name).or_insert(times);
            for (least, time) in least.iter_mut().zip(times) {
                *least = time.min(*least);
            }
        }
    }
    println!("load after:  {}", load());
    println!("least of {TURNS}      ms: native   process        VM   of native: process        VM");
    let mut shares = [Vec::new(), Vec::new()];
    for name in names {
        let Some(times) = best.get(name) else {
            continue;
        };
        let [native, process, vm] = times.map(|nanoseconds| nanoseconds as f64 / 1e6);
        let [a, b] = [native / process, native / vm];
        shares[0].push(a);
        shares[1].push(b);
        println!(
            "{name:<16} {native:9.1} {process:9.1} {vm:9.1} {:18.1} % {:7.1} %",
            a * 100.0,
            b * 100.0
        );
    }
    let [a, b] = shares.each_ref().map(|shares| mean(shares));
    println!("geometric mean {a:49.1} % {b:7.1} %");
    Ok(())
}

/// How many processes wanted a CPU, over 1, 5 and 15 minutes.
fn load() -> String {
    fs::read_to_string("/proc/loadavg")
        .map_or_else(|_| "unknown".to_owned(), |text| text.trim().to_owned())
}

/// What a machine is made of.
struct Files {
    monitor: Vec<u8>,
    kernel: Vec<u8>,
    archive: Vec<u8>,
}

impl Files {
    fn find(file: &str) -> Result<Files, String> {
        let variable = |name: &str, what: &str| {
            env::var_os(name)
                .map(PathBuf::from)
                .ok_or_else(|| format!("{name} is to name {what}"))
        };
        let read =
            |path: PathBuf| fs::read(&path).map_err(|error| format!("{}: {error}", path.display()));
        let monitor = read(variable(
            "ROOTSTOCK_MONITOR",
            "the monitor: cargo xtask speed --vm builds it",
        )?)?;
        let kernels = variable(
            "ROOTSTOCK_LINUX",
            "a directory with an arm64 kernel, Image-16k",
        )?;
        Ok(Files {
            monitor: flat(&monitor).map_err(|error| error.to_string())?,
            kernel: read(kernels.join("Image-16k"))?,
            archive: archive(&read(file.into())?),
        })
    }

    /// Starts a machine that runs these programs: the result and the nanoseconds of each.
    fn run(&self, names: &[&str]) -> Result<BTreeMap<String, (String, u64)>, String> {
        let mut machine = Machine::new(self.monitor.clone());
        machine.limit = Duration::from_secs(300);
        let linux = Linux {
            kernel: self.kernel.clone(),
            initramfs: self.archive.clone(),
            command_line: format!("console=ttyAMA0 quiet panic=-1 -- {}", names.join(" ")),
        };
        machine.boot(linux).map_err(|error| error.to_string())?;
        let outcome = machine.run().map_err(|error| error.to_string())?;
        if outcome.end != End::Off {
            return Err(format!(
                "the machine ended by {:?}\n{}\n{}{}",
                outcome.end, outcome.console, outcome.log, outcome.cpus
            ));
        }
        let line = |line: &str| {
            let mut words = line.split_whitespace();
            let (name, result) = (words.next()?, words.next()?);
            Some((
                name.to_owned(),
                (result.to_owned(), words.next()?.parse().ok()?),
            ))
        };
        Ok(outcome.console.lines().filter_map(line).collect())
    }
}

/// A cpio archive as Linux unpacks it at its start ("newc"): the console, and `program` as `/init`.
fn archive(program: &[u8]) -> Vec<u8> {
    const DIRECTORY: u32 = 0o040_755;
    const DEVICE: u32 = 0o020_600;
    const FILE: u32 = 0o100_755;
    let mut archive = Vec::new();
    let mut add = |name: &str, mode: u32, device: [u32; 2], content: &[u8]| {
        archive.extend(b"070701");
        let [major, minor] = device;
        // Its number, mode, owner, group, links and time; its size; the device it is on, and the one it is;
        // the length of its name with the zero, and no sum.
        let name_size = name.len() as u32 + 1;
        let size = content.len() as u32;
        for field in [0, mode, 0, 0, 1, 0, size, 0, 0, major, minor, name_size, 0] {
            archive.extend(format!("{field:08x}").bytes());
        }
        archive.extend(name.bytes());
        archive.push(0);
        archive.resize(archive.len().next_multiple_of(4), 0);
        archive.extend(content);
        archive.resize(archive.len().next_multiple_of(4), 0);
    };
    add("dev", DIRECTORY, [0, 0], &[]);
    add("dev/console", DEVICE, [5, 1], &[]);
    add("init", FILE, [0, 0], program);
    add("TRAILER!!!", 0, [0, 0], &[]);
    archive
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_archive_has_every_file_at_a_multiple_of_4() {
        let archive = archive(b"program");
        let at = |text: &[u8]| archive.windows(text.len()).position(|bytes| bytes == text);
        assert_eq!(at(b"070701"), Some(0));
        assert_eq!(at(b"program").map(|at| at % 4), Some(0));
        assert_eq!(archive.len() % 4, 0);
        // The console's numbers, 5 and 1, and the 12 bytes of its name.
        assert!(at(b"00000005000000010000000c00000000dev/console\0").is_some());
    }
}
