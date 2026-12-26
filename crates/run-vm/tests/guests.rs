//! ARM guests in the machine: `cargo xtask vm` builds the monitor and the programs of `bare`, and runs these.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[cfg(test)]
mod tests {
    use abi::Span;
    use bare::{LOAD, PROGRAMS, Program, RAM, RAM_LEN, differences};
    use run_vm::{End, Linux, Machine, flat};
    use std::fmt::Write;
    use std::path::PathBuf;
    use std::time::Duration;

    /// Programs of which the monitor cannot do everything yet. Where each stops is told, and is no failure.
    const NOT_YET: &[&str] = &["paging-16k", "paging-4k", "timers"];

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

    fn compared(text: &str) -> String {
        text.split_inclusive('\n')
            .filter(|line| !KNOWN.iter().any(|known| line.contains(known)))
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
        if let Some(difference) =
            differences(&compared(program.answer), &compared(&outcome.console))
        {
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

    /// Starts each kernel of the directory `ROOTSTOCK_LINUX` (`Image-*`, and `initramfs.cpio`), which
    /// is not part of the repository, and waits for the line its first programs end with.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and ROOTSTOCK_LINUX: cargo xtask vm"]
    fn linux_starts_runs_its_tests_and_switches_itself_off() {
        let Some(directory) = std::env::var_os("ROOTSTOCK_LINUX") else {
            return println!("ROOTSTOCK_LINUX names no directory: nothing was tested");
        };
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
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
        let cpus = std::env::var("ROOTSTOCK_LINUX_CPUS").map_or(1, |n| n.parse().unwrap());
        for kernel in kernels {
            let mut machine = Machine::new(monitor.clone()).listen(|line, _| println!("{line}"));
            machine.cpus = cpus;
            machine.limit = Duration::from_secs(100);
            let linux = Linux {
                kernel: std::fs::read(&kernel).unwrap(),
                initramfs: initramfs.clone(),
                command_line: "console=ttyAMA0 earlycon panic=-1".to_owned(),
            };
            machine.boot(linux).unwrap();
            let outcome = machine.run().unwrap();
            println!(
                "{}: {:?} after {:?}",
                kernel.display(),
                outcome.end,
                outcome.took
            );
            assert_eq!(outcome.end, End::Off, "{}\n{}", outcome.log, outcome.cpus);
            assert!(
                outcome.console.contains("guest: all is well"),
                "{}",
                outcome.log
            );
        }
    }
}
