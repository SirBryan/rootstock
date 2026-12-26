//! The monitor's own machinery on KVM: `cargo xtask vm` builds the monitor and runs these.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[cfg(test)]
mod tests {
    use run_vm::{End, Machine, Outcome, flat};
    use std::time::Duration;

    /// `monitor`'s tests answer to this in place of an ARM system's entry.
    const SELFTEST: u64 = u64::MAX;

    fn monitor() -> Vec<u8> {
        let path = std::env::var_os("ROOTSTOCK_MONITOR").expect("run this by `cargo xtask vm`");
        flat(&std::fs::read(path).unwrap()).unwrap()
    }

    fn selftest<'a>(test: u64, cpus: u32) -> Machine<'a> {
        let mut machine = Machine::new(monitor());
        machine.cpus = cpus;
        machine.arm_entry = SELFTEST;
        machine.arm_x0 = test;
        machine
    }

    fn ends(outcome: &Outcome, end: &End) {
        assert_eq!(&outcome.end, end, "{}\n{}", outcome.log, outcome.cpus);
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn vcpus_say_hello_take_faults_and_interrupts_and_end() {
        for cpus in [1, 2, 4, 16] {
            let mut lines = vec![];
            let outcome = selftest(1, cpus)
                .watch(|line, control| {
                    lines.push(line.to_owned());
                    if line == "raise line 70" {
                        control.line(70, true).unwrap();
                    }
                })
                .run()
                .unwrap();
            ends(&outcome, &End::Off);
            for n in 0..cpus {
                assert!(lines.contains(&format!("hello from vCPU {n}")), "{lines:?}");
            }
            assert!(lines.contains(&"line 70 is up".to_owned()), "{lines:?}");
            assert_eq!(lines.last().unwrap(), "all well");
            println!("{cpus} vCPUs: {:?}\n{}", outcome.took, outcome.log);
        }
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn a_stack_that_runs_over_ends_the_machine_with_a_message() {
        let outcome = selftest(2, 1).run().unwrap();
        ends(&outcome, &End::Crash);
        assert!(
            outcome.log.contains("exception 14 in the monitor"),
            "{}",
            outcome.log
        );
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn a_fault_while_a_fault_is_handled_is_named() {
        let outcome = selftest(3, 1).run().unwrap();
        ends(&outcome, &End::Crash);
        assert!(
            outcome.log.contains("exception 13 while handling another"),
            "{}",
            outcome.log
        );
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn the_first_crash_is_told_whole_when_all_vcpus_crash_at_once() {
        for _ in 0..20 {
            let outcome = selftest(5, 4).run().unwrap();
            ends(&outcome, &End::Crash);
            assert_eq!(outcome.log.matches("crash on cpu").count(), 1);
            assert!(
                outcome.log.ends_with("to the last word\n"),
                "{}",
                outcome.log
            );
        }
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn each_ring_reaches_its_own_part_of_a_vcpu_and_no_more() {
        for cpus in [1, 2, 4, 16] {
            ends(&selftest(6, cpus).run().unwrap(), &End::Off);
        }
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn code_of_both_rings_is_entered_and_left_with_exact_state() {
        for cpus in [1, 2, 4, 16] {
            let mut machine = selftest(7, cpus);
            machine.limit = Duration::from_secs(30);
            let outcome = machine.run().unwrap();
            ends(&outcome, &End::Off);
            println!("{cpus} vCPUs: {:?}\n{}", outcome.took, outcome.log);
        }
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn small_arm_programs_run_and_see_code_changed_under_them() {
        for cpus in [1, 2, 4, 16] {
            let mut machine = selftest(9, cpus);
            machine.limit = Duration::from_secs(30);
            let outcome = machine.run().unwrap();
            ends(&outcome, &End::Off);
            assert_eq!(outcome.console, "by hand\n");
            println!("{cpus} vCPUs: {:?}\n{}", outcome.took, outcome.log);
        }
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn arm_page_tables_say_what_programs_reach_while_others_change_them() {
        for cpus in [1, 2, 4, 16] {
            let mut machine = selftest(10, cpus);
            machine.ram.len = 512 << 20;
            // On a host with less than 16 CPUs to spare, vCPUs wait for others that the host has put off.
            machine.limit = Duration::from_secs(100);
            let outcome = machine.run().unwrap();
            ends(&outcome, &End::Off);
            println!("{cpus} vCPUs: {:?}\n{}", outcome.took, outcome.log);
        }
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn an_arm_system_starts_where_it_is_loaded_and_switches_itself_off() {
        // add x0, x0, #8; hvc #0: SYSTEM_OFF, if X0 is what the machine was given. Then a word that
        // is no instruction: no vector is set, so what follows never ends, and the log says so.
        let words = [0x9100_2000u32, 0xd400_0002, 0];
        let program: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        for (x0, end) in [(0x8400_0000, End::Off), (5, End::Late)] {
            let mut machine = Machine::new(monitor());
            machine.cpus = 2;
            // QEMU has a device tree at the start of the memory.
            machine.arm_entry = machine.ram.at + (2 << 20);
            machine.load.push((machine.arm_entry, program.clone()));
            machine.arm_x0 = x0;
            machine.limit = Duration::from_secs(1);
            let outcome = machine.run().unwrap();
            ends(&outcome, &end);
            let told = outcome
                .log
                .contains("the exception vector 0x200 cannot be fetched");
            assert_eq!(told, end == End::Late, "{}", outcome.log);
        }
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn a_wild_pointer_of_the_arm_kernel_ends_the_machine_with_a_message() {
        let outcome = selftest(8, 1).run().unwrap();
        ends(&outcome, &End::Crash);
        assert!(
            outcome.log.contains("EL1 went to the monitor's memory"),
            "{}",
            outcome.log
        );
    }

    #[test]
    #[ignore = "needs /dev/kvm and the monitor: cargo xtask vm"]
    fn a_machine_that_never_ends_is_stopped() {
        let mut machine = selftest(4, 2);
        machine.limit = Duration::from_millis(300);
        let outcome = machine.run().unwrap();
        ends(&outcome, &End::Late);
        assert!(outcome.took < Duration::from_secs(3));
    }
}
