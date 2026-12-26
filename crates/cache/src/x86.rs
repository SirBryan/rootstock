//! What the cache knows of x86-64's encoding: displacements, relocations, and the stub of an exit.

use alloc::vec::Vec;

use unit::{Exit, JMP, Reloc};

use crate::{Addresses, ExitId, Key};

/// `mov eax, exit; jmp Link`.
pub(crate) const EXIT_STUB_LEN: u32 = 10;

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
                let to = near(at, addresses.stub(id, key.ctx))?;
                put(code, at, &to.to_le_bytes());
            }
            Reloc::Known { at, id } => {
                let to = near(at, addresses.known(id, key.ctx))?;
                put(code, at, &to.to_le_bytes());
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

fn put(code: &mut [u8], at: u32, bytes: &[u8]) {
    code[at as usize..][..bytes.len()].copy_from_slice(bytes);
}
