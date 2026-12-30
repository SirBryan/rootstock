//! Where a wide machine, whose kernel has 48 bits of address in each half, has its addresses in x86's one space of 48 bits
//! (docs/interfaces.md, section 8).

/// What is added to an address for the CPU, by accesses with the rights of EL0.
pub const EL0: u64 = u64::MAX << 47;
/// A part is 2^39 bytes: what one entry of x86's top table is for.
pub const PART: u8 = 39;
/// The start of the high half.
pub const HIGH: u64 = u64::MAX << 48;

/// An address's number is its bits from here on, 8 of them: it says which TiB of its half that is.
pub const NUMBER: u8 = 40;
/// The number of all addresses in the monitor's part, `abi::WIDE_SLOT`, of the low half and of the high one. The high one's is the same in both
/// layouts, so units are the same too, and what one machine wrote to its translation file is right in the other.
pub const USERS_NUMBER: u8 = 150;
pub const KERNELS_NUMBER: u8 = 149;

/// Where Linux has what every program of 48 bits needs: its own first pages, two thirds up, and its stack and libraries, at the end.
pub const PROGRAMS: [u64; 2] = [0xaaaa_aaaa_a000, (1 << 48) - 1];

/// By how much the kernel's half begins higher than a program's. There are two, as a kernel may lie by chance where one of them has the first pages
/// of programs. No place is bad in both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    shift: u64,
}

impl Layout {
    pub const FIRST: Layout = Layout { shift: 2 << PART };
    pub const SECOND: Layout = Layout { shift: 1 << PART };

    /// What is added to an address for the CPU, by accesses with the rights of EL0 or of EL1.
    #[must_use]
    pub const fn added(self, users: bool) -> u64 {
        if users { EL0 } else { (1 << 47) + self.shift }
    }

    /// Where the CPU has an ARM address, if it has it at all. The low half is where EL0's accesses find it.
    #[must_use]
    pub const fn to_x86(self, va: u64) -> Option<u64> {
        if va >> 48 == 0 {
            Some(va.wrapping_add(self.added(true)))
        } else if va >= HIGH && va < self.shift.wrapping_neg() {
            Some(va.wrapping_add(self.added(false)))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_half_has_all_of_x86s_addresses_but_for_the_kernels_last() {
        for (layout, shift) in [(Layout::FIRST, 1 << 40), (Layout::SECOND, 1 << 39)] {
            let to_x86 = |va| layout.to_x86(va);
            assert_eq!(to_x86(0), Some(0xffff_8000_0000_0000));
            assert_eq!(to_x86((1 << 47) - 1), Some(u64::MAX));
            assert_eq!(to_x86(1 << 47), Some(0));
            assert_eq!(to_x86((1 << 48) - 1), Some(0x7fff_ffff_ffff));
            assert_eq!(to_x86(1 << 48), None);
            assert_eq!(to_x86(HIGH - 1), None);
            assert_eq!(to_x86(HIGH), Some(0xffff_8000_0000_0000 + shift));
            assert_eq!(to_x86(u64::MAX - shift), Some(0x7fff_ffff_ffff));
            assert_eq!(to_x86(shift.wrapping_neg()), None);
            assert_eq!(to_x86(u64::MAX), None);
        }
    }

    /// Units have it as a constant, and are the same in both layouts.
    #[test]
    fn an_address_in_the_monitors_part_has_its_number_in_either_layout() {
        // `abi::WIDE_SLOT`.
        const SLOT: u64 = 44;
        let number = |va: u64| (va >> NUMBER) as u8;
        for layout in [Layout::FIRST, Layout::SECOND] {
            for (users, its) in [(true, USERS_NUMBER), (false, KERNELS_NUMBER)] {
                for at in [SLOT << PART, ((SLOT + 1) << PART) - 1] {
                    let va = at.wrapping_sub(layout.added(users));
                    assert_eq!(layout.to_x86(va), Some(at));
                    assert_eq!(number(va), its);
                }
            }
        }
    }
}
