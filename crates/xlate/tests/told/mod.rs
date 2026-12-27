//! For tests of numbers that FPCR.FZ flushes, by what an ARM chip did.

use a64_tests::{Machine, Outcome, State, Window};
use by_hand::Translator;
use run_user::Tester;

/// A machine that runs each case with FPCR.FZ once more, with FPSR telling of denormal numbers from the start. x86's own modes for them
/// are on then, which changes nothing else.
pub(crate) struct Told(pub(crate) Tester<Translator>);

impl Machine for Told {
    fn run(&mut self, words: &[u32], state: &mut State, memory: &mut Window<'_>) -> Outcome {
        const FZ: u32 = 1 << 24;
        const OPERAND: u32 = 1 << 7;
        const UNDERFLOW: u32 = 1 << 3;
        const INEXACT: u32 = 1 << 4;
        let (from, bytes) = (*state, *memory.bytes);
        let expected = self.0.run(words, state, memory);
        if from.fpcr & FZ == 0 {
            return expected;
        }
        let (to, written) = (*state, *memory.bytes);
        for told in [
            OPERAND | INEXACT,
            UNDERFLOW | INEXACT,
            OPERAND | UNDERFLOW | INEXACT,
        ] {
            (*state, *memory.bytes) = (from, bytes);
            state.fpsr |= told;
            let outcome = self.0.run(words, state, memory);
            let right = State {
                fpsr: to.fpsr | told,
                ..to
            };
            if (outcome, *state, *memory.bytes) != (expected, right, written) {
                // The one to show. It is wrong whatever it is.
                state.fpsr |= 1 << 31;
                return outcome;
            }
            *state = to;
        }
        expected
    }
}
