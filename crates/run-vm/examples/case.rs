//! Runs the measuring programs of [`bare`] on one or more monitors, by turns: `case PROGRAMS [--counts] MONITOR... -- [NAME...]`.
//! `cargo xtask case` builds the files and starts this.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod on_kvm {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::time::Duration;

    use abi::Span;
    use bare::{CASES, Case, LOAD, PROGRAMS, RAM, RAM_LEN};
    use run_vm::{End, Machine, flat};

    type Error = Box<dyn std::error::Error>;

    const TURNS: usize = 5;

    pub(super) fn main() -> Result<(), Error> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let at = args.iter().position(|&arg| arg == "--");
        let (files, names) = args.split_at(at.unwrap_or(args.len()));
        let names = names.get(1..).unwrap_or_default();
        let (programs, monitors, counts) = match files {
            [programs, "--counts", monitors @ ..] => (programs, monitors, true),
            [programs, monitors @ ..] => (programs, monitors, false),
            [] => return Err("usage: case PROGRAMS [--counts] MONITOR... -- [NAME...]".into()),
        };
        let programs = std::fs::read(programs)?;
        let loaded: Vec<_> = monitors
            .iter()
            .map(|file| monitor(file))
            .collect::<Result<_, _>>()?;
        for name in names {
            if !CASES.iter().any(|case| case.name == *name) {
                return Err(format!("there is no case {name}").into());
            }
        }
        for (number, case) in CASES.iter().enumerate() {
            if names.is_empty() || names.contains(&case.name) {
                println!("{}", case.name);
                if counts {
                    for (file, monitor) in monitors.iter().zip(&loaded) {
                        let (console, log) = run(monitor, &programs, number, case)?;
                        let counts = log.lines().filter(|line| line.contains("counts: "));
                        println!("{file}\n{console}{}", counts.collect::<Vec<_>>().join("\n"));
                    }
                } else {
                    compare(monitors, &loaded, |monitor| {
                        run(monitor, &programs, number, case)
                    })?;
                }
            }
        }
        Ok(())
    }

    /// As the linker made it, or flat already.
    fn monitor(file: &str) -> Result<Vec<u8>, Error> {
        let bytes = std::fs::read(Path::new(file)).map_err(|error| format!("{file}: {error}"))?;
        Ok(if bytes.starts_with(b"\x7fELF") {
            flat(&bytes)?
        } else {
            bytes
        })
    }

    /// What the program wrote, and the monitor's log.
    fn run(
        monitor: &[u8],
        programs: &[u8],
        number: usize,
        case: &Case,
    ) -> Result<(String, String), Error> {
        let mut machine = Machine::new(monitor.to_vec());
        machine.cpus = case.cpus;
        machine.ram = Span {
            at: RAM,
            len: RAM_LEN,
        };
        machine.load.push((LOAD, programs.to_vec()));
        machine.arm_entry = LOAD;
        machine.arm_x0 = (PROGRAMS.len() + number) as u64;
        machine.heap = machine.heap.max(256 << 20);
        machine.limit = Duration::from_secs(60);
        let outcome = machine.run()?;
        if outcome.end != End::Off {
            let (end, log, cpus) = (outcome.end, outcome.log, outcome.cpus);
            return Err(format!("ended by {end:?}\n{}\n{log}{cpus}", outcome.console).into());
        }
        Ok((outcome.console, outcome.log))
    }

    /// The monitors take turns, and the middle of each one's turns counts.
    fn compare(
        files: &[&str],
        monitors: &[Vec<u8>],
        run: impl Fn(&[u8]) -> Result<(String, String), Error>,
    ) -> Result<(), Error> {
        let (mut names, mut times) = (Vec::new(), BTreeMap::new());
        for _ in 0..TURNS {
            for (which, monitor) in monitors.iter().enumerate() {
                let (console, _) = run(monitor)?;
                for line in console.lines().filter(|line| !line.starts_with("begin ")) {
                    let Some((name, rest)) = line.rsplit_once(": ") else {
                        println!("  {line}");
                        continue;
                    };
                    let time = rest
                        .split(" ns")
                        .next()
                        .and_then(|time| time.parse::<f64>().ok());
                    let Some(time) = time else {
                        println!("  {line}");
                        continue;
                    };
                    if !names.iter().any(|known| known == name) {
                        names.push(name.to_owned());
                    }
                    let its: &mut Vec<f64> = times.entry((name.to_owned(), which)).or_default();
                    its.push(time);
                }
            }
        }
        if files.len() > 1 {
            for (which, file) in files.iter().enumerate() {
                println!("  {}: {file}", which + 1);
            }
        }
        for name in names {
            print!("  {name:56}");
            let mut first = None;
            for which in 0..monitors.len() {
                let Some(its) = times.get_mut(&(name.clone(), which)) else {
                    print!("{:>36}", "nothing");
                    continue;
                };
                its.sort_by(f64::total_cmp);
                let middle = its[its.len() / 2];
                let (least, most) = (its[0], its[its.len() - 1]);
                let first = *first.get_or_insert(middle);
                print!("{middle:10.1} ns ({least:.1} to {most:.1})");
                if which > 0 {
                    print!(" x{:.2}", middle / first);
                }
            }
            println!();
        }
        Ok(())
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    on_kvm::main()
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    eprintln!("this needs Linux on x86-64");
}
