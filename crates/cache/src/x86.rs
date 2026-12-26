//! What the cache knows of x86-64's encoding: displacements, relocations, and the stub of an exit.

use alloc::vec::Vec;

use unit::{Exit, JMP, Reloc, Unit};

use crate::{Addresses, ExitId, Key};

/// `mov eax, exit; jmp Link`.
pub(crate) const EXIT_STUB_LEN: u32 = 10;

/// The displacement from the end of the 4 bytes at `at` to `to`.
pub(crate) fn displacement(at: u64, to: u64) -> Option<u32> {
    let distance = to.wrapping_sub(at.wrapping_add(4)).cast_signed();
    i32::try_from(distance).ok().map(i32::cast_unsigned)
}

/// The unit's code as it is at `base`, or `None` if something is out of reach.
pub(crate) fn relocate(
    unit: &Unit,
    key: &Key,
    base: u64,
    addresses: &dyn Addresses,
) -> Option<Vec<u8>> {
    let mut code = unit.code.clone();
    let near = |at: u32, to: Option<u64>| displacement(base + u64::from(at), to?);
    for reloc in &unit.relocs {
        match *reloc {
            Reloc::GuestPc { at, add } => {
                put(
                    &mut code,
                    at,
                    &key.va_page.wrapping_add_signed(add).to_le_bytes(),
                );
            }
            Reloc::Stub { at, id } => {
                let to = near(at, addresses.stub(id, key.ctx))?;
                put(&mut code, at, &to.to_le_bytes());
            }
            Reloc::Known { at, id } => {
                let to = near(at, addresses.known(id, key.ctx))?;
                put(&mut code, at, &to.to_le_bytes());
            }
        }
    }
    Some(code)
}

/// Points each exit at a stub of its own behind the code, which asks for the link. `link` is in reach
/// of all of them.
pub(crate) fn write_exits(code: &mut Vec<u8>, unit: &Unit, exits: &[ExitId], base: u64, link: u64) {
    for (Exit { host, .. }, id) in unit.exits.iter().zip(exits) {
        let stub = code.len() as u32;
        put(code, host + 1, &(stub - (host + 5)).to_le_bytes());
        code.push(0xb8); // mov eax, imm32
        code.extend(id.0.to_le_bytes());
        code.push(JMP);
        let at = base + code.len() as u64;
        code.extend((link.wrapping_sub(at + 4) as u32).to_le_bytes());
    }
}

fn put(code: &mut [u8], at: u32, bytes: &[u8]) {
    code[at as usize..][..bytes.len()].copy_from_slice(bytes);
}
