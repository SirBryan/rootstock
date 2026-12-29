//! The third place: the same ARM file in Linux on the monitor, in a virtual machine of `run-vm`, beside this
//! CPU's own code and the translated process.
//!
//! The ARM file is the machine's first program, and the only one. In each turn both processes run every
//! program, and then one machine does.
//!
//! The programs of `kernel` have other places: this machine itself, an ordinary virtual
//! machine of it, and Linux on the monitor.

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write;
use std::fs;
use std::io::{BufRead, BufReader};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use run_vm::{Control, End, Linux, Machine, Outcome, flat};
use speed::PROGRAMS;

use crate::host::{child, mean};
use crate::quiet::{Middle, go_to_quiet_cores, on_cpu};
use crate::turns::{Stopwatch, Took, between, ended, in_turns, some, with_least};

/// Turns of all places.
const TURNS: usize = 5;

/// MiB of a machine's memory.
const MEMORY: u64 = 256;

/// The least nanoseconds of a program, by this CPU, translated in a process, and in the machine.
type Best = [u64; 3];
/// What programs said: by its name each one's result, or how often it did what it does, and nanoseconds.
type Said = BTreeMap<String, (String, u64)>;

pub(crate) fn compare(file: &str, names: &[&str]) -> Result<(), String> {
    let machine = Files::find(file, 1)?;
    let wanted = |name: &&str| names.is_empty() || names.contains(name);
    let names: Vec<&str> = PROGRAMS
        .iter()
        .map(|program| program.name)
        .filter(wanted)
        .collect();
    let mut best: BTreeMap<&str, Best> = BTreeMap::new();
    println!("load before: {}", load());
    for _ in 0..TURNS {
        let mut inside = said(&machine.run(&names)?);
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
pub(crate) fn load() -> String {
    fs::read_to_string("/proc/loadavg")
        .map_or_else(|_| "unknown".to_owned(), |text| text.trim().to_owned())
}

/// The nanoseconds of one time of each program whose time is the kernel's. `small` has them for this CPU.
///
/// Those that need one CPU are timed by what runs on it, the others, which wait for each other, by the clock.
pub(crate) fn kernels(file: &str, small: &str, names: &[&str]) -> Result<(), String> {
    const PLACES: [&str; 4] = ["here", "KVM guest", "VM", "before"];
    /// So many turns, of which [`TURNS`] count.
    const ALL_TURNS: usize = 20;
    let list = run_here(small, &["--list"])?;
    let programs: Vec<(&str, &str)> = list
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(name, _)| names.is_empty() || names.contains(name))
        .collect();
    let names: Vec<&str> = programs.iter().map(|(name, _)| *name).collect();
    let cpus = |name: &str| {
        let mut all = programs.iter();
        let of = all.find(|(other, _)| *other == name);
        let cpus = of.and_then(|(_, rest)| rest.split(' ').next()?.parse().ok());
        cpus.unwrap_or(1)
    };
    let other = Ordinary::find(small, |_| Ok(()))?;
    let before = env::var_os(BEFORE).is_some();
    let run = |name: &str, place: usize| {
        let cpus = cpus(name);
        let mut watch = Stopwatch::default();
        // In a machine twice: its kernel's code for it is not new to a translator the second time.
        let took = match (place, &other) {
            (0, _) => ended(&run_here(small, &[name])?)?,
            (1, None) => return Ok(None),
            (3, _) if !before => return Ok(None),
            (1, Some(other)) => {
                let hear = |line: &str, process| watch.hear(line, Some(process));
                let console = other.run(&[name, name], cpus, hear)?;
                watch.of(&console)?
            }
            _ => {
                let hear = |line: &str| watch.hear(line, None);
                let mut machine = Files::find(file, cpus)?;
                if place == 3 {
                    machine.monitor = monitor(BEFORE)?;
                }
                let outcome = machine.start(&[name, name], None, hear)?;
                watch.of(&outcome.console)?
            }
        };
        let times: f64 = took.output.parse().map_err(|_| took.output.clone())?;
        let nanoseconds = if cpus == 1 {
            took.nanoseconds
        } else {
            took.passed
        };
        Ok(Some(Took {
            nanoseconds: nanoseconds / times,
            ..took
        }))
    };
    println!("load before: {}", load());
    let rows = in_turns(
        &names,
        &PLACES,
        [TURNS, ALL_TURNS],
        |name| cpus(name) as usize,
        run,
    )?;
    println!("load after:  {}", load());
    println!(
        "ns each, the middle one and the least of the {TURNS} of up to {ALL_TURNS} turns in which others did the least, and how many times as long, with the least and the most"
    );
    let shares = [
        ([0, 2], "VM/here"),
        ([1, 2], "VM/guest"),
        ([2, 3], "before/VM"),
    ];
    let shown = if before { 3 } else { 2 };
    print!("{:<10}", "");
    for place in &PLACES[..=shown] {
        print!(" {place:>17}");
    }
    for (_, what) in &shares[..shown] {
        print!(" {what:>17}");
    }
    println!("   others, spread here");
    for (row, (_, what)) in rows.iter().zip(&programs) {
        print!("{:<10}", row.name);
        for place in 0..=shown {
            print!(" {:>17}", with_least(row.time(place), 1.0));
        }
        for (places, _) in shares.into_iter().take(shown) {
            let times = row.times(places, |took| took.nanoseconds);
            print!(" {:>17}", between(times, 1));
        }
        let (cpus, what) = what.split_once(' ').unwrap_or(("1", what));
        let clock = if cpus == "1" { "" } else { ", by the clock" };
        println!("   {:<20} {what}{clock}", row.doubt());
    }
    Ok(())
}

/// The CPUs' names in the directory of whole programs.
const HERE: &str = "x86_64";
const THERE: &str = "aarch64";
/// Memory of the machines for them: the archive is in it twice while they start.
const WHOLE_MEMORY: u64 = 1024;
/// Puts whole programs, for the CPU `programs`, and what they need into the archive.
fn add_whole(archive: &mut Archive, lines: &str, data: &str, programs: &str) -> Result<(), String> {
    archive.file("loads", &read(lines.as_ref())?);
    archive.directory("proc");
    archive.directory_of_all("tmp");
    archive.link("dev/stdout", "/proc/self/fd/1");
    archive.directory("data");
    for part in ["src", "cc", "python", "text"] {
        let from = Path::new(data).join(part);
        if from.is_dir() {
            archive.tree(&format!("data/{part}"), &from)?;
        } else {
            archive.file(&format!("data/{part}"), &read(&from)?);
        }
    }
    archive.tree("data/programs", &Path::new(data).join(programs))
}

/// The machine on the monitor with them.
fn with_whole(file: &str, lines: &str, data: &str) -> Result<Files, String> {
    let mut archive = Archive::of(&read(file.as_ref())?);
    add_whole(&mut archive, lines, data, THERE)?;
    Ok(Files {
        archive: archive.finish(),
        mib: WHOLE_MEMORY,
        ..Files::find(file, 1)?
    })
}

/// Whole programs and what they are to do: `lines` is a file with a line for each, and `data` the directory
/// that they run in, with those of this CPU in `x86_64` and those of the ARM system in `aarch64`.
///
/// `wanted` are the names of those that run, or none for all. A few have time for more turns, of which those count in
/// which others did the least.
pub(crate) fn whole(
    file: &str,
    small: &str,
    [lines, data]: [&str; 2],
    wanted: &[&str],
) -> Result<(), String> {
    const PLACES: [&str; 5] = ["here", "KVM guest", "VM, first", "VM, again", "before"];
    /// Whose speed as a share of whose.
    const SHARES: [([usize; 2], &str); 5] = [
        ([2, 0], "first of here"),
        ([2, 1], "first of guest"),
        ([3, 0], "again of here"),
        ([3, 1], "again of guest"),
        ([2, 4], "first of before"),
    ];
    let ours = with_whole(file, lines, data)?;
    let before = match env::var_os(BEFORE) {
        Some(_) => Some(Files {
            monitor: monitor(BEFORE)?,
            ..ours.clone()
        }),
        None => None,
    };
    let shown = if before.is_some() { 5 } else { 4 };
    let mut other = Ordinary::find(small, |archive| add_whole(archive, lines, data, HERE))?;
    if let Some(other) = &mut other {
        other.mib = WHOLE_MEMORY;
    }
    let all_turns = if wanted.is_empty() { TURNS } else { 3 * TURNS };
    let out = format!("{small}.out");
    // One for each, so that what a program finds doesn't hang on which others there are.
    let store = |name: &str| PathBuf::from(format!("{small}.{name}.store"));
    let names = names_in(lines)?;
    let names = names.iter().map(String::as_str);
    let names: Vec<&str> = names
        .filter(|name| wanted.is_empty() || wanted.contains(name))
        .collect();
    let (lines, here) = (full(lines)?, format!("{HERE}/"));
    let run = |name: &str, place: usize| match (place, &other) {
        (0, _) => {
            let arguments = ["--whole", &lines, data, &here, &out, name];
            ended(&run_here(small, &arguments)?).map(Some)
        }
        (1, None) => Ok(None),
        (1, Some(other)) => {
            let mut watch = Stopwatch::default();
            let hear = |line: &str, process| watch.hear(line, Some(process));
            let console = other.run(&["--whole", name], cpus_in(name), hear)?;
            watch.of(&console).map(Some)
        }
        // A new translation file each turn, which the next start then has.
        (2, _) => {
            let _ = fs::remove_file(store(name));
            ours.whole(name, Some(&store(name))).map(Some)
        }
        (3, _) => ours.whole(name, Some(&store(name))).map(Some),
        _ => {
            let store = PathBuf::from(format!("{small}.before.store"));
            let _ = fs::remove_file(&store);
            let took = before.as_ref().map(|files| files.whole(name, Some(&store)));
            took.transpose()
        }
    };
    println!("load before: {}", load());
    let rows = in_turns(
        &names,
        &PLACES,
        [TURNS, all_turns],
        |name| cpus_in(name) as usize,
        run,
    )?;
    println!("load after:  {}", load());
    println!(
        "ms on a CPU, the middle one and the least of the {TURNS} of up to {all_turns} turns in which others did the least, and per cent of the speed, with the least and the most"
    );
    print!("{:<12}", "");
    PLACES[..shown]
        .iter()
        .for_each(|place| print!(" {place:>13}"));
    SHARES[..shown]
        .iter()
        .for_each(|(_, what)| print!(" {what:>17}"));
    println!("   others, spread here");
    let mut middles = [const { Vec::new() }; SHARES.len()];
    let mut by_clock = [const { Vec::new() }; SHARES.len()];
    for row in &rows {
        print!("{:<12}", row.name);
        for place in 0..shown {
            let time = with_least(row.time(place), 1e6);
            print!(" {time:>13}");
        }
        for (n, (places, _)) in SHARES.into_iter().enumerate().take(shown) {
            let share = row.times(places, |took| took.nanoseconds);
            print!(" {:>17}", between(share.per_cent(), 1));
            middles[n].push(share.middle);
            by_clock[n].push(row.times(places, |took| took.passed).middle);
        }
        println!("   {}", row.doubt());
    }
    for (what, all) in [
        ("geometric mean", middles),
        ("the same by the clock", by_clock),
    ] {
        print!("{what:<width$}", width = 12 + 14 * shown);
        for shares in all.into_iter().take(shown) {
            let mean = some(mean(&shares), |share| format!("{share:.1}"));
            print!(" {mean:>17}");
        }
        println!();
    }
    println!("Every output was the same in all places, but for times.");
    Ok(())
}

/// Runs whole programs with one translation file for all of them, twice, and holds what they write against what they
/// write here. The second time the file has the others' translations too.
pub(crate) fn one_file(file: &str, small: &str, lines: &str, data: &str) -> Result<(), String> {
    let ours = with_whole(file, lines, data)?;
    let store = PathBuf::from(format!("{small}.store"));
    // What another monitor left there is of no use.
    let _ = fs::remove_file(&store);
    let out = format!("{small}.out");
    let (names, lines, here) = (names_in(lines)?, full(lines)?, format!("{HERE}/"));
    let mut right = Vec::new();
    for name in &names {
        let arguments = ["--whole", &lines, data, &here, &out, name];
        right.push(ended(&run_here(small, &arguments)?)?.output);
    }
    for time in ["first", "second"] {
        for (name, right) in names.iter().zip(&right) {
            let took = ours.whole(name, Some(&store));
            let took = took.map_err(|why| format!("{name}, the {time} time: {why}"))?;
            if took.output != *right {
                return Err(format!(
                    "WRONG: {name} wrote something else, the {time} time"
                ));
            }
            let kept = fs::metadata(&store).map_or(0, |file| file.len());
            println!(
                "{name}, the {time} time: right, {} KiB in the file",
                kept >> 10
            );
        }
    }
    Ok(())
}

/// Runs whole programs [`ROUNDS`] times in one machine, and says how long some of the rounds took: a system that has long been
/// up must not be slower than a fresh one. The first round has an empty translation file.
pub(crate) fn rounds(
    file: &str,
    small: &str,
    [lines, data]: [&str; 2],
    wanted: &[&str],
) -> Result<(), String> {
    const ROUNDS: usize = 50;
    const SHOWN: [(&str, Range<usize>); 5] = [
        ("first", 0..1),
        ("second", 1..2),
        ("3 to 6", 2..6),
        ("10 to 14", 9..14),
        ("46 to 50", 45..50),
    ];
    const MACHINES: usize = 3;
    let ours = with_whole(file, lines, data)?;
    let mut machines = vec![("VM", ours.clone())];
    if env::var_os(BEFORE).is_some() {
        let monitor = monitor(BEFORE)?;
        machines.push(("before", Files { monitor, ..ours }));
    }
    let mut other = Ordinary::find(small, |archive| add_whole(archive, lines, data, HERE))?;
    if let Some(other) = &mut other {
        other.mib = WHOLE_MEMORY;
    }
    let store = PathBuf::from(format!("{small}.store"));
    let times = ROUNDS.to_string();
    println!("load before: {}", load());
    println!(
        "ms on a CPU of each round of {ROUNDS} in one machine: the middle one, and the least, of {MACHINES} machines"
    );
    print!("{:<12} {:<10}", "", "");
    SHOWN.iter().for_each(|(what, _)| print!(" {what:>13}"));
    println!();
    for name in names_in(lines)? {
        if !wanted.is_empty() && !wanted.contains(&name.as_str()) {
            continue;
        }
        let named = ["--rounds", &times, &name];
        // Of each place, the rounds of every machine.
        let mut took = vec![Vec::new(); 1 + machines.len()];
        for _ in 0..MACHINES {
            let _ = go_to_quiet_cores(cpus_in(&name) as usize);
            if let Some(other) = &other {
                let mut each = Rounds::default();
                let console = other.run(&named, cpus_in(&name), |line, process| {
                    each.hear(line, Some(process));
                })?;
                took[0].push(each.of(&console, ROUNDS)?);
            }
            for ((_, files), took) in machines.iter().zip(&mut took[1..]) {
                let _ = fs::remove_file(&store);
                let mut each = Rounds::default();
                let outcome = files.start(&named, Some(&store), |line| each.hear(line, None))?;
                took.push(each.of(&outcome.console, ROUNDS)?);
            }
        }
        let places = ["KVM guest"]
            .into_iter()
            .chain(machines.iter().map(|(place, _)| *place));
        for (place, took) in places.zip(&took) {
            print!("{name:<12} {place:<10}");
            for (_, rounds) in SHOWN {
                let of_each = took.iter().flat_map(|all| &all[rounds.clone()]);
                let time = Middle::of(of_each.copied().collect());
                print!(" {:>13}", with_least(time, 1e6));
            }
            println!();
        }
    }
    let _ = fs::remove_file(&store);
    println!("load after:  {}", load());
    Ok(())
}

/// How long a machine ran for each round of a program.
#[derive(Default)]
struct Rounds {
    begun: u64,
    took: Vec<f64>,
}

impl Rounds {
    fn hear(&mut self, line: &str, process: Option<u32>) {
        let line = line.trim();
        if line.starts_with("begin ") {
            self.begun = on_cpu(process);
        } else if line.starts_with("end ") {
            self.took.push((on_cpu(process) - self.begun) as f64);
        }
    }

    fn of(self, console: &str, rounds: usize) -> Result<Vec<f64>, String> {
        let lines = console
            .lines()
            .filter(|line| line.trim().starts_with("time "));
        let ended: Vec<Took> = lines.map(ended).collect::<Result<_, _>>()?;
        let is_same = ended.iter().all(|took| took.output == ended[0].output);
        if is_same && [ended.len(), self.took.len()] == [rounds; 2] {
            Ok(self.took)
        } else {
            Err(format!("not {rounds} times the same\n{console}"))
        }
    }
}

/// How many CPUs a whole program is to have: `NAME:4` has four.
pub(crate) fn cpus_in(name: &str) -> u32 {
    let cpus = name.split_once(':').and_then(|(_, cpus)| cpus.parse().ok());
    cpus.unwrap_or(1)
}

/// The names of the programs of a file as [`speed::whole`] reads it.
fn names_in(lines: &str) -> Result<Vec<String>, String> {
    let text = String::from_utf8_lossy(&read(lines.as_ref())?).into_owned();
    let names = text.lines().filter_map(|line| line.split(' ').next());
    Ok(names
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

/// The lines of the sum of the most time in a monitor's log. The monitor also writes one every ten seconds, which has
/// less of the program, and one when the machine is switched off, of what came behind it.
fn longest_sum(log: &str) -> Vec<&str> {
    let mut longest = (0, Vec::new());
    let mut lines = log
        .lines()
        .filter(|line| line.contains("counts: "))
        .peekable();
    while let Some(first) = lines.next() {
        let milliseconds = |line: &str| {
            let (before, _) = line.split_once(" ms on all vCPUs together")?;
            before.rsplit(' ').next()?.parse::<u64>().ok()
        };
        let Some(time) = milliseconds(first) else {
            continue;
        };
        let mut sum = vec![first];
        while let Some(line) = lines.next_if(|line| milliseconds(line).is_none()) {
            sum.push(line);
        }
        if time >= longest.0 {
            longest = (time, sum);
        }
    }
    longest.1
}

/// Says where the time of whole programs goes, from the start of each to its end: of a start with an empty translation
/// file, and of one with what that left.
pub(crate) fn account_whole(
    file: &str,
    small: &str,
    [lines, data]: [&str; 2],
    wanted: &[&str],
) -> Result<(), String> {
    let machine = with_whole(file, lines, data)?;
    let store = PathBuf::from(format!("{small}.store"));
    for name in names_in(lines)? {
        if !wanted.is_empty() && !wanted.contains(&name.as_str()) {
            continue;
        }
        let _ = fs::remove_file(&store);
        for start in ["first", "second"] {
            let (mut before, mut exits) = (BTreeMap::new(), BTreeMap::new());
            let (mut at_begin, mut ran) = (Ran::default(), Ran::default());
            let outcome =
                machine.start_and(&["+--whole", &name], Some(&store), |line, control| {
                    if line.starts_with("begin ") {
                        (before, at_begin) = (control.exits(), Ran::now());
                    } else if line.starts_with("end ") {
                        (exits, ran) = (control.exits(), Ran::now());
                    }
                })?;
            let took = ended(&outcome.console)?;
            println!(
                "{name}, {start} start: {} ms, load {}",
                (took.passed / 1e6).round(),
                load()
            );
            for line in longest_sum(&outcome.log) {
                println!("{line}");
            }
            exits.retain(|name, count| {
                *count -= before.get(name).copied().unwrap_or_default();
                *count != 0
            });
            println!("{}", exits_of(&exits, took.passed / 1e9));
            println!("{}", ran.since(&at_begin));
        }
    }
    let _ = fs::remove_file(&store);
    Ok(())
}

/// How long this process ran on a CPU, with its virtual machine's threads: hundredths of a second, by what the host's
/// timer interrupted. So it is a sample, and one of a run of a second or two is only good to a per cent or so.
#[derive(Default)]
struct Ran {
    guest: f64,
    process: f64,
    kernel: f64,
}

impl Ran {
    fn now() -> Ran {
        let stat = fs::read_to_string("/proc/self/stat").unwrap_or_default();
        // The process's name is before the last bracket, and the third field behind it.
        let behind = stat.rsplit_once(')').map_or("", |(_, behind)| behind);
        let fields: Vec<f64> = behind
            .split_whitespace()
            .map(|field| field.parse().unwrap_or_default())
            .collect();
        let field = |number: usize| fields.get(number - 3).copied().unwrap_or_default();
        let (user, kernel, guest) = (field(14), field(15), field(43));
        Ran {
            guest,
            process: user - guest,
            kernel,
        }
    }

    /// What share of the time the host itself had, which the counts have in the lines where it happened.
    fn since(&self, before: &Ran) -> String {
        let [guest, process, kernel] = [
            self.guest - before.guest,
            self.process - before.process,
            self.kernel - before.kernel,
        ];
        // In hundredths of a second, each of them rounded.
        let share = |part: f64| part.max(0.0) * 100.0 / (guest + process + kernel).max(1.0);
        format!(
            "KVM: of the time on a CPU {:.1} % in the host's kernel and {:.1} % in the process that has the machine, each to {:.1} %",
            share(kernel),
            share(process),
            share(1.0)
        )
    }
}

/// What KVM counted during a program of so many seconds.
fn exits_of(counts: &BTreeMap<String, u64>, seconds: f64) -> String {
    let all = counts.get("exits").copied().unwrap_or_default();
    let mut text = format!("KVM: {:.0} exits a second", all as f64 / seconds);
    for (name, count) in counts {
        // Writing to a string does not fail.
        let _ = write!(text, ", {name} {count}");
    }
    text
}

/// Where the time of one of those programs goes, as a monitor with its feature `counts` tells.
pub(crate) fn account(file: &str, small: &str, name: &str) -> Result<(), String> {
    let list = run_here(small, &["--list"])?;
    let found = |line: &&str| line.split(' ').next() == Some(name);
    let line = list.lines().find(found);
    let line = line.ok_or_else(|| format!("no program {name}; there are\n{list}"))?;
    let cpus = line.split(' ').nth(1).and_then(|cpus| cpus.parse().ok());
    let machine = Files::find(file, cpus.ok_or("how many CPUs?")?)?;
    // First without counting, as its kernel's code for it is new then.
    let outcome = machine.start(&[name, &format!("+{name}")], None, |_| ())?;
    let took = ended(&outcome.console)?;
    println!(
        "{name}, {} times in {} ns, load {}",
        took.output,
        took.passed,
        load()
    );
    let counts = outcome.log.lines().filter(|line| line.contains("counts: "));
    counts.for_each(|line| println!("{line}"));
    Ok(())
}

fn full(path: &str) -> Result<String, String> {
    let path = fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))?;
    Ok(path.display().to_string())
}

/// What a program says in this machine.
fn run_here(small: &str, arguments: &[&str]) -> Result<String, String> {
    heard(Command::new(small).args(arguments), |_, _| ())
}

/// What a process writes. `hear` gets each line as it comes, and the number of the process.
fn heard(command: &mut Command, mut hear: impl FnMut(&str, u32)) -> Result<String, String> {
    let program = command.get_program().display().to_string();
    let failed = |error| format!("{program}: {error}");
    let mut process = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let mut text = String::new();
    let lines = process.stdout.take().into_iter();
    for line in lines.flat_map(|out| BufReader::new(out).split(b'\n')) {
        let line = line.map_err(failed)?;
        let line = String::from_utf8_lossy(&line);
        hear(line.trim_end(), process.id());
        text.push_str(line.trim_end());
        text.push('\n');
    }
    let status = process.wait().map_err(failed)?;
    if status.success() {
        Ok(text)
    } else {
        Err(format!("{program}: {status}\n{text}"))
    }
}

/// Whole programs in three places: this machine, an ordinary one, and that on the monitor without a translation file.
pub(crate) struct Whole<'a> {
    small: &'a str,
    data: &'a str,
    lines: String,
    pub(crate) names: Vec<String>,
    other: Option<Ordinary>,
    ours: Files,
}

