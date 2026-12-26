//! Real programs beside themselves: each load of a list run as this CPU's own code and by `run-user`,
//! once with nothing translated yet and once with the translations of an earlier run.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use std::{env, mem, process};

use crate::count::{CYCLES, Counter, INSTRUCTIONS};

/// Runs of each side.
const TURNS: u32 = 5;
/// All that a load finds in its environment.
const ENVIRONMENT: [&str; 6] = [
    "HOME=/",
    "LC_ALL=C",
    "PYTHONDONTWRITEBYTECODE=1",
    "PYTHONHASHSEED=1",
    "PYTHONHOME=python",
    "TZ=UTC0",
];

/// A line of the list: a name, a program, and its arguments.
pub(crate) struct Load {
    pub(crate) name: String,
    pub(crate) arguments: Vec<String>,
}

/// The loads of the list at `path` that `names` has, or all of them.
fn listed(path: &str, names: &[&str]) -> Result<Vec<Load>, String> {
    let list = fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    let load = |line: &str| {
        let mut words = line.split_whitespace().map(str::to_owned);
        Some(Load {
            name: words.next()?,
            arguments: words.collect(),
        })
    };
    let wanted = |load: &Load| names.is_empty() || names.contains(&load.name.as_str());
    Ok(list.lines().filter_map(load).filter(wanted).collect())
}

/// Where a load's program is, for a CPU.
fn program(cpu: &str, load: &Load) -> PathBuf {
    Path::new(cpu).join(load.arguments.first().map_or("", String::as_str))
}

#[derive(Clone, Copy)]
struct Took {
    nanoseconds: u64,
    /// Of it, the kernel's part, over all threads.
    kernel: u64,
    cycles: u64,
    instructions: u64,
}

impl Took {
    /// The least of each.
    fn best(self, other: Took) -> Took {
        Took {
            nanoseconds: self.nanoseconds.min(other.nanoseconds),
            kernel: self.kernel.min(other.kernel),
            cycles: self.cycles.min(other.cycles),
            instructions: self.instructions.min(other.instructions),
        }
    }
}

/// The time this process's children have spent in the kernel.
fn kernel_time() -> u64 {
    // SAFETY: a structure of numbers.
    let mut usage: libc::rusage = unsafe { mem::zeroed() };
    // SAFETY: it writes the structure, and has no other effect.
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &raw mut usage) };
    usage.ru_stime.tv_sec as u64 * 1_000_000_000 + usage.ru_stime.tv_usec as u64 * 1000
}

/// Runs a command in `directory`, with its output in the file `to`.
fn timed(mut command: Command, directory: &str, to: &Path) -> Result<Took, String> {
    let shown = |error: io::Error| error.to_string();
    let environment = ENVIRONMENT.iter().filter_map(|entry| entry.split_once('='));
    command
        .current_dir(directory)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(File::create(to).map_err(shown)?);
    let mut counters = [CYCLES, INSTRUCTIONS].map(Counter::of_children);
    let kernel = kernel_time();
    let start = Instant::now();
    let status = command.status().map_err(shown)?;
    let nanoseconds = start.elapsed().as_nanos() as u64;
    let [cycles, instructions] = counters
        .each_mut()
        .map(|counter| counter.read().unwrap_or(0));
    if !status.success() {
        return Err(format!("{status}"));
    }
    Ok(Took {
        nanoseconds,
        kernel: kernel_time() - kernel,
        cycles,
        instructions,
    })
}

/// Output without the words that are times, as `0.031s`.
fn without_times(output: &[u8]) -> Vec<&[u8]> {
    let is_time = |word: &[u8]| {
        word.strip_suffix(b"s").is_some_and(|number| {
            number.contains(&b'.')
                && number
                    .iter()
                    .all(|byte| byte.is_ascii_digit() || *byte == b'.')
        })
    };
    output
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|word| !is_time(word))
        .collect()
}

