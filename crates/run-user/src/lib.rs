//! Runs translated code in an ordinary x86-64 process, on Linux and on macOS (docs/interfaces.md,
//! sections 2 and 6).
//!
//! `Code` is the memory units are placed in, with the stubs they call. A `Thread` enters them and
//! says why they left. `Tester` puts them together for the instruction tests, and `run` for a whole
//! program, which `run-user PROGRAM [ARGS...]` starts.
//!
//! On any other host the crate is empty: there is nothing in it that such a CPU could run.

#[cfg(target_arch = "x86_64")]
mod code;
#[cfg(target_arch = "x86_64")]
mod features;
#[cfg(target_arch = "x86_64")]
mod guest;
#[cfg(target_arch = "x86_64")]
mod limit;
#[cfg(target_arch = "x86_64")]
mod memory;
#[cfg(target_arch = "x86_64")]
mod program;
#[cfg(all(test, target_arch = "x86_64"))]
mod small;
#[cfg(target_arch = "x86_64")]
mod store;
#[cfg(target_arch = "x86_64")]
mod tester;
#[cfg(target_arch = "x86_64")]
mod thread;
#[cfg(all(test, target_arch = "x86_64"))]
mod words;

#[cfg(target_arch = "x86_64")]
pub use code::Code;
#[cfg(target_arch = "x86_64")]
pub use features::features;
#[cfg(target_arch = "x86_64")]
pub use memory::Error;
#[cfg(target_arch = "x86_64")]
pub use program::{End, HWCAP, RunError, run, run_then};
#[cfg(target_arch = "x86_64")]
pub use store::{StoreFile, identity};
#[cfg(target_arch = "x86_64")]
pub use tester::Tester;
#[cfg(target_arch = "x86_64")]
pub use thread::{Interrupter, Thread};