impl<'a> Whole<'a> {
    pub(crate) fn new(
        file: &str,
        small: &'a str,
        [lines, data]: [&'a str; 2],
        wanted: &[&str],
    ) -> Result<Whole<'a>, String> {
        let mut names = names_in(lines)?;
        names.retain(|name| wanted.is_empty() || wanted.contains(&name.as_str()));
        let mut other = Ordinary::find(small, |archive| add_whole(archive, lines, data, HERE))?;
        if let Some(other) = &mut other {
            other.mib = WHOLE_MEMORY;
        }
        Ok(Whole {
            small,
            data,
            lines: full(lines)?,
            names,
            other,
            ours: with_whole(file, lines, data)?,
        })
    }

    /// What it says, with `hear` for each line as it comes. `None` if there is no such place here.
    pub(crate) fn run(
        &self,
        name: &str,
        place: usize,
        mut hear: impl FnMut(&str) + Send,
    ) -> Result<Option<String>, String> {
        let named = ["--whole", name];
        match (place, &self.other) {
            (0, _) => {
                let (here, out) = (format!("{HERE}/"), format!("{}.out", self.small));
                let arguments = ["--whole", &self.lines, self.data, &here, &out, name];
                let mut small = Command::new(self.small);
                heard(small.args(arguments), |line, _| hear(line)).map(Some)
            }
            (1, None) => Ok(None),
            (1, Some(other)) => {
                let hear = |line: &str, _| hear(line);
                other.run(&named, cpus_in(name), hear).map(Some)
            }
            _ => Ok(Some(self.ours.start(&named, None, hear)?.console)),
        }
    }
}

