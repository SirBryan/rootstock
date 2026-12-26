//! The loop around translated code (docs/interfaces.md, sections 5 and 6): it finds or makes the unit
//! for an ARM address, enters it, and does what it asks for. The monitor and the test hosts share it.
#![no_std]
extern crate alloc;

mod host;

pub use host::{
    CodePage, Exception, Fault, Frame, Host, Left, Next, PAGE_WORDS, SysReg, Translate,
};
