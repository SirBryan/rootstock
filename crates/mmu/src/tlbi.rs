//! What each `TLBI` instruction drops.
use crate::regime::{Granule, Regime};
use crate::shadow::Op;

/// What a `TLBI` of EL1's own translation drops, by the CRm and op2 of its word and the value of its
/// register, and whether on all vCPUs. The forms of CRn 9, which only wait for less, are the same.
/// `None`: there is no such instruction.
///
/// Those for the last level alone may drop more than ARM asks for, and those for the outer shareable
/// domain are for all vCPUs too. The hint of a level (TTL) isn't looked at: where it is wrong nothing
/// need go, and here every level does.
pub fn tlbi(crm: u16, op2: u16, value: u64, regime: &Regime) -> Option<(Op, bool)> {
    let (all, range) = match crm {
        1 | 3 => (true, false),
        2 | 5 => (true, true),
        6 => (false, true),
        7 => (false, false),
        _ => return None,
    };
    let asid = (value >> 48) as u16;
    let asid = match op2 {
        1 | 5 => Some(asid),
        3 | 7 => None,
        0 if !range => return Some((Op::All, all)),
        2 if !range => return Some((Op::Space(asid), all)),
        _ => return None,
    };
    let (va, len) = if range {
        let page = match value >> 46 & 3 {
            1 => Granule::K4,
            2 => Granule::K16,
            3 => Granule::K64,
            _ => return None,
        };
        let (scale, count) = (value >> 44 & 3, (value >> 39 & 31) + 1);
        // The number of a page: 37 bits, with their sign.
        let first = ((value << 27) as i64 >> 27) as u64;
        (
            first << page.bits(),
            count << (5 * scale + 1) << page.bits(),
        )
    } else {
        // Bits 55 to 12 of the address, with their sign.
        let va = ((value << 20) as i64 >> 8) as u64;
        // The low bits say nothing where pages are larger than 4 KiB, and without a half to say how
        // large they are, the largest is meant.
        let half = regime.half(va).0;
        let page = half.map_or(Granule::K64, |half| half.granule).bits();
        (va >> page << page, 1 << page)
    };
    Some((Op::Range { asid, va, len }, all))
}
