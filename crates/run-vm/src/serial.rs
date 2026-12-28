//! A PL011 serial port, as Arm's reference manual for it (DDI 0183) describes it, as far as a
//! kernel's driver looks. Pure logic: the machine brings the accesses and moves the line.
//!
//! What is sent is gone at once, so the transmitter is always empty. The receiver holds what is typed
//! until the guest reads it: more than the 16 places of the real one, so nothing is lost.
use std::collections::VecDeque;

const DATA: u64 = 0x00;
const FLAGS: u64 = 0x18;
const RAW: u64 = 0x3c;
const MASKED: u64 = 0x40;
const CLEAR: u64 = 0x44;
const MASK: u64 = 0x38;
const LEVELS: u64 = 0x34;
const LINE_CONTROL: u64 = 0x2c;
const CONTROL: u64 = 0x30;

/// Flags: the transmitter is empty, the receiver full or empty.
const TX_EMPTY: u32 = 1 << 7;
const RX_FULL: u32 = 1 << 6;
const RX_EMPTY: u32 = 1 << 4;
/// Interrupts: something to read, room to write, something to read for a while.
const RX: u32 = 1 << 4;
const TX: u32 = 1 << 5;
const RX_TIMEOUT: u32 = 1 << 6;
const FIFO: usize = 16;
/// The peripheral's and the cell's identity, a byte to a register, as revision 1.5 has them.
const IDENTITY: [u8; 8] = [0x11, 0x10, 0x34, 0x00, 0x0d, 0xf0, 0x05, 0xb1];

#[derive(Clone, Default)]
pub(crate) struct Serial {
    typed: VecDeque<u8>,
    raw: u32,
    mask: u32,
    /// The registers that only keep what is written: the rates, line control, control, FIFO levels, DMA.
    kept: [u32; 0x50 / 4],
}

impl Serial {
    pub(crate) fn new() -> Serial {
        let mut serial = Serial::default();
        serial.kept[CONTROL as usize / 4] = 0x300;
        serial.kept[LEVELS as usize / 4] = 0x12;
        serial
    }

    /// Whether the interrupt line is up.
    pub(crate) fn line(&self) -> bool {
        self.raw & self.mask != 0
    }

    /// The guest reads a register.
    pub(crate) fn read(&mut self, offset: u64) -> u32 {
        match offset {
            DATA => {
                let byte = self.typed.pop_front();
                self.received();
                byte.unwrap_or(0).into()
            }
            FLAGS => {
                let empty = if self.typed.is_empty() { RX_EMPTY } else { 0 };
                let full = if self.typed.len() >= FIFO { RX_FULL } else { 0 };
                TX_EMPTY | empty | full
            }
            MASK => self.mask,
            RAW => self.raw,
            MASKED => self.raw & self.mask,
            0..0x50 if offset.is_multiple_of(4) => self.kept[offset as usize / 4],
            0xfe0..0x1000 if offset.is_multiple_of(4) => {
                IDENTITY[(offset as usize - 0xfe0) / 4].into()
            }
            _ => 0,
        }
    }

    /// The guest writes a register. Gives the byte it sends, if that is what it does.
    pub(crate) fn write(&mut self, offset: u64, value: u32) -> Option<u8> {
        match offset {
            DATA => {
                // All is sent, so there is room for more, which is an event of its own.
                self.raw |= TX;
                return Some(value as u8);
            }
            CLEAR => self.raw &= !value,
            MASK => self.mask = value & 0x7ff,
            LINE_CONTROL | CONTROL | LEVELS | 0x20..=0x28 | 0x48 if offset.is_multiple_of(4) => {
                self.kept[offset as usize / 4] = value & 0xffff;
            }
            _ => (),
        }
        None
    }

    /// Somebody types.
    pub(crate) fn typed(&mut self, bytes: &[u8]) {
        self.typed.extend(bytes);
        self.received();
    }

    /// Both of the receiver's interrupts say whether there is something to read: nobody has to wait
    /// for the FIFO to fill.
    fn received(&mut self) {
        if self.typed.is_empty() {
            self.raw &= !(RX | RX_TIMEOUT);
        } else {
            self.raw |= RX | RX_TIMEOUT;
        }
    }
}

/// What tells whether the guest has heard of what was typed.
impl std::fmt::Display for Serial {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (unread, Serial { raw, mask, .. }) = (self.typed.len(), self);
        write!(
            f,
            "{unread} bytes not read, interrupts {raw:#x}, of which {mask:#x} may raise its line"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_sent_and_there_is_always_room() {
        let mut serial = Serial::new();
        assert_eq!(serial.write(DATA, 0x141), Some(0x41));
        assert_eq!(serial.read(FLAGS), TX_EMPTY | RX_EMPTY);
    }

    #[test]
    fn the_line_follows_what_is_typed_until_it_is_read() {
        let mut serial = Serial::new();
        serial.typed(b"ab");
        assert!(!serial.line(), "nobody has asked for it");
        serial.write(MASK, RX | RX_TIMEOUT);
        assert!(serial.line());
        // A driver may clear the event before it has read all: there is still something.
        assert_eq!(serial.read(DATA), 0x61);
        serial.write(CLEAR, RX_TIMEOUT);
        assert!(serial.line());
        assert_eq!(serial.read(FLAGS) & RX_EMPTY, 0);
        assert_eq!(serial.read(DATA), 0x62);
        assert!(!serial.line());
        assert_eq!(serial.read(FLAGS) & RX_EMPTY, RX_EMPTY);
    }

    #[test]
    fn a_driver_that_waits_for_room_gets_its_interrupt_after_the_first_byte() {
        let mut serial = Serial::new();
        serial.write(MASK, TX);
        assert!(!serial.line());
        serial.write(DATA, 0x41);
        assert!(serial.line());
        assert_eq!(serial.read(MASKED), TX);
        serial.write(CLEAR, TX);
        assert!(!serial.line());
    }

    #[test]
    fn a_kernel_finds_out_what_it_is() {
        let mut serial = Serial::new();
        let bytes =
            [0xfe0, 0xfe4, 0xfe8, 0xfec, 0xff0, 0xff4, 0xff8, 0xffc].map(|at| serial.read(at));
        assert_eq!(
            u32::from_le_bytes([0, 1, 2, 3].map(|n| bytes[n] as u8)),
            0x0034_1011
        );
        assert_eq!(
            u32::from_le_bytes([4, 5, 6, 7].map(|n| bytes[n] as u8)),
            0xb105_f00d
        );
        serial.write(LINE_CONTROL, 0x70);
        assert_eq!(serial.read(LINE_CONTROL), 0x70);
    }
}
