//! The driver: virtio 1.2's disk on PCI, with the split queue.
use crate::Machine;
use crate::pci::Places;

/// Offsets in the common registers.
mod common {
    pub(super) const FEATURES_OF: u64 = 0;
    pub(super) const OFFERED: u64 = 4;
    pub(super) const TAKEN_OF: u64 = 8;
    pub(super) const TAKEN: u64 = 12;
    pub(super) const STATUS: u64 = 20;
    pub(super) const QUEUE: u64 = 22;
    pub(super) const SIZE: u64 = 24;
    pub(super) const MESSAGE: u64 = 26;
    pub(super) const ENABLE: u64 = 28;
    pub(super) const DOORBELL: u64 = 30;
    pub(super) const TABLE: u64 = 32;
    pub(super) const ASKED: u64 = 40;
    pub(super) const DONE: u64 = 48;
}

/// Of the features: most segments in a request, block size, flush, write cache, discard, zeroes; indirect descriptors, the
/// two sides' indices for doorbells and interrupts, and version 1. macOS takes these.
const FEATURES: u64 =
    1 << 2 | 1 << 6 | 1 << 9 | 1 << 11 | 1 << 13 | 1 << 14 | 1 << 28 | 1 << 29 | 1 << 32;
const SEEN: u8 = 1;
const DRIVER: u8 = 2;
const READY: u8 = 4;
const FEATURES_FIT: u8 = 8;

const NEXT: u16 = 1;
const WRITES: u16 = 2;
const INDIRECT: u16 = 4;

pub const SECTOR: u64 = 512;
/// A request's memory is in pieces, one for each page of macOS's.
pub const PAGE: u64 = 16 << 10;
const QUEUE: u16 = 256;
/// Requests that are out at once, at most.
pub const SLOTS: u64 = 16;
/// Bytes that one request may read.
pub const MOST: u64 = 256 << 10;
/// Memory that the driver takes: its queue, a table of descriptors for each slot, and what is read.
pub const MEMORY: u64 = DATA + SLOTS * MOST;
const ASKED: u64 = 0x1000;
const DONE: u64 = 0x2000;
const TABLES: u64 = 0x1_0000;
const TABLE: u64 = 0x1000;
/// Behind a slot's table: the request's head and its answer.
const HEAD: u64 = 0xc00;
const ANSWER: u64 = 0xc10;
const DATA: u64 = 0x10_0000;

/// What a request is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// So many bytes from a sector on.
    Read { sector: u64, len: u64 },
    /// The disk's name, which QEMU knows without reading.
    Name,
}

pub struct Disk<'a, M> {
    pub machine: &'a M,
    /// The driver's memory, physical.
    memory: u64,
    doorbell: *mut u16,
    asked: u16,
    /// The entry with the disk's message.
    message: u64,
    /// Of the disk, in sectors.
    pub sectors: u64,
}

