//! What the cache knows of x86-64's encoding: displacements, relocations, and the stub of an exit.

use unit::{CALL, JMP, Reloc};

use crate::area::Room;
use crate::extents::GRAIN;
use crate::{Addresses, Key, NONE};

/// The stub of an exit, `call Link` and the exit's data. Nothing of it is aligned.
pub(crate) const EXIT_LEN: u32 = EXIT_CALL + 12;
/// The call, whose return address is that of the data.
pub(crate) const EXIT_CALL: u32 = 5;
/// Where in the data is to which word the exit goes, from its unit's page on, an `i32`: no branch reaches a quarter as far.
pub(crate) const EXIT_WORD: u32 = 0;
/// How many bytes in front of the data the displacement of the exit's jump is.
pub(crate) const EXIT_BACK: u32 = 4;
/// The index of its link, or [`NONE`].
pub(crate) const EXIT_LINK: u32 = 8;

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
/// `mov rax, imm64`, and the place of the `jmp` behind it.
pub(crate) const SHUT_OPCODE: [u8; 2] = [0x48, 0xb8];
pub(crate) const SHUT_JMP: u32 = 10;
/// And the ARM address.
const GATE_PC: u32 = 15;

/// How far into its first [`GRAIN`] a unit begins that may have a gate in front of it. A multiple of 4, as its displacements are to
/// be aligned.
pub(crate) const FRONT: u32 = 16;
/// The two parts that [`front_gate`] makes.
pub(crate) const FRONT_GATE_LEN: u32 = 13;
pub(crate) const SHUT_LEN: u32 = 15;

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

/// Points the exit with this displacement at a stub of its own, which asks for the link: a call, and behind it the exit's data.
/// It goes to `word` of its page. Both are places in the room, and `link` is in reach.
pub(crate) fn write_exit(room: &mut Room<'_>, displacement: u32, stub: u32, word: i32, link: u64) {
    room.copy(
        displacement,
        &stub.wrapping_sub(displacement + 4).to_le_bytes(),
    );
    let mut code = [0; EXIT_LEN as usize];
    code[0] = CALL;
    let data = stub + EXIT_CALL;
    let mut put = |at: u32, value: u32| put(&mut code, at, &value.to_le_bytes());
    put(1, link.wrapping_sub(room.run(data)) as u32);
    put(EXIT_CALL + EXIT_WORD, word.cast_unsigned());
    put(EXIT_CALL + EXIT_BACK, data - displacement);
    put(EXIT_CALL + EXIT_LINK, NONE);
    room.copy(stub, &code);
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
    put(GATE_SHUT, &SHUT_OPCODE); // mov rax, imm64
    put(GATE_PC, &pc.to_le_bytes());
    put(23, &[JMP]);
    put(24, &near(24, walk));
    code
}

/// The same for the first entry of a unit, in two parts. The first is right in front of the entry, which an open gate falls
/// through to, so it is on the way there already and takes no jump and no line of its own. The other is at `shut`.
pub(crate) fn front_gate(
    entry: u64,
    flag: u32,
    pc: u64,
    shut: u64,
    walk: u64,
) -> ([u8; FRONT_GATE_LEN as usize], [u8; SHUT_LEN as usize]) {
    let near = |from: u64, to: u64| (to.wrapping_sub(from + 4) as u32).to_le_bytes();
    let mut front = [0; FRONT_GATE_LEN as usize];
    put(&mut front, 0, &GATE_OPCODE); // cmp byte ptr [rbp + disp32], imm8
    put(&mut front, GATE_FLAG, &flag.to_le_bytes());
    put(&mut front, 6, &[0, 0x0f, 0x84]); // je, to the other part
    put(&mut front, 9, &near(entry - 4, shut));
    let mut end = [0; SHUT_LEN as usize];
    put(&mut end, 0, &SHUT_OPCODE); // mov rax, imm64
    put(&mut end, 2, &pc.to_le_bytes());
    put(&mut end, SHUT_JMP, &[JMP]);
    put(&mut end, 11, &near(shut + 11, walk));
    (front, end)
}

/// Where the gate at an offset of an area leads to. `load` reads 4 bytes of that. A gate in front of a unit lies where no other
/// does.
pub(crate) fn behind_gate(gate: u32, load: impl FnOnce(u32) -> u32) -> u32 {
    if gate % GRAIN == FRONT - FRONT_GATE_LEN {
        return gate + FRONT_GATE_LEN;
    }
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
        const AT: u64 = 0x1_0000;
        let mut code = [0; 3 * GRAIN as usize];
        code[32..60].copy_from_slice(&gate_to(AT + 32, 0, 0, 0, 0));
        // And one in front of a unit, with its other part at the end of that.
        let unit = GRAIN + FRONT;
        let (front, end) = front_gate(AT + u64::from(unit), 0, 0, AT + 150, 0);
        put(&mut code, unit - FRONT_GATE_LEN, &front);
        put(&mut code, 150, &end);
        let into = |at| in_gate(AT + at, |at| code[(at - AT) as usize]);
        for (start, shut) in [(32, 45), (67, 150)] {
            assert_eq!([start, start + 7].map(into), [Some(0), Some(7)]);
            assert_eq!([shut, shut + 10].map(into), [Some(GATE_SHUT), Some(23)]);
        }
        // No gate is there yet, and none can be.
        assert_eq!([4, 31, 0, 60, 80].map(into), [None; 5]);
    }
}
