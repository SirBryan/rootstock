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

/// A region has the places of ARM's registers in `Cpu` for itself, and the registers go there when an instruction is done by hand.
#[test]
fn a_region_is_left_behind_an_instruction_done_by_hand() {
    const PROGRAM: [u32; 4] = [
        word(ADD, 8, 0),
        word(LOAD, 0, 2),
        word(ADD, 4, 1),
        word(SVC, 2, 0),
    ];
    let map = Plan::new(Features::default()).map;
    let home = |register: usize| match map.x[register] {
        Home::Reg(home) => home,
        _ => panic!("X{register} is in memory"),
    };
    let row = |host, word, commit| Row {
        host,
        word,
        len: 1,
        flags: FlagsAt::Saved,
        map: MapId(1),
        commit,
        enter: false,
    };
    let mut region = Unit {
        used: core::iter::once(1..3).collect(),
        entries: vec![EntryPoint { word: 1, host: 0 }],
        side: vec![row(0, 1, 0), row(9, 1, 1), row(16, 2, 0)],
        maps: vec![map.clone()],
        is_region: true,
        ..Unit::default()
    };
    // X1 + 3 is worked out before the load, and one more is added behind it.
    let (address, sum, to) = (home(0), home(1), home(2));
    region
        .code
        .extend([MOVE, 0, sum, ADDI, 0, 3, TO_SLOT, 1, 0]);
    region.code.extend([NOP, LOADR, 0, address, MOVE, to, 0]);
    region.code.extend([FROM_SLOT, 1, sum, ADDI, sum, 1]);
    exit(&mut region, 3);
    let mut words = vec![0; PAGE_WORDS];
    words[..PROGRAM.len()].copy_from_slice(&PROGRAM);
    let disk = Disk::default();
    let kept = Kept::open(&disk, IDENTITY, Room::of(8 << 20));
    for device in [false, true] {
        let setup = Setup {
            program: &PROGRAM,
            // It is entered by the link of the first unit.
            limit: 1,
            device,
            marking: true,
            ..DEVICE
        };
        for has_region in [false, true] {
            ready(setup, Some(&kept), |machine, vcpu, runtime, translator| {
                assert_eq!(runtime.run(vcpu, machine, translator), Stopped::Left);
                assert_eq!(Some(&seen(&vcpu.cpu)), machine.expected.last());
                assert_eq!(machine.by_hand, usize::from(device));
                let key = Key {
                    frame: cache::frame(FRAME, PAGE_WORDS),
                    va_page: PAGE,
                    ctx: ctx(vcpu),
                };
                assert_eq!(machine.cache.has_region(&key, 1), has_region || device);
                if !has_region && !device {
                    let image = Image::new(&region, &words).unwrap();
                    kept.add_region(key.ctx, &[(0, PageDigest::of(&words))], &image);
                }
            });
        }
    }
}
