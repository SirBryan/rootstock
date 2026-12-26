//! The ARM system's memory, as its code and the monitor reach it.
//!
//! Only the case that the ARM MMU is off is here yet: an address is a physical one, and everybody may
//! do everything with it. So there are two tables for the machine, one for each ring, both of which
//! hold the RAM and the monitor's slot. EL1's pages are ring 0's, as PAN means nothing without the
//! MMU, and it could not reach ring 3's while PAN is set.
use crate::heap::{reach, zeroed};
use crate::layout::{self, GIB, Layout};
use crate::lock::Once;
use crate::paging::{DATA, Error, GLOBAL, USER, map};
use crate::start;
use crate::vcpus::El;

/// The top-level tables, EL0's and EL1's.
static FLAT: Once<[u64; 2]> = Once::new();

/// Makes the tables, and maps the RAM into the monitor's window under the table `bare`, which holds
/// all else that is in the slot.
pub(crate) fn make(b: &abi::Boot, l: &Layout, bare: u64) -> Result<(), Error> {
    // The first 4 GiB of ARM-physical addresses lie apart from the rest.
    let below = (4 * GIB).saturating_sub(b.ram.at).min(b.ram.len);
    let parts = [(b.ram.at, below), (b.ram.at + below, b.ram.len - below)];
    for (at, len) in parts {
        // SAFETY: the tables are new, and the window is the monitor's alone.
        unsafe { map(bare, l.ram + at, b.guest_physical(at), len, DATA)? };
    }
    let mut flat = [0; 2];
    for (root, rights) in flat.iter_mut().zip([DATA | USER, DATA]) {
        *root = zeroed(0).ok_or(Error::Memory)?;
        for (at, len) in parts {
            // Not global: the two tables differ in it.
            let flags = rights & !GLOBAL;
            // SAFETY: the tables are new, and this memory is the ARM system's to use.
            unsafe { map(*root, at, b.guest_physical(at), len, flags)? };
        }
        let slot = l.slot as u64 * 8;
        // SAFETY: both tables are ours.
        let ours = unsafe { reach(bare + slot).cast::<u64>().read() };
        // SAFETY: as above.
        unsafe { reach(*root + slot).cast::<u64>().write(ours) };
    }
    FLAT.set(flat);
    Ok(())
}

/// Where the monitor has the byte at an ARM-physical address, if it is one of the RAM.
pub(crate) fn ram(at: u64) -> Option<*mut u8> {
    let ram = start::boot().ram;
    (at.wrapping_sub(ram.at) < ram.len).then(|| (layout::get().ram + at) as *mut u8)
}

/// The table for code of `el`.
pub(crate) fn flat(el: El) -> u64 {
    FLAT.get()[el as usize]
}
