//! One instruction for the optimizer's code, by the emitters that units are made with.

use alloc::vec::Vec;
use core::mem::take;

use a64::Inst;
use state::Plan;
use unit::{Ctx, Reloc, Unit};

use super::{Buffers, Cold, Emit, Emitter, Uncovered};
use crate::asm::{Asm, Near};
use crate::region::Region;
use crate::vector::Zeros;

/// One instruction for code that is made otherwise, which has its operands where `plan` says.
pub(crate) struct Alone<'a> {
    pub(crate) plan: &'a Plan,
    pub(crate) ctx: Ctx,
    pub(crate) word: u32,
    /// It, and those behind it that may be done with it.
    pub(crate) some: &'a [Inst],
    /// The flags that are read behind them.
    pub(crate) live: u8,
}

/// What there is to know of the code that [`Alone::emit`] made. The flags that it reads, and those that it sets, are in `Cpu.flags`.
pub(crate) struct Made {
    /// Where the first change of the ARM CPU's state ends.
    pub(crate) changed: Option<u32>,
    pub(crate) loses_flags: bool,
    /// The jumps out, where nothing has changed: whoever goes there has the instruction done elsewhere.
    pub(crate) out: Vec<Near>,
    pub(crate) relocs: Vec<Reloc>,
    pub(crate) zeros: Zeros,
    /// How many of them it does.
    pub(crate) count: usize,
}

impl Alone<'_> {
    /// Adds the code to what `asm` has, by what is known of the vector registers. `None`: it needs the runtime, or rows of its own.
    /// Then whatever is behind `asm` is of no use.
    pub(crate) fn emit(self, asm: Asm, zeros: Zeros, emit: Emit) -> (Asm, Option<Made>) {
        let region = Region::of_some(self.word, self.some, self.live);
        let (mut out, mut buffers) = (Unit::default(), Buffers::default());
        let mut emitter = Emitter::new(self.plan, self.ctx, &region, &mut out, &mut buffers);
        (emitter.asm, *emitter.zeros.for_good()) = (asm, zeros);
        emitter.start();
        let done = self.some.first().ok_or(Uncovered);
        let done = done.and_then(|inst| emit(&mut emitter, inst));
        if emitter.made_flags && self.live != 0 {
            // In the row of the instruction, whose last change this is.
            emitter.save(self.word, 0);
            emitter.out.side.pop();
        }
        let stays = |cold: &Cold| !cold.changed && cold.brings.is_none();
        let is_whole = done.is_ok()
            && emitter.out.side.is_empty()
            && emitter.out.exits.is_empty()
            && emitter.displaced.is_none()
            && !emitter.wants_saved
            && emitter.cold.iter().all(stays);
        let made = is_whole.then(|| Made {
            changed: emitter.asm.changed(),
            loses_flags: emitter.lost.or(emitter.asm.flags_lost()).is_some() || emitter.made_flags,
            out: emitter.cold.iter().map(|cold| cold.from).collect(),
            relocs: take(&mut emitter.out.relocs),
            count: usize::from(emitter.fused),
            zeros: *emitter.zeros,
        });
        // Nor may it count from the first of its words where it is: the word may be another page's, wherever that is.
        let is_ours = |reloc: &Reloc| !matches!(reloc, Reloc::Stub { .. } | Reloc::GuestPc { .. });
        let made = made.filter(|made| made.relocs.iter().all(is_ours));
        (emitter.asm, made)
    }
}
