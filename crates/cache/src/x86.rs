//! What the cache knows of x86-64's encoding: displacements, relocations, and the stub of an exit.

use alloc::vec::Vec;

use unit::{Exit, JMP, Reloc, Stub};

use crate::{Addresses, Area, ExitId, Gates, Key};

/// `mov eax, exit; jmp Link`.
pub(crate) const EXIT_STUB_LEN: u32 = 10;

/// What [`gate_to`] makes.
pub(crate) const GATE_LEN: u32 = 28;
/// In it the displacement to the unit's entry.
const GATE_IN: u32 = 9;

/// The displacement from the end of the 4 bytes at `at` to `to`.
pub(crate) fn displacement(at: u64, to: u64) -> Option<u32> {
    let distance = to.wrapping_sub(at.wrapping_add(4)).cast_signed();
    i32::try_from(distance).ok().map(i32::cast_unsigned)
}

/// Makes the code what it is at `base`. `None` if something is out of reach.
pub(crate) fn relocate(
    code: &mut [u8],
    relocs: &[Reloc],
    key: &Key,
    base: u64,
    addresses: &dyn Addresses,
    gates: Option<Gates>,
) -> Option<()> {
    let near = |at: u32, to: Option<u64>| displacement(base + u64::from(at), to?);
    for reloc in relocs {
        match *reloc {
            Reloc::GuestPc { at, add } => {
                put(
                    code,
                    at,
                    &key.va_page.wrapping_add_signed(add).to_le_bytes(),
                );
            }
            Reloc::Stub { at, id } => {
                let stub = match (id, gates) {
                    (Stub::Lookup, Some(gates)) => Some(gates.lookup),
                    _ => addresses.stub(id, key.ctx),
                };
                let to = near(at, stub)?;
                put(code, at, &to.to_le_bytes());
            }
            Reloc::Known { at, id } => {
                let to = near(at, addresses.known(id, key.ctx))?;
                put(code, at, &to.to_le_bytes());
            }
            Reloc::Region { at, add } => {
                if gates.is_some() {
                    let mut now = [0; 4];
                    now.copy_from_slice(&code[at as usize..][..4]);
                    let to = u32::from_le_bytes(now).wrapping_add(add);
                    put(code, at, &to.to_le_bytes());
                }
            }
        }
    }
    Some(())
}

/// Points an exit at a stub of its own, added behind the code, which asks for the link. `link` is in
/// reach.
pub(crate) fn write_exit(code: &mut Vec<u8>, exit: &Exit, id: ExitId, base: u64, link: u64) {
    let stub = code.len() as u32;
    put(code, exit.host + 1, &(stub - (exit.host + 5)).to_le_bytes());
    code.push(0xb8); // mov eax, imm32
    code.extend(id.0.to_le_bytes());
    code.push(JMP);
    let at = base + code.len() as u64;
    code.extend((link.wrapping_sub(at + 4) as u32).to_le_bytes());
}

/// A way into a region's unit for code from elsewhere, to be at the address `at`: to `entry` if the flag is set that is so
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
    put(0, &[0x80, 0xbd]); // cmp byte ptr [rbp + disp32], imm8
    put(2, &flag.to_le_bytes());
    put(6, &[0, 0x0f, 0x85]); // jne, to the unit
    put(GATE_IN, &near(GATE_IN, entry));
    put(13, &[0x48, 0xb8]); // mov rax, imm64
    put(15, &pc.to_le_bytes());
    put(23, &[JMP]);
    put(24, &near(24, walk));
    code
}

/// Where the gate at an offset of the area leads to.
pub(crate) fn behind_gate(area: &Area, gate: u32) -> u32 {
    let at = gate + GATE_IN;
    (at + 4).wrapping_add(area.load(at))
}

fn put(code: &mut [u8], at: u32, bytes: &[u8]) {
    code[at as usize..][..bytes.len()].copy_from_slice(bytes);
}
