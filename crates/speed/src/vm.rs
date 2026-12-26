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
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use run_vm::{End, Linux, Machine, Outcome, flat};
use speed::PROGRAMS;

use crate::host::{child, mean};

/// Turns of all three.
const TURNS: u32 = 5;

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
fn load() -> String {
    fs::read_to_string("/proc/loadavg")
        .map_or_else(|_| "unknown".to_owned(), |text| text.trim().to_owned())
}

/// The nanoseconds of one time of each program whose time is the kernel's. `small` has them for this CPU.
pub(crate) fn kernels(file: &str, small: &str, names: &[&str]) -> Result<(), String> {
    /// The machines' vCPUs: what the largest program needs.
    const CPUS: u32 = 4;
    let list = run_here(small, &["--list"])?;
    let programs: Vec<(&str, &str)> = list
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(name, _)| names.is_empty() || names.contains(name))
        .collect();
    let names: Vec<&str> = programs.iter().map(|(name, _)| *name).collect();
    let ours = Files::find(file, CPUS)?;
    let other = Ordinary::find(small, |_| Ok(()))?;
    let mut best: BTreeMap<String, Best> = BTreeMap::new();
    println!("load before: {}", load());
    for _ in 0..TURNS {
        let mut here = Said::new();
        for name in &names {
            here.extend(said(&run_here(small, &[name])?));
        }
        let ordinary = match &other {
            Some(other) => said(&other.run(&names, CPUS)?),
            None => Said::new(),
        };
        let places = [here, ordinary, said(&ours.run(&names)?)];
        for (place, said) in places.iter().enumerate() {
            for (name, (times, nanoseconds)) in said {
                let times: u64 = times.parse().map_err(|_| format!("{name}: {times}"))?;
                let least = best.entry(name.clone()).or_insert([u64::MAX; 3]);
                least[place] = least[place].min(nanoseconds / times.max(1));
            }
        }
    }
    println!("load after:  {}", load());
    println!("least of {TURNS}, ns each:  here    KVM guest         VM   VM/here  VM/guest");
    for (name, each) in programs {
        let Some([here, guest, vm]) = best.get(name) else {
            continue;
        };
        let number = |n: &u64| shown(*n, |n| n.to_string());
        let times = |n: &u64| shown(*n, |n| format!("{:.1}", *vm as f64 / n.max(1) as f64));
        let what = each.split_once(' ').map_or("", |(_, what)| what);
        println!(
            "{name:<10} {:>16} {:>12} {:>10} {:>9} {:>9}   {what}",
            number(here),
            number(guest),
            number(vm),
            times(here),
            times(guest)
        );
    }
    Ok(())
}

/// Whole programs and what they are to do: `lines` is a file with a line for each, and `data` the directory
/// that they run in, with those of this CPU in `x86_64` and those of the ARM system in `aarch64`.
pub(crate) fn whole(file: &str, small: &str, lines: &str, data: &str) -> Result<(), String> {
    const HERE: &str = "x86_64";
    const THERE: &str = "aarch64";
    /// Memory of the machines: the archive is in it twice while they start.
    const MIB: u64 = 1024;
    let more = |programs: &'static str| {
        move |archive: &mut Archive| {
            archive.file("loads", &read(lines.as_ref())?);
            archive.directory("proc");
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
    };
    let mut ours = Files::find(file, 1)?;
    ours.mib = MIB;
    ours.archive = {
        let mut archive = Archive::of(&read(file.as_ref())?);
        more(THERE)(&mut archive)?;
        archive.finish()
    };
    let mut other = Ordinary::find(small, more(HERE))?;
    if let Some(other) = &mut other {
        other.mib = MIB;
    }
    let out = format!("{small}.out");
    let (lines, here) = (full(lines)?, format!("{HERE}/"));
    let mut best: BTreeMap<String, Best> = BTreeMap::new();
    let mut outputs = BTreeMap::new();
    println!("load before: {}", load());
    for _ in 0..TURNS {
        let here = run_here(small, &["--whole", &lines, data, &here, &out])?;
        let ordinary = match &other {
            Some(other) => other.run(&["--whole"], 1)?,
            None => String::new(),
        };
        let places = [here, ordinary, ours.run(&["--whole"])?];
        for (place, text) in places.iter().enumerate() {
            let place_of = ["here", "in the ordinary machine", "on the monitor"][place];
            for (name, nanoseconds, output) in
                times(text).map_err(|why| format!("{why}, {place_of}"))?
            {
                // The first is from here.
                let right = outputs
                    .entry(name.clone())
                    .or_insert_with(|| output.clone());
                if *right != output {
                    return Err(format!("WRONG: {name} wrote something else {place_of}"));
                }
                let least = best.entry(name).or_insert([u64::MAX; 3]);
                least[place] = least[place].min(nanoseconds);
            }
        }
    }
    println!("load after:  {}", load());
    println!("least of {TURNS}, ms:      here    KVM guest         VM   of here   of guest");
    let mut shares = [Vec::new(), Vec::new()];
    for (name, [here, guest, vm]) in best {
        for (all, n) in shares.iter_mut().zip([here, guest]) {
            all.push(n as f64 / vm as f64);
        }
        let number = |n: u64| shown(n, |n| format!("{:.0}", n as f64 / 1e6));
        let share = |n: u64| shown(n, |n| format!("{:.1} %", n as f64 / vm as f64 * 100.0));
        println!(
            "{name:<10} {:>16} {:>12} {:>10} {:>9} {:>10}",
            number(here),
            number(guest),
            number(vm),
            share(here),
            share(guest)
        );
    }
    let [of_here, of_guest] = shares.each_ref().map(|shares| mean(shares));
    print!("geometric mean {:35} {of_here:9.1} %", "");
    if other.is_some() {
        print!(" {of_guest:8.1} %");
    }
    println!("\nEvery output was the same in all places, but for times.");
    Ok(())
}

