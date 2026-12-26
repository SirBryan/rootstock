//! ARM guests in the machine: `cargo xtask vm` builds the monitor and the programs of `bare`, and runs these.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[cfg(test)]
mod tests {
    use abi::Span;
    use bare::{LOAD, PROGRAMS, Program, RAM, RAM_LEN, differences};
    use run_vm::{End, Linux, Machine, flat};
    use std::fmt::Write;
    use std::iter::repeat;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// Programs of which the monitor cannot do everything yet. Where each stops is told, and is no failure.
    const NOT_YET: &[&str] = &[];

    /// What is in the lines in which the monitor differs on purpose (docs/plan.md, section 6): the stack
    /// pointer's alignment is not checked, nor an address's while the MMU is off, and programs may always
    /// zero blocks and read the counter.
    const KNOWN: &[&str] = &[
        "a misaligned sp_el0, ldr",
        "with sp misaligned",
        "ldr q0, [x0] at 8",
        "el0 dc zva",
        "el0 cntvct_el0",
    ];

    /// What is in the lines that may say "ok" where the chip has an alignment fault: in a device's memory,
    /// under SCTLR_EL1.A, and for an ordered access over the edge of 16 bytes.
    const UNALIGNED: &[&str] = &[
        "device: ldr",
        "checked: ldr",
        "  el0 ldr",
        "  ldp x at 4",
        "  dc zva",
        "  ldar over 16 bytes",
    ];

    /// The chip's answer, with "ok" for each alignment fault that `given` may do without.
    fn excused(answer: &str, given: &str) -> String {
        let mut given = given.lines();
        let mut text = String::new();
        for line in answer.lines() {
            let got = given.next().unwrap_or_default();
            let may = UNALIGNED.iter().any(|known| line.contains(known));
            for (word, got) in line.split(' ').zip(got.split(' ').chain(repeat(""))) {
                // The syndrome of a data abort, of a load or of a store.
                let unaligned = matches!(word, "96000021" | "96000061" | "92000021");
                text += if may && unaligned && got == "ok" {
                    got
                } else {
                    word
                };
                text.push(' ');
            }
            text.pop();
            text.push('\n');
        }
        text
    }

    fn compared(text: &str) -> String {
        text.split_inclusive('\n')
            .filter(|line| {
                !line.starts_with('#') && !KNOWN.iter().any(|known| line.contains(known))
            })
            .collect()
    }

    fn file(variable: &str) -> Vec<u8> {
        let path = std::env::var_os(variable).expect("run this by `cargo xtask vm`");
        std::fs::read(path).unwrap()
    }

    /// Where a program's run is not what the chip's was, as text.
    fn run(monitor: &[u8], programs: &[u8], number: usize, program: &Program) -> Option<String> {
        let mut machine = Machine::new(monitor.to_vec());
        machine.cpus = program.cpus;
        machine.ram = Span {
            at: RAM,
            len: RAM_LEN,
        };
        machine.load.push((LOAD, programs.to_vec()));
        machine.arm_entry = LOAD;
        machine.arm_x0 = number as u64;
        machine.limit = Duration::from_secs(60);
        let outcome = machine.run().unwrap();
        let mut text = String::new();
        let given = compared(&outcome.console);
        let expected = excused(&compared(program.answer), &given);
        if let Some(difference) = differences(&expected, &given) {
            writeln!(text, "{difference}").unwrap();
        }
        if outcome.end != End::Off {
            writeln!(
                text,
                "ended by {:?}\n{}{}",
                outcome.end, outcome.log, outcome.cpus
            )
            .unwrap();
        }
        println!("{}: {:?}", program.name, outcome.took);
        (!text.is_empty()).then_some(text)
    }

    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn bare_programs_see_what_they_see_on_a_real_chip() {
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let programs = file("ROOTSTOCK_BARE");
        let mut failed = Vec::new();
        for (number, program) in PROGRAMS.iter().enumerate() {
            let name = program.name;
            match (
                run(&monitor, &programs, number, program),
                NOT_YET.contains(&name),
            ) {
                (None, false) => (),
                (None, true) => println!("{name} is right now: take it off the list"),
                (Some(why), true) => println!("{name}, not yet:\n{why}"),
                (Some(why), false) => {
                    println!("{name} FAILED:\n{why}");
                    failed.push(name);
                }
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// The kernels (`Image-*`) of the directory `ROOTSTOCK_LINUX`, which is not part of the repository, and
    /// its `initramfs.cpio`. `None` if the variable names none, which `cargo xtask vm` says at its end.
    fn linux() -> Option<(Vec<PathBuf>, Vec<u8>)> {
        let Some(directory) = std::env::var_os("ROOTSTOCK_LINUX") else {
            println!("ROOTSTOCK_LINUX names no directory: nothing was tested");
            return None;
        };
        let directory = PathBuf::from(directory);
        let initramfs = std::fs::read(directory.join("initramfs.cpio")).unwrap();
        let files = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path());
        let is_kernel = |path: &PathBuf| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("Image-")
        };
        let mut kernels: Vec<_> = files.filter(is_kernel).collect();
        kernels.sort();
        assert!(!kernels.is_empty(), "no kernel in {}", directory.display());
        Some((kernels, initramfs))
    }

    fn number(variable: &str, otherwise: u32) -> u32 {
        std::env::var(variable).map_or(otherwise, |n| n.parse().unwrap())
    }

    /// The numbers of vCPUs that `ROOTSTOCK_LINUX_CPUS` lists, as in `1,4`.
    fn cpus(otherwise: &str) -> Vec<u32> {
        let list = std::env::var("ROOTSTOCK_LINUX_CPUS").unwrap_or_else(|_| otherwise.into());
        list.split(',').map(|n| n.parse().unwrap()).collect()
    }

    /// Each kernel with each number of vCPUs.
    fn each(kernels: &[PathBuf], cpus: &[u32]) -> Vec<(PathBuf, u32)> {
        let with = |kernel: &PathBuf| {
            cpus.iter()
                .map(|&n| (kernel.clone(), n))
                .collect::<Vec<_>>()
        };
        kernels.iter().flat_map(with).collect()
    }

    /// A machine that starts `kernel`.
    fn start(
        monitor: &[u8],
        (kernel, cpus): &(PathBuf, u32),
        initramfs: &[u8],
        more: &str,
    ) -> Machine<'static> {
        let mut machine = Machine::new(monitor.to_vec());
        machine.cpus = *cpus;
        machine.limit = Duration::from_secs(100);
        let linux = Linux {
            kernel: std::fs::read(kernel).unwrap(),
            initramfs: initramfs.to_vec(),
            command_line: format!("console=ttyAMA0 earlycon panic=-1{more}"),
        };
        machine.boot(linux)
    }

