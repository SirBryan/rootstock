//! What whoever starts the monitor and the monitor itself agree on.
//!
//! QEMU's `virt` machine starts it, with KVM and an ARMv8.0 CPU, as a flat file in place of a kernel. The
//! ARM system gets the machine's memory from its start on, at the same addresses, and the monitor the rest
//! above it: [`Boot`] first, then at the next multiple of [`IMAGE_ALIGN`] the file, and behind that what it
//! uses. The machine's own interrupt controller, a GICv2, is the monitor's. The system sees a GICv3 at the
//! addresses in `Boot`, which the monitor answers for. The serial port is the machine's.
#![no_std]

/// "arm64 m\0"
pub const MAGIC: u64 = u64::from_le_bytes(*b"arm64 m\0");
/// Where the machine's memory begins.
pub const MEMORY: u64 = 0x4000_0000;
/// The file is loaded, and entered, at a multiple of this.
pub const IMAGE_ALIGN: u64 = 2 << 20;

/// At the start of the monitor's memory, a multiple of [`IMAGE_ALIGN`]. The file is at the next one.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Boot {
    pub magic: u64,
    pub cpus: u64,
    /// The bytes of memory that the system has, from [`MEMORY`] on.
    pub ram: u64,
    /// And those that the monitor has behind them.
    pub own: u64,
    /// The system's first instruction, and its X0 there.
    pub entry: u64,
    pub x0: u64,
    /// The distributor of the system's GICv3, and its redistributors.
    pub gicd: u64,
    pub gicr: u64,
    /// Not 0: the system has PAN and UAO. Each switch of PAN then costs it another set of page tables.
    pub pan: u64,
    /// What the system's counter counts in a second, no more than the machine's own. 0: the same, and then the
    /// system reads the machine's.
    pub counter_hz: u64,
    /// Not 0: the system has FEAT_LSE2, so 16 aligned bytes are loaded and stored in one step. On a CPU without it each such
    /// store, but to the stack, then takes up to 37 cycles more, and it has to be one that loads them in one step, as a Cortex-A72.
    pub lse2: u64,
}

impl Boot {
    /// As it lies in memory.
    #[must_use]
    pub fn bytes(&self) -> [u8; size_of::<Boot>()] {
        let words = [
            self.magic,
            self.cpus,
            self.ram,
            self.own,
            self.entry,
            self.x0,
            self.gicd,
            self.gicr,
            self.pan,
            self.counter_hz,
            self.lse2,
        ];
        let mut bytes = [0; size_of::<Boot>()];
        for (to, word) in bytes.as_chunks_mut().0.iter_mut().zip(words) {
            *to = word.to_le_bytes();
        }
        bytes
    }
}
