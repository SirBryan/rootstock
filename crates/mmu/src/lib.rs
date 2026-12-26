//! Reads ARM page tables.
//!
//! - `regime`: the registers that say how addresses are translated.
//! - `walk`: from an ARM virtual address to the page behind it, or to the fault an ARM CPU raises.
//!
//! No entry to the hardware and no unsafe code: page tables are read through a trait, so the tests
//! run in an ordinary process.
#![no_std]
#![forbid(unsafe_code)]

mod regime;
mod walk;

pub use regime::{Granule, Half, Refused, Regime, Registers};
pub use walk::{Access, Attributes, Fault, Leaf, Level, Reason, Tables, walk};
