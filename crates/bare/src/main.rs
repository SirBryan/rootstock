//! The ARM programs of [`bare`](../bare/index.html): one file for all, as [`PROGRAMS`](bare::PROGRAMS) lists them.
//!
//! - `start`: the first instructions of each vCPU, and the exception vectors.
//! - `cpu`: exceptions as values: what one instruction at EL1 raised, and EL0 code run up to its next.
//! - `mmu`: page tables, and the move to addresses in the high half.
//! - `gic`: the interrupt controller.
//! - `serial`, `psci`: the way out for text, and for the machine's end.
//! - `programs`: the programs.
//! - `cases`: those that measure.
//!
//! Compiled code uses no floating-point register, as the target has none for it. So the programs
//! decide when the first such instruction runs.
//!
//! Built for any other target it is an empty program, so that the workspace's checks run anywhere.
#![cfg_attr(all(target_os = "none", target_arch = "aarch64"), no_std, no_main)]

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
#[macro_use]
mod serial;
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
#[macro_use]
mod cpu;
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
mod gic;
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
#[macro_use]
mod mmu;
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
mod cases;
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
mod programs;
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
mod psci;
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
mod start;

#[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
fn main() {
    eprintln!("these programs run without a system: build them for aarch64-unknown-none-softfloat");
    std::process::exit(2);
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    say!("the program itself failed: {info}");
    psci::off()
}