impl<'a, M: Machine> Disk<'a, M> {
    /// `memory`: [`MEMORY`] bytes of zeros at a physical address, whole pages of 64 KiB.
    pub fn new(machine: &'a M, places: Places, memory: u64) -> Option<Disk<'a, M>> {
        let mut disk = Disk {
            machine,
            memory,
            doorbell: core::ptr::null_mut(),
            asked: 0,
            message: places.message,
            sectors: 0,
        };
        let register = |at: u64| places.common + at;
        disk.put::<u8>(register(common::STATUS), 0);
        while disk.get::<u8>(register(common::STATUS)) != 0 {}
        disk.put(register(common::STATUS), SEEN | DRIVER);
        for half in 0..2u32 {
            disk.put(register(common::FEATURES_OF), half);
            let offered = disk.get::<u32>(register(common::OFFERED));
            let wanted = (FEATURES >> (32 * half)) as u32;
            if offered & wanted != wanted {
                return None;
            }
            disk.put(register(common::TAKEN_OF), half);
            disk.put(register(common::TAKEN), wanted);
        }
        disk.put(register(common::STATUS), SEEN | DRIVER | FEATURES_FIT);
        if disk.get::<u8>(register(common::STATUS)) & FEATURES_FIT == 0 {
            return None;
        }
        disk.put(register(common::QUEUE), 0u16);
        if disk.get::<u16>(register(common::SIZE)) < QUEUE {
            return None;
        }
        disk.put(register(common::SIZE), QUEUE);
        disk.put(register(common::MESSAGE), 0u16);
        if disk.get::<u16>(register(common::MESSAGE)) != 0 {
            return None;
        }
        for (at, table) in [
            (common::TABLE, 0),
            (common::ASKED, ASKED),
            (common::DONE, DONE),
        ] {
            let to = memory + table;
            disk.put(register(at), to as u32);
            disk.put(register(at + 4), (to >> 32) as u32);
        }
        let number = disk.get::<u16>(register(common::DOORBELL));
        disk.doorbell = machine
            .reach(places.notify + u64::from(number) * u64::from(places.apart))
            .cast();
        disk.put(register(common::ENABLE), 1u16);
        disk.put(
            register(common::STATUS),
            SEEN | DRIVER | FEATURES_FIT | READY,
        );
        disk.sectors = disk.get(places.own);
        Some(disk)
    }

    fn at<T>(&self, physical: u64) -> *mut T {
        self.machine.reach(physical).cast()
    }

    fn get<T>(&self, physical: u64) -> T {
        // SAFETY: a register of the device, or memory of the driver's own; both hold plain numbers.
        unsafe { self.at::<T>(physical).read_volatile() }
    }

    fn put<T>(&self, physical: u64, value: T) {
        // SAFETY: as above. The device writes only to what a request gives it.
        unsafe { self.at::<T>(physical).write_volatile(value) };
    }

    fn descriptor(&self, at: u64, to: u64, len: u64, flags: u16, next: u16) {
        self.put(at, to);
        self.put(at + 8, len as u32);
        self.put(at + 12, flags);
        self.put(at + 14, next);
    }

    /// The memory of a slot's data, physical.
    #[must_use]
    pub fn data(&self, slot: u64) -> u64 {
        self.memory + DATA + slot * MOST
    }

    /// Writes a request into a slot, which has none that is out, and puts it into the queue.
    pub fn ask(&mut self, slot: u64, ask: Ask) {
        let table = self.memory + TABLES + slot * TABLE;
        let (kind, sector, len) = match ask {
            Ask::Read { sector, len } => (0u32, sector, len),
            Ask::Name => (8, 0, 20),
        };
        self.put(table + HEAD, u64::from(kind));
        self.put(table + HEAD + 8, sector);
        self.put(table + ANSWER, 0xffu8);
        self.descriptor(table, table + HEAD, 16, NEXT, 1);
        let mut last = 1;
        for from in (0..len).step_by(PAGE as usize) {
            let at = table + 16 * u64::from(last);
            self.descriptor(
                at,
                self.data(slot) + from,
                PAGE.min(len - from),
                NEXT | WRITES,
                last + 1,
            );
            last += 1;
        }
        self.descriptor(table + 16 * u64::from(last), table + ANSWER, 1, WRITES, 0);
        self.descriptor(
            self.memory + 16 * slot,
            table,
            16 * (u64::from(last) + 1),
            INDIRECT,
            0,
        );
        self.put(
            self.memory + ASKED + 4 + 2 * u64::from(self.asked % QUEUE),
            slot as u16,
        );
        self.asked = self.asked.wrapping_add(1);
    }

    /// Has the disk see what was put into the queue. Whether it wants the doorbell for it.
    pub fn show(&mut self, before: u16) -> bool {
        self.machine.barrier();
        self.put(self.memory + ASKED + 2, self.asked);
        self.machine.barrier();
        let wanted = self.seen();
        self.asked.wrapping_sub(wanted).wrapping_sub(1) < self.asked.wrapping_sub(before)
    }

    pub fn ring(&self) {
        // SAFETY: the queue's doorbell, a register of the device.
        unsafe { self.doorbell.write_volatile(0) };
    }

    /// How many requests were put into the queue so far.
    #[must_use]
    pub fn asked(&self) -> u16 {
        self.asked
    }

    /// How many the disk has taken out of it, as far as it tells: it wants a doorbell for the next.
    #[must_use]
    pub fn seen(&self) -> u16 {
        self.get(self.memory + DONE + 4 + 8 * u64::from(QUEUE))
    }

    /// How many it has done.
    #[must_use]
    pub fn done(&self) -> u16 {
        self.get(self.memory + DONE + 2)
    }

    /// The disk is to send its interrupt once so many are done.
    pub fn tell_at(&self, done: u16) {
        self.put(
            self.memory + ASKED + 4 + 2 * u64::from(QUEUE),
            done.wrapping_sub(1),
        );
        self.machine.barrier();
    }

    /// Where the queue says how many are done, and where it is told [when to tell](Disk::tell_at), less 1: for an interrupt's handler.
    #[must_use]
    pub fn counts(&self) -> [*mut u16; 2] {
        let tell = ASKED + 4 + 2 * u64::from(QUEUE);
        [DONE + 2, tell].map(|at| self.machine.reach(self.memory + at).cast())
    }

    /// Forbids or allows the disk's message. One that is due meanwhile is sent once it is allowed again.
    pub fn forbid(&self, on: bool) {
        self.put(self.message + 12, u32::from(on));
    }

    /// Raises the disk's interrupt as the disk does, by a write of its message, where the machine takes one from the CPU too.
    pub fn raise(&self) {
        let (to, what) = self.machine.message();
        self.put(to, what);
    }

    /// Whether a slot's request went well.
    #[must_use]
    pub fn is_well(&self, slot: u64) -> bool {
        self.get::<u8>(self.memory + TABLES + slot * TABLE + ANSWER) == 0
    }

    /// The first 8 bytes of a page of what a slot has read.
    #[must_use]
    pub fn word(&self, slot: u64, at: u64) -> u64 {
        self.get(self.data(slot) + at)
    }
}
