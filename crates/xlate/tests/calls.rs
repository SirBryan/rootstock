//! Calls: where the return stack has no room for one more, and what flags do behind them.
#![cfg(target_arch = "x86_64")]

use a64_tests::{CODE_AT, Disturbance, Disturbed, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::Tester;
use state::{Features, Plan};

/// Pairs that a return stack holds until a push finds no room.
const PAIRS: u32 = 4095;

/// Calls so often without a return, then sets X30 and calls a function with this word: one that adds 1 to X2 and returns.
fn program(calls: u32, call: u32) -> [u32; 9] {
    [
        0xd280_0001 | calls << 5, // mov x1, #calls
        0x9400_0001,              // bl to the next one
        0xf100_0421,              // subs x1, x1, #1
        0x54ff_ffc1,              // b.ne to the call
        0x1000_007e,              // adr x30, function
        call,
        0x1400_0003, // b to the end
        0x9100_0442, // function: add x2, x2, #1
        0xd65f_03c0, // ret
    ]
}

/// The push is done again in an empty stack, but the call is not begun anew: X30 is the old one before it and the new one
/// behind it, wherever an interrupt comes.
#[test]
fn a_call_with_a_full_return_stack_is_done_once() {
    const BL: u32 = 0x9400_0002;
    const BLR_X30: u32 = 0xd63f_03c0;
    let at = |word: u64| CODE_AT + 4 * word;
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    for call in [BL, BLR_X30] {
        let words = program(PAIRS, call);
        // The program counters at which an interrupt was taken after so many host instructions, if it came at all.
        let mut stopped = |after: u32| {
            let mut state = State {
                x: [0; 31],
                sp: 0,
                pc: CODE_AT,
                nzcv: 0,
                v: [0; 32],
                fpcr: 0,
                fpsr: 0,
            };
            let mut memory = Box::new([0; WINDOW_BYTES]);
            let mut window = Window {
                at: WINDOW_AT,
                bytes: &mut memory,
            };
            let mut found = None;
            let mut seen = |state: &mut State, _: &[u8; WINDOW_BYTES]| {
                let word = (state.pc - CODE_AT) / 4;
                found = Some(word);
                let (link, sum) = match word {
                    0..=4 => return,
                    5 => (at(7), 0),
                    7 => (at(6), 0),
                    _ => (at(6), 1),
                };
                assert_eq!(
                    (state.x[30], state.x[2]),
                    (link, sum),
                    "{call:#x}, at word {word}"
                );
            };
            let by = Disturbance::Interrupt(after);
            let outcome = tester.run_disturbed(&words, &mut state, &mut window, by, &mut seen);
            assert_eq!(outcome, Outcome::Done);
            assert_eq!((state.pc, state.x[30], state.x[2]), (at(9), at(6), 1));
            found
        };
        let (mut within, mut beyond) = (0, 40 * PAIRS);
        while beyond - within > 1 {
            let middle = within.midpoint(beyond);
            if stopped(middle).is_some() {
                within = middle;
            } else {
                beyond = middle;
            }
        }
        // From the last round of the loop to the end.
        let mut words: Vec<u64> = (within - 24..=within).filter_map(stopped).collect();
        words.dedup();
        let all = words.windows(4).any(|words| words == [5, 7, 8, 6]);
        assert!(
            all,
            "{call:#x}: not before every instruction, but {words:?}"
        );
    }
}

/// Where a call comes back EFLAGS change, and nobody's flags may be in them: a function's last ones reach its caller.
#[test]
fn flags_that_a_function_leaves_reach_its_caller() {
    const ZCV: u32 = 0x7000_0000;
    let words = [
        0x9400_0003, // bl function
        0xd53b_4204, // mrs x4, nzcv
        0x1400_0003, // b to the end
        0xab03_0042, // function: adds x2, x2, x3
        0xd65f_03c0, // ret
    ];
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let mut stops = 0;
    for after in 0.. {
        let mut state = State {
            x: [0; 31],
            sp: 0,
            pc: CODE_AT,
            nzcv: 0,
            v: [0; 32],
            fpcr: 0,
            fpsr: 0,
        };
        (state.x[2], state.x[3]) = (1 << 63, 1 << 63);
        let mut memory = Box::new([0; WINDOW_BYTES]);
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut memory,
        };
        let mut came = false;
        let mut seen = |state: &mut State, _: &[u8; WINDOW_BYTES]| {
            came = true;
            let word = (state.pc - CODE_AT) / 4;
            let flags = if matches!(word, 0 | 3) { 0 } else { ZCV };
            assert_eq!(state.nzcv, flags, "at word {word}");
        };
        let by = Disturbance::Interrupt(after);
        let outcome = tester.run_disturbed(&words, &mut state, &mut window, by, &mut seen);
        assert_eq!(outcome, Outcome::Done);
        assert_eq!((state.x[2], state.x[4]), (0, u64::from(ZCV)));
        if !came {
            break;
        }
        stops += 1;
    }
    assert!(stops > 10, "only {stops} places");
}
