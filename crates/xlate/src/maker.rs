//! The translator with the settings of a machine.

use a64::{Addr, Inst, Reg};
use state::Plan;
use unit::{Ctx, Hints, Peek, Unit};

use crate::{Buffers, Request, translate_with};

/// ARM instructions in a unit at most. A longer region ends in an exit to its rest.
pub(crate) const LIMIT: u32 = 512;
/// The bytes that making a unit, placing it and keeping it ask of an allocator at most, which gives them in powers of
/// two. Most of these requests can't be refused, so whoever has less makes room before it translates.
/// `tests/memory.rs` holds it.
pub const MOST_BYTES: usize = 5 << 19;

/// Makes units for one machine's plan.
#[derive(Clone, Debug)]
pub struct Maker {
    plan: Plan,
    buffers: Buffers,
}

impl Maker {
    #[must_use]
    pub fn new(plan: Plan) -> Maker {
        Maker {
            plan,
            buffers: Buffers::default(),
        }
    }

    /// Makes the unit entered at `words[entry]`. `out` is empty.
    pub fn make(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        hints: &Hints<'_>,
        peek: &mut dyn Peek,
        out: &mut Unit,
    ) {
        let request = Request {
            words,
            entry,
            ctx,
            tagged: hints.tagged,
            ends: hints.ends,
            ways: hints.ways,
            plan: &self.plan,
            limit: LIMIT,
        };
        translate_with(&mut self.buffers, &request, peek, out);
    }
}

/// The register that an instruction which accesses memory has its address from, or most of it.
#[must_use]
pub fn base(inst: &Inst) -> Option<Reg> {
    Some(match *inst {
        Inst::Load { addr, .. }
        | Inst::Store { addr, .. }
        | Inst::VLoad { addr, .. }
        | Inst::VStore { addr, .. } => match addr {
            Addr::Imm { rn, .. } | Addr::Reg { rn, .. } => rn,
        },
        Inst::LoadPair { rn, .. }
        | Inst::StorePair { rn, .. }
        | Inst::VLoadPair { rn, .. }
        | Inst::VStorePair { rn, .. }
        | Inst::LoadAuth { rn, .. }
        | Inst::LoadEx { rn, .. }
        | Inst::StoreEx { rn, .. }
        | Inst::LoadExPair { rn, .. }
        | Inst::StoreExPair { rn, .. }
        | Inst::Cas { rn, .. }
        | Inst::CasPair { rn, .. }
        | Inst::Atomic { rn, .. }
        | Inst::VMulti { rn, .. }
        | Inst::VLane { rn, .. }
        | Inst::VLoadDup { rn, .. }
        | Inst::Load64 { rn, .. }
        | Inst::Store64 { rn, .. }
        | Inst::Store64Status { rn, .. } => rn,
        Inst::Sys { rt, .. } => rt,
        _ => return None,
    })
}
