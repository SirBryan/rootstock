//! Runs the programs of this crate. `cargo xtask speed` builds it for both CPUs and starts it.
//!
//! For x86-64 Linux it is the yardstick, `speed ARM_FILE [NAME...]`: it runs each program as this CPU's own
//! code and translated from `ARM_FILE`, and says how the two compare. `speed ARM_FILE --hot NAME` says
//! where the time of the translated one goes. `speed ARM_FILE --vm [NAME...]` runs them in Linux on the
//! monitor as well.
//!
//! For ARM it is `ARM_FILE`, a static Linux program that needs nothing but a few system calls.
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
mod arm;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod count;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod host;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod hot;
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
    #[cfg(target_arch = "aarch64")]
    arm::exit(1);
    #[cfg(not(target_arch = "aarch64"))]
    loop {
        core::hint::spin_loop();
    }
}
