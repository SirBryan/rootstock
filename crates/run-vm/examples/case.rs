//! Runs the measuring programs of [`bare`] on one or more monitors, by turns: `case PROGRAMS [--counts | --small-pages] MONITOR... -- [NAME...]`.
//! `cargo xtask case` builds the files and starts this. With `--counts`, ROOTSTOCK_TIMELINE=FILE leaves what each vCPU did when in
//! FILE-NAME, one for each case: the form is in the monitor's `timeline.rs`.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod on_kvm {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::time::Duration;

    use abi::Span;
    use bare::{CASES, Case, FAR, FAR_LEN, LOAD, PROGRAMS, RAM};
    use run_vm::{End, Machine, flat};

    type Error = Box<dyn std::error::Error>;

    const TURNS: usize = 5;

    /// Counted in every turn.
    const ALWAYS: [(&str, u64); 2] = [("cycles", 0x76), ("instrs", 0xc0)];
    /// A guest has five counters, so each of these is counted in one turn of the five. By AMD's numbers, with what
    /// [`Machine::count`] says of them.
    const BY_TURNS: [[(&str, u64); 3]; TURNS] = [
        // Slots for operations that nothing came for from the front end; branches that the decoder had to find, as nothing
        // foretold them; and those foretold wrongly.
        [
            ("no code", 0x1_0000_01a0),
            ("unseen", 0x91),
            ("wrong", 0xc3),
        ],
        // Of the wrong ones, returns and jumps to an address in a register or in memory. All that were taken.
        [("wrong ret", 0xc9), ("wrong ind", 0xca), ("taken", 0xc4)],
        // Code that wasn't in the cache of decoded operations, in L1 and in L2.
        [
            ("no opc", 0x2_0000_048f),
            ("no L1i", 0x1_0000_188e),
            ("no L2i", 0x0164),
        ],
        // Code whose address only the second TLB had, or none; and data whose address none had.
        [("TLB2 i", 0x84), ("walk i", 0x0f85), ("walk d", 0xf045)],
        // Data that wasn't in L1; loads that had to wait for a store that overlaps; and cycles in which nothing was retired.
        [("no L1d", 0x5f43), ("overlap", 0x0224), ("idle", 0x1bd6)],
    ];

    pub(super) fn main() -> Result<(), Error> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let at = args.iter().position(|&arg| arg == "--");
        let (files, names) = args.split_at(at.unwrap_or(args.len()));
        let names = names.get(1..).unwrap_or_default();
        let (programs, monitors, counts, small) = match files {
            [programs, "--counts", monitors @ ..] => (programs, monitors, true, false),
            [programs, "--small-pages", monitors @ ..] => (programs, monitors, false, true),
            [programs, monitors @ ..] => (programs, monitors, false, false),
            [] => {
                return Err(
                    "usage: case PROGRAMS [--counts | --small-pages] MONITOR... -- [NAME...]"
                        .into(),
                );
            }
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
                        let place = Place {
                            monitor,
                            small_pages: false,
                        };
                        let told = run(place, &programs, number, case, &[])?;
                        if let Some(file) = std::env::var_os("ROOTSTOCK_TIMELINE") {
                            let file = format!("{}-{}", file.display(), case.name);
                            std::fs::write(file, &told.timeline)?;
                        }
                        let Told { console, log, .. } = told;
                        let counts = log.lines().filter(|line| line.contains("counts: "));
                        println!("{file}\n{console}{}", counts.collect::<Vec<_>>().join("\n"));
                    }
                } else {
                    let sizes: &[bool] = if small { &[true, false] } else { &[false] };
                    let (names, places): (Vec<_>, Vec<_>) = monitors
                        .iter()
                        .zip(&loaded)
                        .flat_map(|(file, monitor)| {
                            sizes.iter().map(move |&small_pages| {
                                let pages = if small_pages { ", small pages" } else { "" };
                                let place = Place {
                                    monitor,
                                    small_pages,
                                };
                                (format!("{file}{pages}"), place)
                            })
                        })
                        .unzip();
                    compare(&names, &places, |place, events| {
                        run(place, &programs, number, case, events)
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

    /// Where a case runs.
    #[derive(Clone, Copy)]
    struct Place<'a> {
        monitor: &'a [u8],
        /// The host has only small ones for the ARM memory.
        small_pages: bool,
    }

    struct Told {
        console: String,
        log: String,
        timeline: Vec<u8>,
        counted: Vec<Counted>,
    }

    /// A part of a case, by the vCPU that told of it.
    struct Counted {
        /// Its place among the parts.
        part: usize,
        times: f64,
        of: Vec<u64>,
    }

    fn run(
        place: Place<'_>,
        programs: &[u8],
        number: usize,
        case: &Case,
        events: &[u64],
    ) -> Result<Told, Error> {
        let (mut since, mut part, mut counted) = (None, 0, Vec::new());
        let mut machine = Machine::new(place.monitor.to_vec()).listen(|line, control| {
            if line.starts_with("begin ") {
                since = control.counts();
            } else if let Some(times) = line.strip_prefix("end ") {
                let now = control.counts();
                if let (Some(before), Some(now), Ok(times)) = (since.take(), now, times.parse()) {
                    let of = now.iter().zip(before);
                    counted.push(Counted {
                        part,
                        times,
                        of: of.map(|(now, before)| now.wrapping_sub(before)).collect(),
                    });
                }
                part += 1;
            }
        });
        machine.count = events.to_vec();
        machine.cpus = case.cpus;
        machine.small_pages = place.small_pages;
        machine.ram = Span {
            at: RAM,
            len: FAR + FAR_LEN - RAM,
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
        Ok(Told {
            console: outcome.console,
            log: outcome.log,
            timeline: outcome.timeline,
            counted,
        })
    }

    /// The places take turns, and the middle of each one's turns counts.
    fn compare(
        files: &[String],
        places: &[Place<'_>],
        run: impl Fn(Place<'_>, &[u64]) -> Result<Told, Error>,
    ) -> Result<(), Error> {
        let (mut names, mut times) = (Vec::new(), BTreeMap::new());
        let mut counts = Counts::default();
        for some in BY_TURNS {
            let events = [&ALWAYS[..], &some].concat();
            let numbers: Vec<_> = events.iter().map(|(_, number)| *number).collect();
            for (which, &place) in places.iter().enumerate() {
                let Told {
                    console, counted, ..
                } = run(place, &numbers)?;
                for part in counted {
                    let its = counts.entry((part.part, which)).or_default();
                    for ((name, _), count) in events.iter().zip(part.of) {
                        let each = count as f64 / part.times;
                        its.entry(name).or_default().push(each);
                    }
                }
                let marks = ["begin ", "end "];
                for line in console
                    .lines()
                    .filter(|line| !marks.iter().any(|mark| line.starts_with(mark)))
                {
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
        for name in &names {
            print!("  {name:56}");
            let mut first = None;
            for which in 0..places.len() {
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
        tell_counts(&names, &counts);
        Ok(())
    }

    /// For each time that something was done, by the part, the monitor and the name of what was counted.
    type Counts = BTreeMap<(usize, usize), BTreeMap<&'static str, Vec<f64>>>;

    /// What the CPU counted, below the times.
    fn tell_counts(names: &[String], counts: &Counts) {
        if counts.is_empty() {
            println!("  This KVM gives a guest no counters, or none that are like AMD's.");
            return;
        }
        let events = ALWAYS.iter().chain(BY_TURNS.iter().flatten());
        let columns: Vec<_> = events.map(|(name, _)| *name).collect();
        print!("  {:40}", "what the CPU counted, for each");
        for name in &columns {
            print!(" {name:>9}");
        }
        println!();
        for (&(part, which), its) in counts {
            let name = names.get(part).map_or("", String::as_str);
            let name: String = name.chars().take(36).collect();
            print!("  {:40}", format!("{}: {name}", which + 1));
            for column in &columns {
                let mut all = its.get(column).cloned().unwrap_or_default();
                all.sort_by(f64::total_cmp);
                match all.get(all.len() / 2) {
                    Some(&middle) => {
                        let digits = if middle < 100.0 { 2 } else { 0 };
                        print!(" {middle:>9.digits$}");
                    }
                    None => print!(" {:>9}", "-"),
                }
            }
            println!();
        }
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
