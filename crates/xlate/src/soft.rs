//! ARM instructions done in Rust on the registers in memory, for what x86 has no short sequence for,
//! and for what its own instructions answer otherwise than ARM's.

mod float;
mod fp;
mod lanes;
mod system;
mod vector;

use state::Cpu;

/// `Stub::Op`'s number where data addresses carry a tag; it is 0 elsewhere.
pub const TAGS: u16 = 1;

/// Does the instruction `word` on the registers, but for the PC: what `Stub::Op` asks for with 0 or
/// [`TAGS`], and what the runtime does after a floating-point exception of the host's CPU. False if there
/// is no code for it here; then nothing has changed.
///
/// It needs no unit, so the arm64 host uses it too, for what its CPU lacks.
#[must_use]
pub fn operate(cpu: &mut Cpu, number: u16, word: u32) -> bool {
    let inst = a64::decode(word);
    number <= TAGS
        && (fp::operate(cpu, &inst)
            || lanes::operate(cpu, &inst)
            || vector::operate(cpu, &inst)
            || system::operate(cpu, number == TAGS, &inst))
}
