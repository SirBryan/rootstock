//! What a static arm64 Linux program needs around it, but for the running of its code: loading its
//! file, the stack it starts with, and the answers to its system calls.
//!
//! [`Process::load`] puts a program into memory and says where it starts. Whoever runs its code
//! then hands every SVC to [`Process::call`], and does what the [`Outcome`] says. Guest memory is
//! reached through [`Memory`] alone, and files, output, time and chance through [`Os`]; [`StdOs`] is
//! the one of an ordinary process.
//!
//! One process of one thread, which sees a read-only file system. What isn't supported is reported
//! through [`Os::unsupported`], and the program gets ENOSYS.
#![forbid(unsafe_code)]

mod calls;
mod elf;
mod load;
mod memory;
mod os;
mod signals;
mod space;
mod std_os;

#[cfg(test)]
mod fakes;

pub use calls::{Ending, Outcome};
pub use elf::{ElfError, Image, Segment};
pub use load::{LoadError, Machine, Process, Program, Start};
pub use memory::{ADDRESS_LIMIT, Fault, Memory, PageSize, Refused, Rights};
pub use os::{Clock, Entry, Errno, Os, Status};
pub use space::Space;
pub use std_os::StdOs;