/// An ordinary virtual machine: this CPU's Linux under QEMU, on KVM.
struct Ordinary {
    kernel: PathBuf,
    archive: PathBuf,
    mib: u64,
}

impl Ordinary {
    /// `None` if there is no kernel for it. `more` goes into the archive beside `small`.
    fn find(
        small: &str,
        more: impl FnOnce(&mut Archive) -> Result<(), String>,
    ) -> Result<Option<Ordinary>, String> {
        let kernel = kernels_at()?.join("bzImage-x86");
        if !kernel.exists() {
            println!("no ordinary machine: there is no {}", kernel.display());
            return Ok(None);
        }
        let mut files = Archive::of(&read(small.as_ref())?);
        more(&mut files)?;
        let archive = PathBuf::from(format!("{small}.cpio"));
        fs::write(&archive, files.finish())
            .map_err(|error| format!("{}: {error}", archive.display()))?;
        Ok(Some(Ordinary {
            kernel,
            archive,
            mib: MEMORY,
        }))
    }

    /// What the programs of these names say. `hear` gets each line as it comes, and the number of the machine's process.
    fn run(
        &self,
        names: &[&str],
        cpus: u32,
        hear: impl FnMut(&str, u32),
    ) -> Result<String, String> {
        let mut qemu = Command::new("qemu-system-x86_64");
        let qemu = qemu
            .args([
                "-accel",
                "kvm",
                "-cpu",
                "host",
                "-m",
                &self.mib.to_string(),
                "-smp",
                &cpus.to_string(),
            ])
            .args([
                "-nodefaults",
                "-no-user-config",
                "-display",
                "none",
                "-serial",
                "stdio",
                "-no-reboot",
            ])
            .arg("-kernel")
            .arg(&self.kernel)
            .arg("-initrd")
            .arg(&self.archive)
            .args([
                "-append",
                &format!("console=ttyS0 quiet panic=-1 -- {}", names.join(" ")),
            ]);
        let text = heard(qemu, hear)?;
        if text.lines().count() < names.len() {
            return Err(format!("the ordinary machine said\n{text}"));
        }
        Ok(text)
    }
}