/// The best runs: natively, with nothing translated yet, and with everything.
fn turns(directory: &str, run_user: &str, load: &Load, room: &Path) -> Result<[Took; 3], String> {
    let [expected, output, store] = ["expected", "output", "store"].map(|name| room.join(name));
    let translated = |stored: bool| {
        let mut command = Command::new(run_user);
        if stored {
            command.arg("--store").arg(&store);
        }
        command.arg(program("aarch64", load));
        command.args(&load.arguments[1..]);
        timed(command, directory, &output)
    };
    let native = || {
        let mut command = Command::new(program("x86_64", load));
        command.args(&load.arguments[1..]);
        timed(command, directory, &expected)
    };
    let _ = fs::remove_file(&store);
    native()?;
    translated(true)?;
    let read = |path| fs::read(path).map_err(|error: io::Error| error.to_string());
    let mut best: Option<[Took; 3]> = None;
    for _ in 0..TURNS {
        let native = native()?;
        let expected = read(&expected)?;
        let mut ours = [native; 2];
        for (took, stored) in ours.iter_mut().zip([false, true]) {
            *took = translated(stored)?;
            if without_times(&read(&output)?) != without_times(&expected) {
                return Err("WRONG: another output than natively".to_owned());
            }
        }
        let now = [native, ours[0], ours[1]];
        best = Some(best.map_or(now, |mut best| {
            for (best, now) in best.iter_mut().zip(now) {
                *best = best.best(now);
            }
            best
        }));
    }
    best.ok_or_else(|| "never run".to_owned())
}

pub(crate) fn compare(
    directory: &str,
    list: &str,
    run_user: &str,
    names: &[&str],
) -> Result<(), String> {
    let load_now = || {
        let load = fs::read_to_string("/proc/loadavg").unwrap_or_default();
        load.split(' ').next().unwrap_or("?").to_owned()
    };
    let room = env::temp_dir().join(format!("speed-loads-{}", process::id()));
    fs::create_dir(&room).map_err(|error| format!("{}: {error}", room.display()))?;
    println!(
        "best of {TURNS}: ms in all, and of it in the kernel; cold: nothing translated yet; warm: from the store"
    );
    println!(
        "load         native          cold            warm         % of native   cycles instructions  machine"
    );
    println!(
        "                                                         cold   warm     warm         warm     load"
    );
    let mut shares = [Vec::new(), Vec::new(), Vec::new()];
    for load in listed(list, names)? {
        let [native, cold, warm] = match turns(directory, run_user, &load, &room) {
            Ok(best) => best,
            Err(error) => {
                println!("{:<8} {error}", load.name);
                continue;
            }
        };
        let ms = |nanoseconds: u64| nanoseconds as f64 / 1e6;
        let of = |a: u64, b: u64| a as f64 / b as f64;
        let share = [
            of(native.nanoseconds, cold.nanoseconds),
            of(native.nanoseconds, warm.nanoseconds),
            of(native.cycles, warm.cycles),
        ];
        for (all, share) in shares.iter_mut().zip(share) {
            all.push(share);
        }
        print!("{:<8}", load.name);
        for took in [native, cold, warm] {
            print!(" {:7.0} {:6.0} ", ms(took.nanoseconds), ms(took.kernel));
        }
        println!(
            " {:6.1} {:6.1}   {:6.1}         {:4.2} {:>8}",
            100.0 * share[0],
            100.0 * share[1],
            100.0 * share[2],
            of(warm.instructions, native.instructions),
            load_now(),
        );
    }
    let [cold, warm, cycles] = shares.map(|shares| {
        let sum: f64 = shares.iter().map(|share: &f64| share.ln()).sum();
        100.0 * (sum / shares.len() as f64).exp()
    });
    println!(
        "geometric mean {:42} {cold:6.1} {warm:6.1}   {cycles:6.1}",
        ""
    );
    let _ = fs::remove_dir_all(&room);
    Ok(())
}

/// Shows where the time of one goes that is translated here.
pub(crate) fn hot(directory: &str, list: &str, name: &str) -> Result<(), String> {
    let load = listed(list, &[name])?.pop();
    let load = load.ok_or_else(|| format!("no load {name}"))?;
    env::set_current_dir(directory).map_err(|error| format!("{directory}: {error}"))?;
    let file = program("aarch64", &load);
    let file = file.to_str().ok_or("a name that is not text")?;
    let mut arguments = vec![file];
    arguments.extend(load.arguments[1..].iter().map(String::as_str));
    crate::hot::show(file, &arguments, &ENVIRONMENT, 700_001)
}
