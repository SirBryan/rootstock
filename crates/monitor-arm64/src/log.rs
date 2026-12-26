//! Lines on the serial port, which the ARM system has too, and the end after a fault of our own.
use core::fmt::{Arguments, Write};
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};

use crate::lock::Lock;
use crate::{start, way};

/// The PL011's data register, and in its flags: the queue is full.
const DATA: u64 = 0x0900_0000;
const FLAGS: u64 = DATA + 0x18;
const FULL: u32 = 1 << 5;

static WRITER: Lock<()> = Lock::new(());

struct Port;

impl Write for Port {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for byte in text.bytes() {
            // SAFETY: the port's flags, which change nothing when they are read.
            while unsafe { way::load(start::at(FLAGS), 4) } as u32 & FULL != 0 {}
            // SAFETY: a byte to send.
            unsafe { way::store(start::at(DATA), 4, byte.into()) };
        }
        Ok(())
    }
}

/// One line. It leaves the virtual machine for each byte, so nothing hot calls it.
pub(crate) fn say(text: Arguments) {
    let _writer = WRITER.lock();
    let _ = Port.write_fmt(format_args!("monitor: {text}\n"));
}

/// The monitor cannot go on: says why, and switches the machine off.
pub(crate) fn crash(why: Arguments) -> ! {
    static CRASHED: AtomicBool = AtomicBool::new(false);
    // A second one, or one inside this, has nothing to add. The lock may be ours.
    if !CRASHED.swap(true, SeqCst) {
        let number = start::number();
        let _ = Port.write_fmt(format_args!("\nmonitor: crash on vCPU {number}: {why}\n"));
    }
    way::off()
}