/// The monitor, which `cargo xtask speed` names.
const MONITOR: &str = "ROOTSTOCK_MONITOR";
/// An earlier one, to be compared with it in the same turns.
const BEFORE: &str = "ROOTSTOCK_MONITOR_BEFORE";

/// The monitor that a variable of the environment names, as it lies in memory.
fn monitor(variable: &str) -> Result<Vec<u8>, String> {
    let path = env::var_os(variable).ok_or_else(|| format!("{variable} is to name a monitor"))?;
    flat(&read(path.as_ref())?).map_err(|error| error.to_string())
}

/// What a machine is made of.
#[derive(Clone)]
struct Files {
    monitor: Vec<u8>,
    kernel: Vec<u8>,
    archive: Vec<u8>,
    cpus: u32,
    mib: u64,
}

impl Files {
    fn find(file: &str, cpus: u32) -> Result<Files, String> {
        Ok(Files {
            monitor: monitor(MONITOR)?,
            kernel: read(&kernels_at()?.join("Image-16k"))?,
            archive: Archive::of(&read(file.as_ref())?).finish(),
            cpus,
            mib: MEMORY,
        })
    }

    /// Runs the whole program of this name.
    fn whole(&self, name: &str, store: Option<&Path>) -> Result<Took, String> {
        let mut watch = Stopwatch::default();
        let outcome = self.start(&["--whole", name], store, |line| watch.hear(line, None))?;
        watch.of(&outcome.console)
    }

