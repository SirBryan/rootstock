//! What a unit may count on in the vCPU's places of its registers, and that the runtime with debug assertions finds
//! one that counts on more.
//!
//! These programs' units say so themselves: a [`FILL`] stores a register there, and a [`TAKE`] counts on it. Each
//! interrupt has the vCPU go on in the middle of the unit, which finds all places filled, but only until the
//! next instruction that changes the register.

use super::*;

/// Counts only on what is there, with a write, a call of the runtime, and a load that faults between.
const GOOD: [u32; 13] = [
    word(ADD, 8, 0),
    word(ADD, 1, 1),
    word(FILL, 0, 1),
    word(TAKE, 0, 1),
    word(ADD, 1, 1),
    word(OP, 0, 0),
    word(FILL, 0, 1),
    word(LOAD, 0, 2),
    word(TAKE, 0, 1),
    word(FILL, 0, 2),
    word(OP, 0, 0),
    word(TAKE, 0, 2),
    word(SVC, 2, 0),
];

/// Runs a program in one unit, and has `then` look at what came of it.
fn run<T>(setup: Setup, change: impl FnOnce(&mut Machine<'_>), then: fn(&Machine<'_>) -> T) -> T {
    ready(setup, None, |machine, vcpu, runtime, translator| {
        (translator.enters, translator.maps) = (true, true);
        change(machine);
        assert_eq!(runtime.run(vcpu, machine, translator), Stopped::Left);
        assert_eq!(translator.made, 1, "the vCPU goes on in the unit it has");
        then(machine)
    })
}

/// Host instructions that the program takes without an interrupt.
fn steps(setup: Setup) -> u64 {
    run(
        setup,
        |machine| machine.wrong = Some(false),
        |machine| machine.steps,
    )
}

#[test]
fn a_unit_finds_in_the_vcpu_what_it_or_the_runtime_put_there() {
    for (device, switches) in [(false, false), (false, true), (true, false), (true, true)] {
        let setup = Setup {
            program: &GOOD,
            device,
            ..DEVICE
        };
        let mut places = BTreeSet::new();
        for interrupt_at in 1..steps(setup) {
            let setup = Setup {
                interrupt_at,
                ..setup
            };
            // The host looks at each state itself.
            places.extend(run(
                setup,
                |machine| machine.switches = switches,
                |machine| machine.interrupted,
            ));
        }
        assert!(places.len() >= GOOD.len() - 1, "{places:x?}");
    }
}

/// Runs a program whose unit counts on the place of a register behind `write`, the word that changes it. The vCPU
/// goes on at each place before that, and the runtime, which has filled all then, must not hide the fault.
#[track_caller]
fn is_found(program: &'static [u32], device: bool, write: u64) {
    let setup = Setup {
        program,
        device,
        ..DEVICE
    };
    let mut before = 0;
    for interrupt_at in 0..steps(setup) {
        let setup = Setup {
            interrupt_at,
            ..setup
        };
        let (wrong, at) = run(
            setup,
            |machine| machine.wrong = Some(false),
            |machine| (machine.wrong, machine.interrupted),
        );
        // Behind the write the runtime fills the place with what is right.
        if at.is_none_or(|at| at <= PAGE + write * 4) {
            assert_eq!(wrong, Some(true), "interrupted at {at:x?}");
            before += 1;
        }
    }
    assert!(before > write, "{before}");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the runtime looks for it only with debug assertions"
)]
fn a_unit_that_counts_on_a_place_behind_a_write_and_a_call_is_found() {
    const PROGRAM: [u32; 7] = [
        word(ADD, 8, 0),
        word(FILL, 0, 1),
        word(TAKE, 0, 1),
        word(ADD, 1, 1),
        word(OP, 0, 0),
        word(TAKE, 0, 1),
        word(SVC, 2, 0),
    ];
    is_found(&PROGRAM, false, 3);
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the runtime looks for it only with debug assertions"
)]
fn a_unit_that_counts_on_a_place_behind_a_write_and_a_mended_fault_is_found() {
    const PROGRAM: [u32; 7] = [
        word(ADD, 8, 0),
        word(FILL, 0, 1),
        word(TAKE, 0, 1),
        word(ADD, 1, 1),
        word(LOAD, 0, 2),
        word(TAKE, 0, 1),
        word(SVC, 2, 0),
    ];
    for device in [false, true] {
        is_found(&PROGRAM, device, 3);
    }
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the runtime looks for it only with debug assertions"
)]
fn a_unit_that_counts_on_the_place_of_what_the_runtime_has_loaded_is_found() {
    const PROGRAM: [u32; 6] = [
        word(ADD, 8, 0),
        word(FILL, 0, 2),
        word(TAKE, 0, 2),
        word(LOAD, 0, 2),
        word(TAKE, 0, 2),
        word(SVC, 2, 0),
    ];
    is_found(&PROGRAM, true, 3);
}
