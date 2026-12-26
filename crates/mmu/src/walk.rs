//! From an ARM virtual address to the page behind it, or to the fault an ARM CPU raises.
use crate::regime::{Half, Regime};

/// Memory that holds page tables.
pub trait Tables {
    /// The eight bytes at physical address `at`, a multiple of eight, read at once. `None`: there is
    /// no memory.
    fn read(&self, at: u64) -> Option<u64>;
}

impl<T: Tables + ?Sized> Tables for &T {
    fn read(&self, at: u64) -> Option<u64> {
        (**self).read(at)
    }
}

/// What is asked of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Fetch,
}

/// A level of the tables, 0 to 3, as fault codes give it.
pub type Level = u8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The address leads outside of physical memory's width.
    AddressSize,
    /// There is no mapping.
    Translation,
    /// The mapping's access flag is clear.
    AccessFlag,
    /// The mapping doesn't allow it.
    Permission,
    /// A table lies where there is no memory.
    External,
}

/// Why an access does not go through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub reason: Reason,
    pub level: Level,
}

impl Fault {
    /// The fault status code of ESR_EL1 and PAR_EL1.
    pub fn status(self) -> u8 {
        let kind = match self.reason {
            Reason::AddressSize => 0b00_0000,
            Reason::Translation => 0b00_0100,
            Reason::AccessFlag => 0b00_1000,
            Reason::Permission => 0b00_1100,
            Reason::External => 0b01_0100,
        };
        kind | self.level
    }
}

/// What a mapping allows, both levels at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attributes {
    /// EL0 may read it. EL1 always may.
    pub user: bool,
    /// Those who may read it may also write it.
    pub write: bool,
    pub run_user: bool,
    pub run_kernel: bool,
    /// The same in every address space.
    pub global: bool,
    /// Mapped as a device's memory.
    pub device: bool,
    /// The memory attribute's byte of MAIR, and the shareability bits, as PAR_EL1 returns them.
    pub memory: u8,
    pub shareability: u8,
}

/// A mapping: `1 << bits` bytes at `va` are those at `pa`, both multiples of that size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leaf {
    pub va: u64,
    pub pa: u64,
    pub bits: u32,
    pub level: Level,
    pub allows: Attributes,
}

impl Leaf {
    /// The physical address that `va` is at.
    pub fn at(&self, va: u64) -> u64 {
        self.pa | va & ((1 << self.bits) - 1)
    }

    /// Whether EL0 (`user`) or EL1 may do this. `pan` keeps EL1's data accesses off what EL0 may
    /// touch.
    ///
    /// # Errors
    /// The permission fault it raises instead.
    pub fn check(&self, access: Access, user: bool, pan: bool) -> Result<(), Fault> {
        let a = &self.allows;
        let allowed = match (access, user) {
            (Access::Read, true) => a.user,
            (Access::Write, true) => a.user && a.write,
            (Access::Fetch, true) => a.run_user,
            (Access::Read, false) => !(pan && a.user),
            (Access::Write, false) => a.write && !(pan && a.user),
            (Access::Fetch, false) => a.run_kernel,
        };
        if allowed {
            Ok(())
        } else {
            Err(Fault {
                reason: Reason::Permission,
                level: self.level,
            })
        }
    }
}

const fn ones(from: u32, to: u32) -> u64 {
    ((1 << to) - 1) & !((1 << from) - 1)
}