    /// What the programs of these names say.
    fn run(&self, names: &[&str]) -> Result<String, String> {
        Ok(self.start(names, None, |_| ())?.console)
    }

    /// The same, with all else about it, and with the translations that `store` has from earlier runs.
    /// `hear` gets each line as it comes, on the vCPU that wrote it.
    fn start(
        &self,
        names: &[&str],
        store: Option<&Path>,
        mut hear: impl FnMut(&str) + Send,
    ) -> Result<Outcome, String> {
        self.start_and(names, store, |line, _| hear(line))
    }

    /// The same, where `hear` may ask the machine something.
    fn start_and(
        &self,
        names: &[&str],
        store: Option<&Path>,
        mut hear: impl FnMut(&str, &Control<'_>) + Send,
    ) -> Result<Outcome, String> {
        let mut machine = Machine::new(self.monitor.clone());
        let wants = names.iter().map(|name| cpus_in(name)).max();
        machine.cpus = self.cpus.max(wants.unwrap_or(1));
        machine.ram.len = self.mib << 20;
        machine.limit = Duration::from_secs(300);
        machine.store = store.map(Path::to_owned);
        let linux = Linux {
            kernel: self.kernel.clone(),
            initramfs: self.archive.clone(),
            command_line: format!("console=ttyAMA0 quiet panic=-1 -- {}", names.join(" ")),
            place: 0,
        };
        let outcome = machine
            .boot(linux)
            .listen(|line, control| hear(line, control))
            .run();
        let outcome = outcome.map_err(|error| error.to_string())?;
        if outcome.end != End::Off {
            return Err(format!(
                "the machine ended by {:?}\n{}\n{}{}",
                outcome.end, outcome.console, outcome.log, outcome.cpus
            ));
        }
        Ok(outcome)
    }
}

/// The lines `NAME RESULT NANOSECONDS`.
fn said(text: &str) -> Said {
    let line = |line: &str| {
        let mut words = line.split_whitespace();
        let (name, result) = (words.next()?, words.next()?);
        Some((
            name.to_owned(),
            (result.to_owned(), words.next()?.parse().ok()?),
        ))
    };
    text.lines().filter_map(line).collect()
}

/// The directory of kernels to start.
fn kernels_at() -> Result<PathBuf, String> {
    env::var_os("ROOTSTOCK_LINUX")
        .map(PathBuf::from)
        .ok_or_else(|| {
            "ROOTSTOCK_LINUX is to name a directory with an arm64 kernel, Image-16k".to_owned()
        })
}

/// A cpio archive as Linux unpacks it at its start ("newc").
#[derive(Clone, Default)]
struct Archive(Vec<u8>);

impl Archive {
    /// The console, `/dev/null`, and `program` as `/init`.
    fn of(program: &[u8]) -> Archive {
        const DEVICE: u32 = 0o020_666;
        let mut archive = Archive::default();
        archive.directory("dev");
        archive.add("dev/console", DEVICE, [5, 1], &[]);
        archive.add("dev/null", DEVICE, [1, 3], &[]);
        archive.file("init", program);
        archive
    }

