//! Text to the serial port.
use core::fmt::{self, Write};

use bare::SERIAL;

use crate::mmu::reach;

/// The PL011's data and flag registers.
const DATA: u64 = SERIAL;
const FLAGS: u64 = SERIAL + 0x18;
const FULL: u32 = 1 << 5;

pub(crate) struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            // SAFETY: the serial port is there, and reading its flags changes nothing.
            while unsafe { reach::<u32>(FLAGS).read_volatile() } & FULL != 0 {}
            // SAFETY: as above; a write sends one byte.
            unsafe { reach::<u32>(DATA).write_volatile(u32::from(byte)) };
        }
        Ok(())
    }
}

/// Writes a line. One vCPU writes at a time: the programs see to it.
macro_rules! say {
    ($($text:tt)*) => {{
        use core::fmt::Write;
        // The serial port takes everything.
        let _ = writeln!(crate::serial::Serial, $($text)*);
    }};
}
