//! The translator: ARM instructions in, a unit of x86-64 code out (docs/interfaces.md, section 5).
//!
//! - `region`: which instructions a unit is made of, and which flags are still read.
//! - `emit`: what every emitter works with: registers, flags, the side table, the ways out.
//! - `integer`, `branch`, `memory`: one instruction each to host code.
//! - `vector`: the same for vector instructions.
//! - `asm`: the host code's bytes; `vop`: the vector instructions it is given.
//! - `soft`: instructions done in Rust, where host code would be long or its answer another one.
//! - `translator`: all of it as `runtime` asks for it.
//!
//! An instruction that no emitter covers becomes a call of [`unit::Stub::Undefined`], which the host
//! reports with its word: never a guess, and never nothing.
#![no_std]
#![forbid(unsafe_code)]
extern crate alloc;

#[expect(
    dead_code,
    reason = "for the vector and atomic instructions, which come next"
)]
mod asm;
mod branch;
#[expect(
    dead_code,
    reason = "for the vector and atomic instructions, which come next"
)]
mod emit;
mod integer;
mod memory;
mod region;
mod soft;
mod translator;
mod vector;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "for the vector instructions, which come next")
)]
mod vop;

use a64::Inst;
use state::Plan;
use unit::{Ctx, Unit};

use emit::{Done, Emitter, Uncovered};
pub use translator::Translator;

/// What to translate.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The ARM page, whose address is a multiple of 4096: at most 4096 words.
    pub words: &'a [u32],
    /// The index to start from.
    pub entry: u32,
    pub ctx: Ctx,
    pub plan: &'a Plan,
    /// ARM instructions at most.
    pub limit: u32,
}

/// Makes the unit entered at `request.entry`, which is one of the words. `out` is empty.
///
/// The words' address is not asked for, as no unit has an address in it but by a relocation.
pub fn translate(request: &Request<'_>, out: &mut Unit) {
    let steps = region::region(request.words, request.entry, request.limit.max(1));
    Emitter::new(request.plan, request.ctx, &steps).run(emit, out);
}

fn emit(emitter: &mut Emitter<'_>, inst: &Inst) -> Done {
    let modules = [
        Emitter::integer,
        Emitter::memory,
        Emitter::branch,
        Emitter::vector_memory,
    ];
    for module in modules {
        if module(emitter, inst).is_ok() {
            return Ok(());
        }
    }
    Err(Uncovered)
}