    fn directory(&mut self, name: &str) {
        self.add(name, 0o040_755, [0, 0], &[]);
    }

    /// One in which everyone may make files.
    fn directory_of_all(&mut self, name: &str) {
        self.add(name, 0o041_777, [0, 0], &[]);
    }

    fn file(&mut self, name: &str, content: &[u8]) {
        self.add(name, 0o100_755, [0, 0], content);
    }

    fn link(&mut self, name: &str, to: &str) {
        self.add(name, 0o120_777, [0, 0], to.as_bytes());
    }

    /// The directory `from` of this machine, as `name`, with all that is in it.
    fn tree(&mut self, name: &str, from: &Path) -> Result<(), String> {
        let failed = |error: std::io::Error| format!("{}: {error}", from.display());
        self.directory(name);
        let mut entries: Vec<_> = fs::read_dir(from)
            .and_then(Iterator::collect::<Result<_, _>>)
            .map_err(failed)?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = format!("{name}/{}", entry.file_name().to_string_lossy());
            if entry.file_type().map_err(failed)?.is_dir() {
                self.tree(&name, &entry.path())?;
            } else {
                self.file(&name, &read(&entry.path())?);
            }
        }
        Ok(())
    }

    fn add(&mut self, name: &str, mode: u32, device: [u32; 2], content: &[u8]) {
        let bytes = &mut self.0;
        bytes.extend(b"070701");
        let [major, minor] = device;
        // Its number, mode, owner, group, links and time; its size; the device it is on, and the one it is;
        // the length of its name with the zero, and no sum.
        let name_size = name.len() as u32 + 1;
        let size = content.len() as u32;
        for field in [0, mode, 0, 0, 1, 0, size, 0, 0, major, minor, name_size, 0] {
            bytes.extend(format!("{field:08x}").bytes());
        }
        bytes.extend(name.bytes());
        bytes.push(0);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes.extend(content);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
    }

