//! Where the ARM machine's devices are, in ARM physical addresses. QEMU's `virt` has them there too.

/// The interrupt controller, which the monitor answers for: its distributor, and what each vCPU has.
pub(crate) const GICD: u64 = 0x0800_0000;
pub(crate) const GICD_LEN: u64 = 0x1_0000;
pub(crate) const GICR: u64 = 0x080a_0000;
pub(crate) const GICR_LEN: u64 = 0x2_0000;
/// The serial port, and its interrupt line, an SPI from 0.
pub(crate) const SERIAL: u64 = 0x0900_0000;
pub(crate) const SERIAL_LEN: u64 = 0x1000;
pub(crate) const SERIAL_SPI: u32 = 1;
