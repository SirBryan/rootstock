//! Where things are in the monitor's slot: 512 GiB of the high half, one entry of the top-level
//! table, in which an ARM kernel must have nothing.
//!
//! | From the slot's start | What |
//! |---|---|
//! | 0 | The monitor's own memory: guest-physical address `p`, below 4 GiB, at `own + p` |
//! | 32 GiB | The ARM system's memory: ARM-physical address `a` at `ram + a` |
//! | 256 GiB | The image: text, constants, data, each with its own permission |
//! | 288 GiB | Each vCPU's own data and stacks ([`percpu`](crate::percpu)) |
//! | 320 GiB | Ring 3's window: each vCPU's ARM registers and return stack ([`vcpus`](crate::vcpus)) |
//! | 352 GiB | Ring 0's window: the same |
//! | 384 GiB | EL0's stubs, translated code and lookup tables ([`code`](crate::code)) |
//! | 416 GiB | EL1's |
//! | 448 GiB | The translation file ([`store`](crate::store)) |
//!
//! Each begins at a random distance from its place, and so does the slot, among those that Linux
//! and macOS leave empty: Linux uses the high half's first slots for a map of memory and those from
//! 384 on for its own mappings, macOS the last four.
use crate::lock::Once;
use crate::x86;

pub(crate) const PAGE: u64 = 4096;
pub(crate) const LARGE: u64 = 2 << 20;
pub(crate) const GIB: u64 = 1 << 30;
const SLOT_BITS: u32 = 39;

/// The slots to choose from.
const FIRST: u64 = 288;
const SLOTS: u64 = 64;
/// The ARM system's memory ends below this ARM-physical address.
pub(crate) const RAM_END: u64 = 192 * GIB;
/// Of the translation file no more than this is used, as a start looks at the header of each batch, every 64 KiB or so. A file that
/// is longer can be used further once that is no longer so.
pub(crate) const STORE_MAX: u64 = 4 * GIB;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    /// The index in the top-level table.
    pub(crate) slot: usize,
    pub(crate) own: u64,
    pub(crate) ram: u64,
    pub(crate) image: u64,
    pub(crate) percpu: u64,
    /// Ring 3's and ring 0's.
    pub(crate) windows: [u64; 2],
    /// Where EL0's and EL1's translated code runs.
    pub(crate) code: [u64; 2],
    pub(crate) store: u64,
}

impl Layout {
    pub(crate) fn choose() -> Layout {
        let slot = FIRST + random() % SLOTS;
        let start = 0xffff << 48 | slot << SLOT_BITS;
        let page = || random() % (16 * GIB / PAGE) * PAGE;
        let large = || random() % (16 * GIB / LARGE) * LARGE;
        Layout {
            slot: slot as usize,
            own: start + random() % 28 * GIB,
            ram: start + (32 + random() % 32) * GIB,
            image: start + 256 * GIB + large(),
            percpu: start + 288 * GIB + page(),
            windows: [320, 352].map(|at| start + at * GIB + page()),
            code: [384, 416].map(|at| start + at * GIB + large()),
            store: start + 448 * GIB + large(),
        }
    }

    /// Whether the address is in the monitor's slot.
    pub(crate) fn holds(&self, va: u64) -> bool {
        va >> SLOT_BITS == self.own >> SLOT_BITS
    }
}

/// Set by the first vCPU before anyone crosses over.
static LAYOUT: Once<Layout> = Once::new();

pub(crate) fn set(layout: Layout) {
    LAYOUT.set(layout);
}

pub(crate) fn get() -> &'static Layout {
    LAYOUT.get()
}

/// From the CPU's generator, and from the clock where it has none or it does not answer.
fn random() -> u64 {
    let mut value = 0;
    if x86::cpuid(1, 0).ecx & 1 << 30 != 0 {
        for _ in 0..10 {
            // SAFETY: CPUID says that the CPU has the instruction.
            if unsafe { core::arch::x86_64::_rdrand64_step(&mut value) } == 1 {
                break;
            }
        }
    }
    (value ^ x86::rdtsc()).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 20
}
