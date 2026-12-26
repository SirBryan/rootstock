//! What the recorded cases do not show of system instructions.
#![cfg(target_arch = "x86_64")]

use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use run_user::Tester;
use state::{Features, Plan};
use xlate::Translator;

/// `mrs x1, DCZID_EL0`
const READ_BLOCK_SIZE: u32 = 0xd53b_00e1;
/// `dc zva, x0`
const CLEAR_BLOCK: u32 = 0xd50b_7420;

/// One test, as a process has room for one tester.
#[test]
fn a_cleared_block_is_64_bytes_and_faults_at_the_address_it_was_named_by() {
    let plan = Plan::new(Features::default());
    let mut tester = Tester::new(Translator::new(plan.clone()), plan).unwrap();
    let mut run = |word, x0| {
        let mut bytes = Box::new([7; WINDOW_BYTES]);
        let mut state = State {
            x: [0; 31],
            sp: 0,
            pc: CODE_AT,
            nzcv: 0,
            v: [1; 32],
            fpcr: 0,
            fpsr: 0,
        };
        state.x[0] = x0;
        let before = state;
        let mut memory = Window {
            at: WINDOW_AT,
            bytes: &mut bytes,
        };
        let outcome = tester.run(&[word], &mut state, &mut memory);
        if outcome != Outcome::Done {
            assert_eq!(state, before);
        }
        (outcome, state.x[1], bytes)
    };
    let (outcome, size, _) = run(READ_BLOCK_SIZE, 0);
    assert_eq!((outcome, 4 << size), (Outcome::Done, 64));
    for inside in [0, 1, 40, 63] {
        let (outcome, _, bytes) = run(CLEAR_BLOCK, WINDOW_AT + 128 + inside);
        assert_eq!(outcome, Outcome::Done);
        let cleared = |at: &usize| (128..192).contains(at);
        assert!((0..WINDOW_BYTES).all(|at| bytes[at] == if cleared(&at) { 0 } else { 7 }));
        // This is what an M3 says; ARM has the fault at the address in the register.
        let va = WINDOW_AT + WINDOW_BYTES as u64 + inside;
        assert_eq!(run(CLEAR_BLOCK, va).0, Outcome::Fault { va, write: true });
    }
}
