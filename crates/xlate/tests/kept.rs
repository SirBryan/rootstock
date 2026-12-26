//! What a recipe has in registers that an interrupt does not keep.

use a64::{Inst, decode};
use a64_tests::random::Random;
use a64_tests::table::Table;
use state::{Features, Plan};
use unit::{Ctx, Unit};
use xlate::{Request, translate};

/// A unit is asserted to need no upper half of a `ymm`, and no `k1`, where an instruction may not be
/// started again (docs/interfaces.md, section 5, rule 2). So each instruction gets the flags of the one
/// before it in EFLAGS alone, once with a reader behind it and once without.
#[test]
fn no_instruction_needs_what_an_interrupt_loses() {
    // ands x9, x10, x11; cset x12, hi; ret
    const ANDS: u32 = 0xea0b_0149;
    const CSET: u32 = 0x9a9f_97ec;
    const RET: u32 = 0xd65f_03c0;
    let table = Table::new();
    let mut random = Random(0);
    let mut unit = Unit::default();
    let every = Features::AVX512.with(Features::GFNI).with(Features::SHA);
    let plans = [Features::default(), every].map(Plan::new);
    for leaf in table.leaves.iter().filter(|leaf| leaf.decoded()) {
        for _ in 0..60 {
            let word = random.word() & !(leaf.mask | leaf.loose) | leaf.value;
            if matches!(decode(word), Inst::Undefined(_)) {
                continue;
            }
            for words in [[ANDS, word, CSET, RET], [ANDS, word, ANDS, RET]] {
                for plan in &plans {
                    let request = Request {
                        words: &words,
                        entry: 0,
                        ctx: Ctx::TBI,
                        plan,
                        limit: 8,
                    };
                    translate(&request, &mut |_, _| false, &mut unit);
                }
            }
        }
    }
}
