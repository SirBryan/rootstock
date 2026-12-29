//! The ARM programs of `bare` in a machine, and whether they saw what they see on a real chip: the same on every host.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "clippy sees no test in a file beside one"
)]
use abi::Span;
use bare::{LOAD, Program, RAM, RAM_LEN, differences};
use run_vm::{End, Machine, Outcome};
use std::fmt::Write;
use std::iter::repeat;

/// What is in the lines in which the monitor differs on purpose (docs/plan.md, section 6): the stack
/// pointer's alignment is not checked, nor an address's while the MMU is off, and programs may always
/// zero blocks and read the counter.
const KNOWN: &[&str] = &[
    "a misaligned sp_el0, ld",
    "with sp misaligned",
    " and 8: Some",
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

/// The chip's answer, with "ok" for each alignment fault that `given` may do without. What a program couldn't try on this host is no
/// difference either, but it is told.
fn excused(answer: &str, given: &str) -> String {
    let mut given = given.lines();
    let mut text = String::new();
    for line in answer.lines() {
        let got = given.next().unwrap_or_default();
        if let Some(what) = got.strip_suffix(": not tried")
            && line.starts_with(what)
        {
            println!("  {got}: the host had no CPUs for it");
            text += got;
            text.push('\n');
            continue;
        }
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
        .filter(|line| !line.starts_with('#') && !KNOWN.iter().any(|known| line.contains(known)))
        .collect()
}

pub(crate) fn file(variable: &str) -> Vec<u8> {
    let path = std::env::var_os(variable).expect("run this by `cargo xtask vm`");
    std::fs::read(path).unwrap()
}

/// How much the monitor has beside translated code. In less than this it makes no second versions for four vCPUs, which `cargo xtask vm
/// --better` is there for.
pub(crate) fn heap() -> u64 {
    let is_better = std::env::var("ROOTSTOCK_BETTER").is_ok_and(|its| !its.is_empty());
    if is_better { 448 << 20 } else { 64 << 20 }
}

/// A machine that runs one of the ARM programs.
pub(crate) fn of_program(
    monitor: &[u8],
    programs: &[u8],
    number: usize,
    program: &Program,
) -> Machine<'static> {
    let mut machine = Machine::new(monitor.to_vec());
    machine.heap = heap();
    machine.cpus = program.cpus;
    machine.ram = Span {
        at: RAM,
        len: RAM_LEN,
    };
    machine.load.push((LOAD, programs.to_vec()));
    machine.arm_entry = LOAD;
    machine.arm_x0 = number as u64;
    machine
}

/// Where a program's run is not what the chip's was, as text.
pub(crate) fn judge(program: &Program, outcome: &Outcome) -> Option<String> {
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
    // Which variants went wrong, and how long some things took.
    let remarks = outcome.console.lines().filter(|line| line.starts_with('#'));
    remarks.for_each(|line| println!("  {line}"));
    (!text.is_empty()).then_some(text)
}
