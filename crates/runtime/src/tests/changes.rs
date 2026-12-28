//! Another vCPU writes other code to the page while this one looks for a unit of it, makes one, or has them from the translation file. It says so
//! once it has written.
//!
//! This one may have gone on with the old code by then, but nothing that it makes of old words may stay as if it were of the new ones: none
//! of these units would ever be compared again, and the old program would run for as long as they are there.

use super::*;

const OLD: [u32; 8] = with(1);
const NEW: [u32; 8] = with(2);

/// The first two words are the same, so the page may keep their units and get others beside them, or a region where one of them is.
const fn with(operand: u32) -> [u32; 8] {
    [
        word(ADD, 1, 1),
        word(ADD, 1, 0),
        word(ADD, operand, 2),
        word(SVC, 1, 0),
        word(ADD, operand, 0),
        word(SVC, 1, 0),
        word(ADD, operand, 1),
        word(SVC, 2, 0),
    ]
}

/// Has the file know a region for each of the two programs, here with words of one page alone. It is entered at the second word, by the
/// link of the unit before: who comes from elsewhere enters none.
fn add_regions(kept: &Kept<'_>) {
    let setup = Setup {
        program: &OLD,
        ..DEVICE
    };
    ready(setup, Some(kept), |_, vcpu, _, translator| {
        let ctx = ctx(vcpu);
        let mut peek = |at: i64, to: &mut [u8]| {
            to.copy_from_slice(&memory(PAGE.wrapping_add_signed(at)).to_le_bytes());
            true
        };
        for program in [OLD, NEW] {
            let mut words = vec![0; PAGE_WORDS];
            words[..program.len()].copy_from_slice(&program);
            let mut unit = Unit::default();
            assert!(translator.translate(&words, 1, ctx, &Hints::NONE, &mut peek, &mut unit));
            let image = Image::new(&unit, &words).unwrap();
            kept.add_region(ctx, &[(0, PageDigest::of(&words))], &image);
        }
    });
}

/// Has the page change at the `at`th moment of a run, and the program run once more. `looks`: the other vCPU looks for code there at once,
/// and has the page's units compared. Whether there were so many moments.
fn is_changed(
    (at, looks): (u32, bool),
    was_there: bool,
    limit: usize,
    kept: Option<&Kept<'_>>,
) -> bool {
    let setup = Setup {
        program: &OLD,
        limit,
        device: false,
        // Regions are entered by them.
        marking: true,
        ..DEVICE
    };
    ready(setup, kept, |machine, vcpu, runtime, translator| {
        let mut run = |machine: &mut Machine<'_>| {
            *vcpu = Vcpu::RESET;
            vcpu.cpu.pc = PAGE;
            machine.expected = expected(machine.program, seen(&vcpu.cpu));
            assert_eq!(runtime.run(vcpu, machine, translator), Stopped::Left);
            seen(&vcpu.cpu)
        };
        if was_there {
            run(machine);
            // Only its bytes say then that the units are as good as before.
            machine.cache.drop_frame(FRAME);
        }
        machine.wrong = Some(false);
        machine.change = Some((at, &NEW, looks));
        run(machine);
        let is_changed = machine.change.take().is_none();
        machine.wrong = None;
        let last = run(machine);
        assert_eq!(Some(&last), machine.expected.last());
        is_changed
    })
}

#[test]
fn what_is_made_of_a_page_that_changes_meanwhile_does_not_stay() {
    let disk = Disk::default();
    for limit in [1, OLD.len()] {
        for is_kept in [false, true] {
            let kept = is_kept.then(|| Kept::open(&disk, IDENTITY, Room::of(8 << 20)));
            if let Some(kept) = &kept {
                // It has units of both programs then, which a page gets at once.
                assert!(is_changed((1, false), true, limit, Some(kept)));
                add_regions(kept);
            }
            for (was_there, looks) in [(false, false), (false, true), (true, false), (true, true)] {
                let mut count = 0;
                while is_changed((count + 1, looks), was_there, limit, kept.as_ref()) {
                    count += 1;
                }
                assert!(count > 4, "{count} moments");
            }
        }
    }
}