    /// Waits for the line that the first programs of the initramfs end with.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and ROOTSTOCK_LINUX: cargo xtask vm"]
    fn linux_runs_its_tests_and_switches_itself_off() {
        let Some((kernels, initramfs)) = linux() else {
            return;
        };
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let mut failed = Vec::new();
        for guest in each(&kernels, &cpus("1")) {
            let machine = start(&monitor, &guest, &initramfs, "");
            let outcome = machine.listen(|line, _| println!("{line}")).run().unwrap();
            println!(
                "{}, vCPUs: {}: {:?} after {:?}",
                guest.0.display(),
                guest.1,
                outcome.end,
                outcome.took
            );
            // What a monitor with its feature `counts` tells.
            let counts = outcome.log.lines().filter(|line| line.contains("counts: "));
            counts.for_each(|line| println!("{line}"));
            if outcome.end != End::Off || !outcome.console.contains("guest: all is well") {
                println!("{}\n{}", outcome.log, outcome.cpus);
                failed.push(guest);
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// Types a command to the shell of the initramfs, and reads the answer. `ROOTSTOCK_LINUX_STARTS` says how
    /// often each kernel starts with each number of vCPUs; what one that fails has said is shown.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and ROOTSTOCK_LINUX: cargo xtask vm"]
    fn linux_starts_to_a_shell_that_answers() {
        let Some((kernels, initramfs)) = linux() else {
            return;
        };
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let starts = number("ROOTSTOCK_LINUX_STARTS", 1);
        let mut failed = 0;
        for guest in each(&kernels, &cpus("1,4")) {
            let name = format!("{}, vCPUs: {}", guest.0.display(), guest.1);
            let mut times = Vec::new();
            for n in 1..=starts {
                let machine = start(&monitor, &guest, &initramfs, " guest.shell");
                let began = Instant::now();
                let (mut asked, mut answered) = (None, None);
                let listening = machine.listen(|line, control| match line {
                    "guest: shell" => {
                        asked = Some(began.elapsed());
                        control.send(b"echo $((6 * 7))\rexit\r").unwrap();
                    }
                    "42" => answered = Some(began.elapsed()),
                    _ => (),
                });
                let outcome = listening.run().unwrap();
                match answered {
                    Some(time) if outcome.end == End::Off => {
                        println!(
                            "{name}, start {n}: a shell after {asked:.2?}, its answer after {time:.2?}"
                        );
                        times.push(time);
                    }
                    _ => {
                        failed += 1;
                        println!(
                            "{name}, start {n} FAILED: {:?} after {:?}\n{}\n{}\n{}",
                            outcome.end, outcome.took, outcome.console, outcome.log, outcome.cpus
                        );
                    }
                }
            }
            times.sort();
            if let (Some(first), Some(last)) = (times.first(), times.last()) {
                let middle = times[times.len() / 2];
                println!(
                    "{name}: {} of {starts} starts, {first:?} to {last:?}, middle {middle:?}",
                    times.len()
                );
            }
        }
        assert_eq!(failed, 0, "starts failed");
    }
}
