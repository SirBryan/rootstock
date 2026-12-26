//! What `cargo xtask speed` measures: small programs, each with the shape of some common kind of code,
//! compiled from this one source for x86-64 and for ARM.
//!
//! The binary beside this library runs them: made for the host it is the yardstick, and made for a bare
//! ARM CPU the one ARM program with all of them in it.
#![no_std]

#[cfg(target_os = "none")]
pub mod kernel;
mod programs;
mod room;
pub mod sum;
#[cfg(target_os = "none")]
pub mod sys;
#[cfg(target_os = "none")]
pub mod whole;

pub use room::{ROOM, Room};

/// A program: its result is the same on every CPU.
#[derive(Clone, Copy, Debug)]
pub struct Program {
    pub name: &'static str,
    pub run: fn(&mut Room<'_>) -> u64,
}

/// All of them.
pub const PROGRAMS: &[Program] = programs::ALL;
