//! What is behind a fault that the host has mended, and behind what it has done for a unit.

use super::*;

/// Runs a program to its end with so many instructions in a unit, one after the other, and compares all that it leaves.
fn is_done(program: &'static [u32]) {
    for limit in 1..=program.len() {
        // The host mends it at once, or lets it happen once more.
        for tries in [1, 2] {
            let setup = Setup {
                program,
                limit,
                device: false,
                ..DEVICE
            };
            ready(setup, None, |machine, vcpu, runtime, translator| {
                machine.tries = tries;
                assert_eq!(runtime.run(vcpu, machine, translator), Stopped::Left);
                assert_eq!(Some(&seen(&vcpu.cpu)), machine.expected.last());
                let loads = program.iter().filter(|&&word| word >> 24 == LOAD);
                assert!(machine.faults >= loads.count() as u32 * tries);
            });
        }
    }
}

#[test]
fn an_access_whose_code_needs_what_a_fault_loses_is_done_from_its_start() {
    is_done(
        const {
            &[
                word(ADD, 8, 0),
                word(LOAD, 2, 2),
                word(ADD, 8, 0),
                word(LOAD, 2, 1),
                word(SVC, 2, 0),
            ]
        },
    );
}

#[test]
fn a_fault_of_a_rows_second_instruction_is_told_as_its_own() {
    is_done(
        const {
            &[
                word(ADD, 8, 0),
                word(ADD_LOAD, 5, 1),
                word(LOAD, 0, 2),
                word(SVC, 2, 0),
            ]
        },
    );
}

#[test]
fn what_the_host_has_worked_out_is_where_the_unit_looks_for_it() {
    is_done(
        const {
            &[
                word(ADD, 8, 0),
                word(OP, 1, 1),
                word(ADD, 1, 1),
                word(OP, 1, 2),
                word(SVC, 2, 0),
            ]
        },
    );
}
