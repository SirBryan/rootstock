//! The guest CPU as translated code sees it (docs/interfaces.md, section 3): its place in memory, the
//! host register each ARM register has while code runs, and the forms NZCV takes on the way.
#![no_std]

mod flags;
mod plan;
mod vcpu;

pub use flags::{ARITHMETIC, Flags, Nzcv, to_arm, to_eflags};
pub use plan::{Features, Plan, host};
pub use vcpu::{BIAS, Cpu, HOST_REGS, Parts, Private, Ready, Shown, Vcpu};
