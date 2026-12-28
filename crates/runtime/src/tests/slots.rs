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

/// Interrupts the program at each of its host instructions, and has the host look at the state then.
fn interrupted_outside(program: &'static [u32], outside: Outside) {
    let setup = Setup {
        program,
        device: false,
        ..DEVICE
    };
    // But at the last, whose stub ends the program.
    for interrupt_at in 0..steps(setup) - 1 {
        let setup = Setup {
            interrupt_at,
            ..setup
        };
        let interrupts = run(
            setup,
            |machine| machine.outside = Some(outside),
            |machine| machine.interrupts,
        );
        assert_eq!(interrupts, 1, "interrupted at {interrupt_at}");
    }
}

#[test]
fn an_interrupt_on_the_way_into_a_unit_leaves_a_register_in_its_place() {
    interrupted_outside(&GOOD, Outside::Way);
}

#[test]
fn an_interrupt_in_a_stub_leaves_a_register_that_the_unit_has_put_in_its_place() {
    const PROGRAM: [u32; 5] = [
        word(ADD, 8, 0),
        word(ADD, 1, 1),
        word(EVICT, 0, 1),
        word(ADD, 1, 1),
        word(SVC, 2, 0),
    ];
    interrupted_outside(&PROGRAM, Outside::Stub);
}

/// By a gate too, with an interrupt anywhere on the way there or with none.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the runtime looks for it only with debug assertions"
)]
fn a_unit_that_counts_on_a_place_where_it_starts_is_found() {
    const PROGRAM: [u32; 4] = [
        word(ADD, 8, 0),
        word(ADD, 1, 1),
        word(TAKE, 0, 1),
        word(SVC, 2, 0),
    ];
    for marking in [false, true] {
        let setup = Setup {
            program: &PROGRAM,
            limit: 1,
            device: false,
            marking,
            ..DEVICE
        };
        let run = |interrupt_at| {
            let setup = Setup {
                interrupt_at,
                ..setup
            };
            ready(setup, None, |machine, vcpu, runtime, translator| {
                machine.wrong = Some(false);
                assert_eq!(runtime.run(vcpu, machine, translator), Stopped::Left);
                // At the end, where nobody has looked yet.
                machine.check(vcpu);
                (machine.wrong, machine.steps)
            })
        };
        let (wrong, steps) = run(u64::MAX);
        assert_eq!(wrong, Some(true));
        for interrupt_at in 0..steps {
            assert_eq!(run(interrupt_at).0, Some(true), "at {interrupt_at}");
        }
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
