//! Runs the programs of this crate. `cargo xtask speed` builds it for both CPUs and starts it.
//!
//! For x86-64 Linux it is the yardstick, `speed ARM_FILE [NAME...]`: it runs each program as this CPU's own
//! code and translated from `ARM_FILE`, and says how the two compare. `speed ARM_FILE --hot NAME` says
//! where the time of the translated one goes, and `speed ARM_FILE --cost [NAME...]` which kinds of ARM
//! instructions take most of this CPU's. `speed ARM_FILE --vm [NAME...]` runs them in Linux on the
//! monitor as well. `speed --loads DIR LIST RUN_USER [NAME...]` and `speed --loads DIR LIST --hot NAME`
//! compare real programs and say where their time goes.
//!
//! For ARM it is `ARM_FILE`, a static Linux program that needs nothing but a few system calls.
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod branches;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod cost;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod count;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod counted;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod host;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod hot;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod loads;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod names;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod quiet;
#[cfg(target_os = "none")]
mod small;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod turns;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod vm;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() -> std::process::ExitCode {
    host::main()
}

#[cfg(not(any(target_os = "none", all(target_os = "linux", target_arch = "x86_64"))))]
fn main() {
    eprintln!("speed: this runs on x86-64 Linux alone");
}

/// Reached only if a program has a mistake.
#[cfg(target_os = "none")]
#[panic_handler]
fn panicked(_: &core::panic::PanicInfo<'_>) -> ! {
    speed::sys::exit(1)
}
