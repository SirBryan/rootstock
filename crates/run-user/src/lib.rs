//! Runs translated code in an ordinary x86-64 process, on Linux and on macOS (docs/interfaces.md,
//! sections 2 and 6).
//!
//! [`Code`] is the memory units are placed in, with the stubs they call. A [`Thread`] enters them and
//! says why they left. A [`Region`] is guest memory, at the address the guest knows it by.
//! [`Tester`] puts them together for the instruction tests.
//!
//! On any other host the crate is empty: there is nothing in it that such a CPU could run.

#[cfg(target_arch = "x86_64")]
mod code;
#[cfg(target_arch = "x86_64")]
mod memory;
#[cfg(target_arch = "x86_64")]
mod tester;
#[cfg(target_arch = "x86_64")]
mod thread;

#[cfg(target_arch = "x86_64")]
pub use code::Code;
#[cfg(target_arch = "x86_64")]
pub use memory::{Error, Region};
#[cfg(target_arch = "x86_64")]
pub use tester::Tester;
#[cfg(target_arch = "x86_64")]
pub use thread::{Interrupter, Thread};
