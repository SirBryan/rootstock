//! The A64 instruction set: an instruction word to a typed [`Inst`], and what an [`Inst`] reads, writes and needs.
//!
//! ```
//! use a64::{Inst, Reg, decode};
//! let add = Inst::AddSubImm { sf: true, sub: false, s: false, rd: Reg(0), rn: Reg::SP, imm: 16 };
//! assert_eq!(decode(0x910043e0), add);
//! ```
//!
//! An instruction of an extension decodes whether or not a CPU has the extension: [`Inst::need`] names it, and where the
//! guest's ID registers lack it, the instruction is undefined there.
#![no_std]
#![forbid(unsafe_code)]

mod decode;
mod display;
mod facts;
mod inst;
mod names;
mod sysreg;

pub use decode::decode;
pub use facts::{Access, Flow, Mask, Need, ZVA_BYTES};
pub use inst::*;

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