    fn finish(mut self) -> Vec<u8> {
        self.add("TRAILER!!!", 0, [0, 0], &[]);
        self.0
    }
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::{Archive, longest_sum};

    #[test]
    fn a_programs_sum_is_the_one_of_the_most_time() {
        let log = "counts: 9000 ms on all vCPUs together, 60 MiB of heap left
counts:  80 % half of it
another line
counts: 11000 ms on all vCPUs together, 60 MiB of heap left
counts:  90 % the program
counts:  10 % and the rest
counts: 16 ms on all vCPUs together, 60 MiB of heap left
counts:  43 % switching off
";
        let sum = [
            "counts: 11000 ms on all vCPUs together, 60 MiB of heap left",
            "counts:  90 % the program",
            "counts:  10 % and the rest",
        ];
        assert_eq!(longest_sum(log), sum);
        assert!(longest_sum("nothing").is_empty());
    }

    #[test]
    fn an_archive_has_every_file_at_a_multiple_of_4() {
        let archive = Archive::of(b"program").finish();
        let at = |text: &[u8]| archive.windows(text.len()).position(|bytes| bytes == text);
        assert_eq!(at(b"070701"), Some(0));
        assert_eq!(at(b"program").map(|at| at % 4), Some(0));
        assert_eq!(archive.len() % 4, 0);
        // The console's numbers, 5 and 1, and the 12 bytes of its name.
        assert!(at(b"00000005000000010000000c00000000dev/console\0").is_some());
    }
}