/// The lines `time NAME NANOSECONDS STATUS CHECKSUM`, but for the status, which is to be 0.
fn times(text: &str) -> Result<Vec<(String, u64, String)>, String> {
    let mut times = Vec::new();
    for line in text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("time "))
    {
        let words: Vec<&str> = line.split(' ').collect();
        match words[..] {
            [name, nanoseconds, "0", output] => {
                let nanoseconds = nanoseconds.parse().map_err(|_| line.to_owned())?;
                times.push((name.to_owned(), nanoseconds, output.to_owned()));
            }
            _ => return Err(format!("a load failed: {line}\n{text}")),
        }
    }
    Ok(times)
}

/// A number that is [`u64::MAX`] is none.
fn shown(n: u64, how: impl FnOnce(u64) -> String) -> String {
    if n == u64::MAX {
        "-".to_owned()
    } else {
        how(n)
    }
}

/// Where the time of one of those programs goes, as a monitor with its feature `counts` tells.
pub(crate) fn account(file: &str, small: &str, name: &str) -> Result<(), String> {
    let list = run_here(small, &["--list"])?;
    let found = |line: &&str| line.split(' ').next() == Some(name);
    let line = list.lines().find(found);
    let line = line.ok_or_else(|| format!("no program {name}; there are\n{list}"))?;
    let cpus = line.split(' ').nth(1).and_then(|cpus| cpus.parse().ok());
    let machine = Files::find(file, cpus.ok_or("how many CPUs?")?)?;
    let outcome = machine.start(&[&format!("+{name}")])?;
    let said = said(&outcome.console);
    let (times, nanoseconds) = said
        .get(name)
        .ok_or_else(|| format!("{name} said nothing\n{}\n{}", outcome.console, outcome.log))?;
    println!("{name}, {times} times in {nanoseconds} ns, load {}", load());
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
    let output = Command::new(small)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("{small}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{} in this machine: {}",
            arguments.join(" "),
            output.status
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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

    /// What the programs of these names say.
    fn run(&self, names: &[&str], cpus: u32) -> Result<String, String> {
        let output = Command::new("qemu-system-x86_64")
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
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("qemu-system-x86_64: {error}"))?;
        let text = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || text.lines().count() < names.len() {
            let errors = String::from_utf8_lossy(&output.stderr);
            return Err(format!("the ordinary machine said\n{text}\n{errors}"));
        }
        Ok(text.into_owned())
    }
}

/// What a machine is made of.
struct Files {
    monitor: Vec<u8>,
    kernel: Vec<u8>,
    archive: Vec<u8>,
    cpus: u32,
    mib: u64,
}

impl Files {
    fn find(file: &str, cpus: u32) -> Result<Files, String> {
        let monitor = env::var_os("ROOTSTOCK_MONITOR")
            .ok_or("ROOTSTOCK_MONITOR is to name the monitor, as cargo xtask speed does")?;
        Ok(Files {
            monitor: flat(&read(monitor.as_ref())?).map_err(|error| error.to_string())?,
            kernel: read(&kernels_at()?.join("Image-16k"))?,
            archive: Archive::of(&read(file.as_ref())?).finish(),
            cpus,
            mib: MEMORY,
        })
    }

    /// What the programs of these names say.
    fn run(&self, names: &[&str]) -> Result<String, String> {
        Ok(self.start(names)?.console)
    }

    fn start(&self, names: &[&str]) -> Result<Outcome, String> {
        let mut machine = Machine::new(self.monitor.clone());
        machine.cpus = self.cpus;
        machine.ram.len = self.mib << 20;
        machine.limit = Duration::from_secs(300);
        let linux = Linux {
            kernel: self.kernel.clone(),
            initramfs: self.archive.clone(),
            command_line: format!("console=ttyAMA0 quiet panic=-1 -- {}", names.join(" ")),
        };
        let outcome = machine.boot(linux).run();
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
    use super::Archive;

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
