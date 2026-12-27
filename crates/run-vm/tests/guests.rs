//! ARM guests in the machine: `cargo xtask vm` builds the monitor and the programs of `bare`, and runs these.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[cfg(test)]
mod tests {
    use abi::Span;
    use bare::{CASES, COMPARED, ENGINE, LOAD, PROGRAMS, Program, RAM, RAM_LEN, differences};
    use run_vm::{Control, End, Linux, Machine, Outcome, flat};
    use std::fmt::Write;
    use std::iter::repeat;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// Programs of which the monitor cannot do everything yet. Where each stops is told, and is no failure.
    ///
    /// `regions`: programs whose tables differ in pages that are global share units and lookup entries for them,
    /// and so run each other's code.
    const NOT_YET: &[&str] = &[];

    /// What is in the lines in which the monitor differs on purpose (docs/plan.md, section 6): the stack
    /// pointer's alignment is not checked, nor an address's while the MMU is off, and programs may always
    /// zero blocks and read the counter.
    const KNOWN: &[&str] = &[
        "a misaligned sp_el0, ld",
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
    fn run(
        monitor: &[u8],
        programs: &[u8],
        number: usize,
        program: &Program,
        set: impl FnOnce(&mut Machine<'_>),
    ) -> Option<String> {
        run_heard(monitor, programs, number, program, set, |_, _| ())
    }

    /// The same, and `listen` hears each line it writes.
    fn run_heard(
        monitor: &[u8],
        programs: &[u8],
        number: usize,
        program: &Program,
        set: impl FnOnce(&mut Machine<'_>),
        listen: impl FnMut(&str, &Control) + Send,
    ) -> Option<String> {
        let mut machine = Machine::new(monitor.to_vec()).listen(listen);
        machine.cpus = program.cpus;
        machine.ram = Span {
            at: RAM,
            len: RAM_LEN,
        };
        machine.load.push((LOAD, programs.to_vec()));
        machine.arm_entry = LOAD;
        machine.arm_x0 = number as u64;
        machine.limit = Duration::from_secs(60);
        set(&mut machine);
        let outcome = machine.run().unwrap();
        let mut text = String::new();
        let given = compared(&outcome.console);
        let expected = excused(&compared(program.answer), &given);
        if let Some(difference) = differences(&expected, &given) {
            writeln!(text, "{difference}").unwrap();
        }
        // From a monitor that looks: `cargo xtask vm --checks`.
        for line in outcome.log.lines().filter(|line| line.contains("checks: ")) {
            println!("{line}");
            if line.contains("WRONG") {
                writeln!(text, "{line}").unwrap();
            }
        }
        if outcome.end != End::Off {
            // Behind the first line that differs may be what it found itself.
            writeln!(
                text,
                "ended by {:?}\n{}\n{}{}",
                outcome.end, outcome.console, outcome.log, outcome.cpus
            )
            .unwrap();
        }
        println!("{}: {:?}", program.name, outcome.took);
        // Which variants went wrong, and how long some things took.
        let remarks = outcome.console.lines().filter(|line| line.starts_with('#'));
        remarks.for_each(|line| println!("  {line}"));
        (!text.is_empty()).then_some(text)
    }

    /// Where the translation file has its first batch.
    const FIRST: usize = 2 * 4096;

    /// The batches in a translation file.
    fn batches(path: &Path) -> Vec<u8> {
        let mut bytes = std::fs::read(path).unwrap();
        let end = bytes.iter().rposition(|byte| *byte != 0).unwrap_or(0) + 1;
        bytes.truncate(end.next_multiple_of(4096));
        bytes.split_off(FIRST.min(bytes.len()))
    }

    /// Has a translation file with other bytes in place of its first batches.
    fn put(path: &Path, bytes: &[u8]) {
        use std::os::unix::fs::FileExt;
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.write_all_at(bytes, FIRST as u64).unwrap();
    }

    /// Runs one of the ARM programs with a translation file and returns what batches are there then.
    fn kept(monitor: &[u8], path: &Path, set: impl FnOnce(&mut Machine<'_>)) -> Vec<u8> {
        let programs = file("ROOTSTOCK_BARE");
        let (number, program) = (0..)
            .zip(PROGRAMS)
            .find(|(_, program)| program.name == "exceptions")
            .unwrap();
        let set = |machine: &mut Machine<'_>| {
            machine.store = Some(path.to_path_buf());
            machine.store_len = 32 << 20;
            set(machine);
        };
        assert_eq!(run(monitor, &programs, number, program, set), None);
        batches(path)
    }

    /// Cycles, instructions and mispredicted branches of a program, from one of its lines to the next. Where the host's
    /// KVM gives a guest no counters, there is nothing to look at.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn a_vcpu_tells_at_each_line_what_it_has_counted() {
        let (number, program) = (0..)
            .zip(PROGRAMS)
            .find(|(_, program)| program.name == "exceptions")
            .unwrap();
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let mut counted = Vec::new();
        let set = |machine: &mut Machine<'_>| machine.count = vec![0x76, 0xc0, 0xc3];
        let listen = |_: &str, control: &Control| counted.push(control.counts());
        let programs = file("ROOTSTOCK_BARE");
        assert_eq!(
            run_heard(&monitor, &programs, number, program, set, listen),
            None
        );
        if counted.iter().all(Option::is_none) {
            println!("no counters here");
            return;
        }
        let counted: Vec<_> = counted.into_iter().map(Option::unwrap).collect();
        assert!(counted.len() > 10);
        for lines in counted.windows(2) {
            let [cycles, instructions, wrong] = [0, 1, 2].map(|n| lines[1][n] - lines[0][n]);
            assert!(cycles > 100 && instructions > 100, "{lines:?}");
            assert!(wrong < instructions, "{lines:?}");
        }
    }

    /// While four vCPUs work for the same words, one of them has the others' counts read, and what they are to count next set.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn a_vcpu_hears_at_a_line_what_the_others_have_counted_since_the_last() {
        const EVENTS: [u64; 2] = [0x76, 0xc0];
        let (number, program) = (0..)
            .zip(PROGRAMS)
            .find(|(_, program)| program.name == "exclusives")
            .unwrap();
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let mut counted = Vec::new();
        let set = |machine: &mut Machine<'_>| machine.count = EVENTS.to_vec();
        let listen = |_: &str, control: &Control| {
            counted.push((control.counts(), control.others(&EVENTS)));
        };
        let programs = file("ROOTSTOCK_BARE");
        assert_eq!(
            run_heard(&monitor, &programs, number, program, set, listen),
            None
        );
        if counted.iter().all(|(own, _)| own.is_none()) {
            println!("no counters here");
            return;
        }
        // One may be waiting to say something too, and answers to nobody meanwhile. Nor does one work that the host gives no CPU.
        let worked = |its: &&Vec<u64>| its.iter().all(|&count| count > 1000);
        let lines = counted.iter().filter_map(|(_, others)| others.as_ref());
        assert!(lines.filter(worked).count() >= 3, "{counted:?}");
    }

    fn new_path(name: &str) -> PathBuf {
        let name = format!("rootstock-{name}-{}", std::process::id());
        std::env::temp_dir().join(name)
    }

    /// Translations are kept in a file, and any part of one is as good as a whole one.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn a_second_start_takes_its_code_from_the_translation_file() {
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let path = new_path("kept");
        let start = || kept(&monitor, &path, |_| ());
        let first = start();
        assert!(first.len() > 10_000, "{} bytes", first.len());
        // What has been translated again would be added.
        let second = start();
        assert_eq!(second[..first.len()], first);
        let added = second.len() - first.len();
        assert!(added < first.len() / 10, "{added} added to {}", first.len());
        for part in 1..8 {
            let mut torn = first.clone();
            torn[first.len() * part / 8..].fill(0);
            put(&path, &torn);
            start();
        }
        // A bit here and there turned over.
        let mut damaged = first;
        damaged.iter_mut().step_by(1009).for_each(|byte| *byte ^= 1);
        put(&path, &damaged);
        start();
        std::fs::remove_file(path).unwrap();
    }

