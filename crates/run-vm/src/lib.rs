//! A small virtual machine for the monitor, without QEMU: memory, vCPUs, a serial port, interrupt
//! lines, and an end that is always reached. The monitor's tests run in it.
//!
//! It keeps `abi`'s side of the start and the calls. [`flat`] makes the monitor's file from the
//! linker's.
mod image;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod kvm;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod machine;

pub use image::flat;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use machine::{Control, End, Machine, Outcome};

/// What was attempted, and why it failed.
#[derive(Debug)]
pub struct Error(String);

impl Error {
    fn new(text: impl Into<String>) -> Error {
        Error(text.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}
