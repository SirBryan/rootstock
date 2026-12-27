//! What the cache knows of x86-64's encoding: displacements, relocations, and the stub of an exit.

use unit::{JMP, Reloc};

use crate::area::Room;
use crate::{Addresses, Area, ExitId, Key};

/// `mov eax, exit; jmp Link`.
pub(crate) const EXIT_STUB_LEN: u32 = 10;

/// What [`gate_to`] makes.
pub(crate) const GATE_LEN: u32 = 28;
/// How it begins: `cmp byte ptr [rbp + disp32], imm8`.
pub(crate) const GATE_OPCODE: [u8; 2] = [0x80, 0xbd];
/// Where in it is how far the byte is.
const GATE_FLAG: u32 = 2;
/// The displacement to the unit's entry.
const GATE_IN: u32 = 9;
/// What it goes on with when it is shut.
pub const GATE_SHUT: u32 = 13;
/// And the ARM address.
const GATE_PC: u32 = 15;

/// The displacement from the end of the 4 bytes at `at` to `to`.
pub(crate) fn displacement(at: u64, to: u64) -> Option<u32> {
    let distance = to.wrapping_sub(at.wrapping_add(4)).cast_signed();
    i32::try_from(distance).ok().map(i32::cast_unsigned)
}

/// Makes the unit at `start` of the area what it is there. `None` if something is out of reach.
pub(crate) fn relocate(
    room: &mut Room<'_>,
    relocs: impl Iterator<Item = Reloc>,
    key: &Key,
    addresses: &dyn Addresses,
) -> Option<()> {
    for reloc in relocs {
        let (at, to) = match reloc {
            Reloc::GuestPc { at, add } => {
                let pc = key.va_page.wrapping_add_signed(add);
                room.copy(at, &pc.to_le_bytes());
                continue;
            }
            Reloc::Stub { at, id } => (at, addresses.stub(id, key.ctx)),
            Reloc::Known { at, id } => (at, addresses.known(id, key.ctx)),
        };
        let to = displacement(room.run(at), to?)?;
        room.copy(at, &to.to_le_bytes());
    }
    Some(())
}

/// Points the exit with this displacement at a stub of its own, which asks for the link once it is [named](name_exit). Both are
/// places in the room, and `link` is in reach.
pub(crate) fn write_exit(room: &mut Room<'_>, exit: u32, stub: u32, link: u64) {
    room.copy(exit, &stub.wrapping_sub(exit + 4).to_le_bytes());
    let mut code = [0; EXIT_STUB_LEN as usize];
    code[0] = 0xb8; // mov eax, imm32
    code[5] = JMP;
    let end = room.run(stub) + u64::from(EXIT_STUB_LEN);
    put(&mut code, 6, &(link.wrapping_sub(end) as u32).to_le_bytes());
    room.copy(stub, &code);
}

/// Says which exit a stub in the area is for. Nobody runs it yet.
pub(crate) fn name_exit(area: &mut Area, stub: u32, id: ExitId) {
    area.copy(stub + 1, &id.0.to_le_bytes());
}

/// A way into a unit for code from elsewhere, to be at the address `at`: to `entry` if the byte is not 0 that is so
/// far from the state register, and otherwise to `walk`, with the ARM address `pc`. Both are in reach of the area. Flags of
/// the CPU and `rax` mean nothing where a unit is entered.
pub(crate) fn gate_to(
    at: u64,
    entry: u64,
    flag: u32,
    pc: u64,
    walk: u64,
) -> [u8; GATE_LEN as usize] {
    let mut code = [0; GATE_LEN as usize];
    let mut put = |from: u32, bytes: &[u8]| put(&mut code, from, bytes);
    let near =
        |from: u32, to: u64| (to.wrapping_sub(at + u64::from(from) + 4) as u32).to_le_bytes();
    put(0, &GATE_OPCODE);
    put(GATE_FLAG, &flag.to_le_bytes());
    put(6, &[0, 0x0f, 0x85]); // jne, to the unit
    put(GATE_IN, &near(GATE_IN, entry));
    put(GATE_SHUT, &[0x48, 0xb8]); // mov rax, imm64
    put(GATE_PC, &pc.to_le_bytes());
    put(23, &[JMP]);
    put(24, &near(24, walk));
    code
}

/// Where the gate at an offset of an area leads to. `load` reads 4 bytes of that.
pub(crate) fn behind_gate(gate: u32, load: impl FnOnce(u32) -> u32) -> u32 {
    let at = gate + GATE_IN;
    (at + 4).wrapping_add(load(at))
}

fn put(code: &mut [u8], at: u32, bytes: &[u8]) {
    code[at as usize..][..bytes.len()].copy_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::in_gate;

    #[test]
    fn an_address_in_a_gate_is_told_from_one_beside_it() {
        const BLOCK: u64 = 0x1_0000;
        let mut block = [0; 64];
        block[32..60].copy_from_slice(&gate_to(BLOCK + 32, 0, 0, 0, 0));
        let into = |at| in_gate(BLOCK + at, |at| block[(at - BLOCK) as usize]);
        assert_eq!([into(32), into(59)], [Some(0), Some(27)]);
        // No gate is there yet, and none can be.
        assert_eq!([into(4), into(31), into(0), into(60)], [None; 4]);
    }
}
