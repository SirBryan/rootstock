//! Reads ARM page tables and says what the x86 ones should hold.
//!
//! - `regime`: the registers that say how addresses are translated.
//! - `walk`: from an ARM virtual address to the page behind it, or to the fault an ARM CPU raises.
//! - `shadow`: one vCPU's x86 page tables, filled from ARM's page by page, and how the vCPUs learn
//!   that an ARM mapping is gone.
//! - `tlbi`: what each `TLBI` instruction drops.
//!
//! No entry to the hardware and no unsafe code: page tables are read through a trait, so the tests
//! run in an ordinary process.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod regime;
mod shadow;
mod tlbi;
mod walk;

pub use el1::{Access, Attributes, Fault, Leaf, Level, Reason, Registers};
pub use regime::{Granule, Half, Refused, Regime};
pub use shadow::{Failed, Filled, Hardware, Key, Op, SETS, Shadow, Shape, unwritten};
pub use tlbi::tlbi;
pub use walk::{LastTable, Tables, Walker, walk};