/// Finds the mapping of `va`, an address without a tag. What the mapping allows is for
/// [`Leaf::check`] to say, but where EL0 has nothing at all in this half, `user` alone faults here.
///
/// # Errors
/// The fault that any access to `va` raises.
pub fn walk<T: Tables>(tables: &T, r: &Regime, va: u64, user: bool) -> Result<Leaf, Fault> {
    let fault = |reason, level| Err(Fault { reason, level });
    if !r.on {
        if va >> r.pa_bits != 0 {
            return fault(Reason::AddressSize, 0);
        }
        // A page of the smallest size: nothing says more about its neighbours.
        let page = va & !0xfff;
        let allows = Attributes {
            user: true,
            write: true,
            run_user: true,
            run_kernel: true,
            global: true,
            device: false,
            memory: 0,
            shareability: 2,
        };
        return Ok(Leaf {
            va: page,
            pa: page,
            bits: 12,
            level: 0,
            allows,
        });
    }
    let (half, high) = r.half(va);
    let Some(h) = half else {
        return fault(Reason::Translation, 0);
    };
    let above = va >> h.bits;
    if above != if high { u64::MAX >> h.bits } else { 0 } || user && h.el1_only {
        return fault(Reason::Translation, 0);
    }
    let physical = ones(0, r.pa_bits);
    if h.table & !physical != 0 {
        return fault(Reason::AddressSize, 0);
    }
    let (grain, stride) = (h.granule.bits(), h.granule.stride());
    let mut table = h.table;
    // What the tables above the mapping take away: EL0's access, writing, running at EL0 and at EL1.
    let (mut no_user, mut read_only, mut no_run_user, mut no_run_kernel) =
        (false, false, false, false);
    let mut width = h.bits;
    for level in h.first..=3 {
        let shift = grain + (3 - level) * stride;
        let index = va >> shift & ones(0, width - shift);
        width = shift;
        let Some(entry) = tables.read(table + index * 8) else {
            return fault(Reason::External, level as Level);
        };
        let is_table = entry & 3 == 3 && level < 3;
        let is_leaf = if level == 3 {
            entry & 3 == 3
        } else {
            entry & 3 == 1 && blocks(&h, level)
        };
        if !is_table && !is_leaf {
            return fault(Reason::Translation, level as Level);
        }
        let to = entry & ones(if is_table { grain } else { shift }, 48);
        if to & !physical != 0 {
            return fault(Reason::AddressSize, level as Level);
        }
        if is_table {
            table = to;
            if !h.flat_permissions {
                no_user |= entry >> 61 & 1 != 0;
                read_only |= entry >> 62 & 1 != 0;
                no_run_user |= entry >> 60 & 1 != 0;
                no_run_kernel |= entry >> 59 & 1 != 0;
            }
            continue;
        }
        if entry >> 10 & 1 == 0 {
            return fault(Reason::AccessFlag, level as Level);
        }
        let user = entry >> 6 & 1 != 0 && !no_user;
        let write = entry >> 7 & 1 == 0 && !read_only;
        let memory = (r.mair >> (8 * (entry >> 2 & 7))) as u8;
        let never = r.writable_never_runs && write;
        let allows = Attributes {
            user,
            write,
            run_user: entry >> 54 & 1 == 0 && !no_run_user && !(never && user),
            // What EL0 can write, EL1 never runs.
            run_kernel: entry >> 53 & 1 == 0 && !no_run_kernel && !never && !(user && write),
            global: entry >> 11 & 1 == 0,
            device: memory & 0xf0 == 0,
            memory,
            shareability: (entry >> 8 & 3) as u8,
        };
        // A run of entries that says of itself that it is one mapping, where its addresses do too.
        let run = shift
            + if entry >> 52 & 1 != 0 {
                run_bits(&h, level)
            } else {
                0
            };
        let bits = if (va >> shift ^ to >> shift) & ones(0, run - shift) == 0 {
            run
        } else {
            shift
        };
        let within = !ones(0, bits);
        return Ok(Leaf {
            va: va & within,
            pa: to & within,
            bits,
            level: level as Level,
            allows,
        });
    }
    // The loop ends at level 3, where every entry is a mapping or a fault.
    fault(Reason::Translation, 3)
}

/// Whether an entry of this level can be a block, with addresses of 48 bits.
fn blocks(h: &Half, level: u32) -> bool {
    use crate::regime::Granule::{K4, K16, K64};
    match h.granule {
        K4 => level == 1 || level == 2,
        K16 | K64 => level == 2,
    }
}

/// How many address bits a run of contiguous entries adds at this level.
fn run_bits(h: &Half, level: u32) -> u32 {
    use crate::regime::Granule::{K4, K16, K64};
    match (h.granule, level) {
        (K4, _) => 4,
        (K16, 2) | (K64, _) => 5,
        (K16, _) => 7,
    }
}