    /// Code that another build made, for a CPU with other instructions, or for macOS's machine and its register plan
    /// is not taken, and is still there for those.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn a_translation_file_serves_each_build_cpu_and_machine_with_its_own_code_alone() {
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        // One byte of a message is another.
        let message = b"MiB of heap left";
        let at = monitor.windows(message.len()).position(|w| w == message);
        let mut other = monitor.clone();
        other[at.unwrap()] = b'm';
        let path = new_path("others");
        let first = kept(&monitor, &path, |_| ()).len();
        let mut len = first;
        let mut added = |monitor: &[u8], set: fn(&mut Machine<'_>)| {
            let now = kept(monitor, &path, set).len();
            now - std::mem::replace(&mut len, now)
        };
        let without_sha = |machine: &mut Machine<'_>| machine.without_sha = true;
        let of_macos = |machine: &mut Machine<'_>| machine.firmware = (1 << 20, vec![0; 1 << 16]);
        let with_uefi = |machine: &mut Machine<'_>| machine.firmware = (0, vec![0; 1 << 16]);
        let [all, few] = [first * 9 / 10, first / 10];
        assert!(added(&other, |_| ()) > all, "another build");
        assert!(added(&monitor, without_sha) > all, "another CPU");
        // Its code has another size, so what it would write by itself is the measure.
        let alone = new_path("macos");
        let whole = kept(&monitor, &alone, of_macos).len();
        std::fs::remove_file(alone).unwrap();
        assert!(added(&monitor, of_macos) > whole * 9 / 10, "another plan");
        assert!(added(&monitor, |_| ()) < few);
        assert!(added(&other, |_| ()) < few);
        assert!(added(&monitor, without_sha) < few);
        assert!(added(&monitor, of_macos) < few);
        assert!(added(&monitor, with_uefi) < few, "Linux behind firmware");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn a_translation_file_is_the_users_alone_and_stays_as_long_as_it_is() {
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let path = new_path("limit");
        let first = kept(&monitor, &path, |_| ());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_file(&path).unwrap();
        // There is room for what one CPU's start leaves and not for two, so the oldest batches go.
        let len = first.len() as u64 * 5 / 4 / 4096 * 4096;
        for start in 0..4 {
            let there = kept(&monitor, &path, |machine| {
                machine.store_len = len;
                machine.without_sha = start % 2 == 1;
            });
            assert!(there.len() as u64 > len / 2, "{} of {len}", there.len());
            assert_eq!(std::fs::metadata(&path).unwrap().len(), len);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn bare_programs_see_what_they_see_on_a_real_chip() {
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let programs = file("ROOTSTOCK_BARE");
        let effort = number("BARE_EFFORT", 1);
        let harder = |machine: &mut Machine<'_>| {
            machine.arm_x0 |= u64::from(effort) << 32;
            machine.limit *= effort;
        };
        let mut failed = Vec::new();
        let only = std::env::var("BARE_ONLY").ok();
        for (number, program) in PROGRAMS.iter().enumerate() {
            let name = program.name;
            if only.as_ref().is_some_and(|only| only != name) {
                continue;
            }
            match (
                run(&monitor, &programs, number, program, harder),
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

    /// Runs a program given by its words, each part at its place behind the first instruction.
    fn runs_to_its_end(parts: &[(u64, &[u32])]) {
        let mut machine = Machine::new(flat(&file("ROOTSTOCK_MONITOR")).unwrap());
        machine.arm_entry = machine.ram.at + 0x8000;
        for (at, words) in parts {
            let bytes = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            machine.load.push((machine.arm_entry + at, bytes));
        }
        let outcome = machine.run().unwrap();
        assert_eq!(outcome.end, End::Off, "{}\n{}", outcome.log, outcome.cpus);
    }

    /// Each vCPU enters a line of 16,384 instructions at every one of them. That is a unit for each, most with 512
    /// instructions, and all together need more than the monitor has for them. The second start finds more of them in the
    /// file than it may have at hand.
    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn code_that_does_not_fit_in_the_monitors_heap_runs_all_the_same() {
        const LINE: usize = 16384;
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let words = |cpus: u32| {
            let start = [
                0xd280_0013_u32 | (cpus - 1) << 5, // mov x19, #(cpus - 1)
                0xd2b8_8000,                       // 1: mov x0, #0xc4000000
                0x9100_0c00,                       // add x0, x0, #3: CPU_ON
                0xaa13_03e1,                       // mov x1, x19
                0x1000_00a2,                       // adr x2, 2f
                0xb400_0093,                       // cbz x19, 2f
                0xd400_0002,                       // hvc #0
                0xd100_0673,                       // sub x19, x19, #1
                0x17ff_fff9,                       // b 1b
                0xd503_201f,                       // 2: nop
                0x1000_06d5,                       // adr x21, the line
                0xd288_0016,                       // mov x22, #16384
                0xd280_0000,                       // 3: mov x0, #0
                0xd63f_02a0,                       // blr x21
                0xeb16_001f,                       // cmp x0, x22
                0x5400_01a1,                       // b.ne 5f
                0x9100_12b5,                       // add x21, x21, #4
                0xd100_06d6,                       // sub x22, x22, #1
                0xb5ff_ff56,                       // cbnz x22, 3b
                0xd503_201f,                       // nop
                0xd503_201f,                       // nop
                0xd538_00a1,                       // mrs x1, mpidr_el1
                0xf240_1c3f,                       // tst x1, #0xff
                0xd2b0_8000,                       // mov x0, #0x84000000
                0x9100_2000,                       // add x0, x0, #8: SYSTEM_OFF
                0x5400_0040,                       // b.eq 4f
                0xd100_1800,                       // sub x0, x0, #6: CPU_OFF
                0xd400_0002,                       // 4: hvc #0
                0xd2b0_8000,                       // 5: mov x0, #0x84000000
                0x9100_2400,                       // add x0, x0, #9: SYSTEM_RESET
                0xd400_0002,                       // hvc #0
            ];
            let mut words = start.to_vec();
            words.resize(64, 0);
            words.resize(64 + LINE, 0x9100_0400); // add x0, x0, #1
            words.push(0xd65f_03c0); // ret
            words
        };
        let path = new_path("line");
        for cpus in [1, 4] {
            for start in [1, 2] {
                let mut machine = Machine::new(monitor.clone());
                assert_eq!(machine.heap, 64 << 20);
                machine.limit = Duration::from_secs(100);
                machine.cpus = cpus;
                machine.store = Some(path.clone());
                machine.arm_entry = machine.ram.at + 0x8000;
                let bytes = words(cpus).into_iter().flat_map(u32::to_le_bytes);
                machine.load.push((machine.arm_entry, bytes.collect()));
                let outcome = machine.run().unwrap();
                let kept = std::fs::metadata(&path).map_or(0, |file| file.len());
                println!(
                    "vCPUs: {cpus}, start {start}: {:?}, {kept} bytes kept",
                    outcome.took
                );
                show_counts(&outcome.log);
                let log = format!("{}\n{}", outcome.log, outcome.cpus);
                assert_eq!(outcome.end, End::Off, "{log}");
            }
            std::fs::remove_file(&path).unwrap();
        }
    }

    /// After a system call that the monitor did without leaving translated code, an exception whose handler
    /// returns straight into EL0 finds the CPU as it was: here the one of a full return stack.
    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn a_program_that_calls_deeper_than_its_return_stack_goes_on_after_a_system_call() {
        // To EL0, with a vector table at 0x800.
        let entry = [
            0x1000_4001_u32, // adr x1, #0x800
            0xd518_c001,     // msr vbar_el1, x1
            0x9120_0022,     // add x2, x1, #0x800
            0xd518_4022,     // msr elr_el1, x2
            0xd518_401f,     // msr spsr_el1, xzr
            0xd280_0060,     // mov x0, #3
            0xd69f_03e0,     // eret
        ];
        // An exception from EL0: SYSTEM_OFF once x0 is 0.
        let vector = [
            0xb400_0040_u32, // cbz x0, 1f
            0xd69f_03e0,     // eret
            0xd2b0_8000,     // 1: mov x0, #0x84000000
            0x9100_2000,     // add x0, x0, #8
            0xd400_0002,     // hvc #0
        ];
        let program = [
            0xd400_0001_u32, // 1: svc #0
            0xd284_0001,     // mov x1, #0x2000
            0xd100_0421,     // 2: sub x1, x1, #1
            0xb400_0041,     // cbz x1, 3f
            0x97ff_fffe,     // bl 2b
            0xd100_0400,     // 3: sub x0, x0, #1
            0xb5ff_ff40,     // cbnz x0, 1b
            0xd400_0021,     // svc #1
        ];
        runs_to_its_end(&[(0, &entry), (0xc00, &vector), (0x1000, &program)]);
    }

    /// The handler of a system call sends its own vCPU an interrupt, which is masked there. It comes before
    /// the first instruction behind the system call, although 99 returns before it took none.
    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn an_interrupt_masked_in_a_system_call_is_taken_at_its_return() {
        // To EL0, with a vector table at 0x800 and the interrupt controller on.
        let entry = [
            0x1000_4001_u32, // adr x1, #0x800
            0xd518_c001,     // msr vbar_el1, x1
            0xd2a1_0002,     // mov x2, #0x8000000: the distributor
            0x5280_0243,     // mov w3, #0x12
            0xb900_0043,     // str w3, [x2]: GICD_CTLR
            0x9142_8042,     // add x2, x2, #0xa0000: the redistributor
            0xb900_145f,     // str wzr, [x2, #0x14]: GICR_WAKER
            0x9140_4042,     // add x2, x2, #0x10000
            0x1280_0003,     // mov w3, #-1
            0xb900_8043,     // str w3, [x2, #0x80]: GICR_IGROUPR0
            0x5280_0023,     // mov w3, #1
            0xb901_0043,     // str w3, [x2, #0x100]: GICR_ISENABLER0
            0xd280_1fe3,     // mov x3, #0xff
            0xd518_4603,     // msr icc_pmr_el1, x3
            0xd280_0026,     // mov x6, #1
            0xd518_cce6,     // msr icc_igrpen1_el1, x6
            0x9120_0027,     // add x7, x1, #0x800
            0xd518_4027,     // msr elr_el1, x7
            0x9100_10e7,     // add x7, x7, #4
            0xd518_401f,     // msr spsr_el1, xzr
            0xd280_0c80,     // mov x0, #100
            0xd280_0005,     // mov x5, #0
            0xd69f_03e0,     // eret
        ];
        let system_call = [
            0xd100_0400_u32, // sub x0, x0, #1
            0xb500_0060,     // cbnz x0, 1f
            0xd518_cba6,     // msr icc_sgi1r_el1, x6
            0xd503_3fdf,     // isb
            0xd69f_03e0,     // 1: eret
        ];
        // SYSTEM_OFF if it is where and when it should be, or else SYSTEM_RESET.
        let interrupt = [
            0xd538_402a_u32, // mrs x10, elr_el1
            0xeb07_015f,     // cmp x10, x7
            0xd101_8ca5,     // sub x5, x5, #99
            0xfa40_08a0,     // ccmp x5, #0, #0, eq
            0xd2b0_8000,     // mov x0, #0x84000000
            0x9100_2000,     // add x0, x0, #8
            0x9a80_0400,     // cinc x0, x0, ne
            0xd400_0002,     // hvc #0
        ];
        let program = [
            0xd400_0001_u32, // 1: svc #0
            0x9100_04a5,     // add x5, x5, #1
            0x17ff_fffe,     // b 1b
        ];
        runs_to_its_end(&[
            (0, &entry),
            (0xc00, &system_call),
            (0xc80, &interrupt),
            (0x1000, &program),
        ]);
    }

    /// The machine has the AES engine that macOS's has, with other keys. The program is a case, as no chip has its answer.
    fn with_engine(which: u64) -> Outcome {
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let mut machine = Machine::new(monitor);
        let place = CASES.iter().position(|case| case.name == ENGINE).unwrap();
        machine.cpus = CASES[place].cpus;
        machine.ram = Span {
            at: RAM,
            len: RAM_LEN,
        };
        machine.load.push((LOAD, file("ROOTSTOCK_BARE")));
        machine.arm_entry = LOAD;
        machine.arm_x0 = (COMPARED + which) << 32 | (PROGRAMS.len() + place) as u64;
        machine.engine = abi::Engine {
            at: 0x3022_0000,
            spi: 18,
            keys: 1,
            ..abi::Engine::default()
        };
        machine.engine.key[0] = abi::EngineKey {
            name: 1,
            bits: 256,
            key: std::array::from_fn(|n| n as u8),
        };
        machine.run().unwrap()
    }

    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn the_monitor_is_the_aes_engine_and_another_vcpu_sees_the_data_at_the_interrupt() {
        let outcome = with_engine(0);
        assert_eq!(outcome.end, End::Off, "{}{}", outcome.log, outcome.cpus);
        println!("{}", outcome.console);
        let of = |what: &str| {
            let line = outcome.console.lines().find(|line| line.contains(what));
            line.unwrap_or_else(|| panic!("nothing about {what}"))
        };
        // The key 0 to 31, and the first block is 0 once it is chained to the beginning.
        assert!(
            of("the one of zeros")
                .contains("[f2, 90, 00, b6, 2a, 49, 9f, d0, a9, f3, 9a, 6a, dd, 2e, 77, 80]")
        );
        assert!(
            of("back in its place")
                .contains("[00, 01, 02, 03, 04, 05, 06, 07, 08, 09, 0a, 0b, 0c, 0d, 0e, 0f]")
        );
        assert!(of("another vCPU").contains("500 of 500"));
    }

    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn a_command_that_the_monitor_does_not_know_goes_to_the_vmm_behind_the_key() {
        let outcome = with_engine(2);
        let End::Broken(why) = outcome.end else {
            panic!("ended by {:?}\n{}", outcome.end, outcome.log)
        };
        assert!(why.contains("0x30220200 (written: 0x11"), "{why}");
    }

    /// The program changes code 6000 times that its other vCPUs run, and each time waits until they have let go of the
    /// old one. If they kept the CPU meanwhile for as long as the host lets a thread run, that took 20 to 40 seconds of it.
    /// The time on the wall also says how much else the host has to do.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and the ARM programs: cargo xtask vm"]
    fn vcpus_that_share_one_cpu_make_way_for_each_other() {
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let programs = file("ROOTSTOCK_BARE");
        let mut programs_by_number = PROGRAMS.iter().enumerate();
        let (number, program) = programs_by_number.find(|(_, p)| p.name == "code").unwrap();
        // SAFETY: asks for the CPU that this thread runs on.
        let cpu = unsafe { libc::sched_getcpu() };
        // SAFETY: a set of CPUs is bits, for which 0 is a value.
        let mut one: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: the kernel's own number of a CPU is one that the set has room for.
        unsafe { libc::CPU_SET(cpu.try_into().unwrap(), &mut one) };
        // SAFETY: the set is read for its size. The machine's threads take it over from this one.
        let kept = unsafe { libc::sched_setaffinity(0, size_of_val(&one), &raw const one) };
        assert_eq!(kept, 0, "{}", std::io::Error::last_os_error());
        let before = used();
        let wrong = run(&monitor, &programs, number, program, |machine| {
            machine.limit = Duration::from_secs(100);
        });
        assert_eq!(wrong, None);
        let used = used() - before;
        println!("used the CPU for {used:?}");
        assert!(used < Duration::from_secs(10), "{used:?}");
    }

    /// How long this process has used CPUs.
    fn used() -> Duration {
        // SAFETY: numbers, for which 0 is a value.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `usage` is what it fills in.
        let told = unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) };
        assert_eq!(told, 0, "{}", std::io::Error::last_os_error());
        [usage.ru_utime, usage.ru_stime]
            .map(|time| Duration::new(time.tv_sec as u64, time.tv_usec as u32 * 1000))
            .iter()
            .sum()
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

    /// A machine that starts `kernel`. `ROOTSTOCK_STORE` names a directory for the translation files, one for each
    /// kernel; without it there is none.
    fn start(
        monitor: &[u8],
        (kernel, cpus): &(PathBuf, u32),
        initramfs: &[u8],
        more: &str,
    ) -> Machine<'static> {
        let mut machine = Machine::new(monitor.to_vec());
        machine.cpus = *cpus;
        machine.limit = Duration::from_secs(100);
        machine.store = std::env::var_os("ROOTSTOCK_STORE").map(|directory| {
            let name = kernel.file_name().unwrap();
            Path::new(&directory).join(name).with_extension("store")
        });
        let linux = Linux {
            kernel: std::fs::read(kernel).unwrap(),
            initramfs: initramfs.to_vec(),
            command_line: format!("console=ttyAMA0 earlycon panic=-1{more}"),
        };
        machine.boot(linux)
    }

    /// What a monitor with its feature `counts` tells, and how deep the stacks of one with self-tests were used.
    fn show_counts(log: &str) {
        let is_shown = |line: &&str| line.contains("counts: ") || line.contains("stacks: ");
        let shown = log.lines().filter(is_shown);
        shown.for_each(|line| println!("{line}"));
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
            show_counts(&outcome.log);
            if outcome.end != End::Off || !outcome.console.contains("guest: all is well") {
                println!("{}\n{}", outcome.log, outcome.cpus);
                failed.push(guest);
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// The monitor has much less memory here than it is given elsewhere, and keeps translations too.
    #[test]
    #[ignore = "needs /dev/kvm, the monitor and ROOTSTOCK_LINUX: cargo xtask vm"]
    fn linux_runs_with_little_memory_for_the_monitor() {
        let Some((kernels, initramfs)) = linux() else {
            return;
        };
        let monitor = flat(&file("ROOTSTOCK_MONITOR")).unwrap();
        let path = new_path("little");
        for guest in each(&kernels, &cpus("1,4")) {
            for start_number in [1, 2] {
                let mut machine = start(&monitor, &guest, &initramfs, "");
                machine.heap = 24 << 20;
                machine.store = Some(path.clone());
                let outcome = machine.run().unwrap();
                println!("{guest:?}, start {start_number}: {:?}", outcome.took);
                let well = outcome.console.contains("guest: all is well");
                let log = format!("{}\n{}", outcome.log, outcome.cpus);
                assert!(outcome.end == End::Off && well, "{guest:?}\n{log}");
            }
            std::fs::remove_file(&path).unwrap();
        }
    }

    /// How often Linux has taken the serial port's interrupt, from that line of `/proc/interrupts`: the interrupt's
    /// number, a count for each vCPU, and names.
    fn taken(line: &str) -> Option<u64> {
        let counts = line.strip_suffix("uart-pl011")?.split_whitespace().skip(1);
        Some(counts.map_while(|count| count.parse::<u64>().ok()).sum())
    }

    /// Types commands to the shell of the initramfs, and reads the answers. `ROOTSTOCK_LINUX_STARTS` says how
    /// often each kernel starts with each number of vCPUs; what one that fails has said is shown.
    ///
    /// The second answer says how often the serial port's interrupt was taken. Its line is high until the driver has
    /// read what came, so a machine that misses the fall takes it for ever: a handful is right, not thousands.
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
                let (mut asked, mut answered, mut interrupts) = (None, None, None);
                let listening = machine.listen(|line, control| match line {
                    "guest: shell" => {
                        asked = Some(began.elapsed());
                        let typed = b"echo $((6 * 7))\rgrep pl011 /proc/interrupts\rexit\r";
                        control.send(typed).unwrap();
                    }
                    "42" => answered = Some(began.elapsed()),
                    _ => interrupts = interrupts.or_else(|| taken(line)),
                });
                let outcome = listening.run().unwrap();
                match answered {
                    Some(time)
                        if outcome.end == End::Off && interrupts.is_some_and(|n| n < 1000) =>
                    {
                        println!(
                            "{name}, start {n}: a shell after {asked:.2?}, its answer after {time:.2?}, {interrupts:?} interrupts"
                        );
                        times.push(time);
                        show_counts(&outcome.log);
                    }
                    _ => {
                        failed += 1;
                        println!(
                            "{name}, start {n} FAILED: {:?} after {:?}, {interrupts:?} interrupts\n{}\n{}\n{}",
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
