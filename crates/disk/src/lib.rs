//! Reads a virtio disk as a system's driver does, and says where the time of one read goes.
//!
//! The driver keeps to what macOS's does with this disk: one queue of 256, one interrupt for it by a message, a request in one
//! descriptor that points to a table of others, and as few doorbells and interrupts as the two sides ask each other for. It
//! runs in a virtual machine of its own without a system: as a case of `bare` on ARM, and as this crate's own program on x86-64,
//! so that both do the same on the same QEMU.
#![no_std]

pub mod measure;
pub mod pci;
pub mod storm;
pub mod virtio;

/// What the driver needs of the machine around it.
pub trait Machine {
    /// Reads a register of a PCI device on the first bus.
    fn config(&self, device: u32, register: u32) -> u32;
    fn configure(&self, device: u32, register: u32, value: u32);
    /// The address by which this code reaches physical memory, a device's too.
    fn reach(&self, physical: u64) -> *mut u8;
    /// Free addresses for the registers of PCI devices.
    fn window(&self) -> u64;
    /// Where a device writes what to raise the interrupt.
    fn message(&self) -> (u64, u32);
    /// The clock, read in its place among the other instructions.
    fn now(&self) -> u64;
    /// What was written before is seen by a device before what is written next, and nothing after is read before.
    fn barrier(&self);
    /// Of the clock, in a second.
    fn hertz(&self) -> u64;
    /// How many interrupts the CPU has taken and ended.
    fn interrupts(&self) -> u32;
    /// Lets the CPU sleep while that is `known`.
    fn sleep(&self, known: u32);
}
