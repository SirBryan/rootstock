//! ARM instructions done in Rust on the registers in memory, for what x86 has no short sequence for,
//! and for what its own instructions answer otherwise than ARM's.

mod float;
mod fp;
mod vector;

use state::Cpu;

/// Does the instruction `word` on the registers, but for the PC: what `Stub::Op(0)` asks for, and
/// what the runtime does after a floating-point exception of the host's CPU. False if there is no
/// code for it here; then nothing has changed.
pub(crate) fn operate(cpu: &mut Cpu, word: u32) -> bool {
    let inst = a64::decode(word);
    fp::operate(cpu, &inst) || vector::operate(cpu, &inst)
}
