//! The reads of [`disk`] as a program for an x86-64 machine without a system, whose first program it is.
//! `cargo xtask disk` builds and starts it. For anything but `x86_64-unknown-none` it is empty.
#![cfg_attr(all(target_os = "none", target_arch = "x86_64"), no_std, no_main)]

#[cfg(all(target_os = "none", target_arch = "x86_64"))]
mod pc;

#[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
fn main() {
    eprintln!("this program runs without a system: build it for x86_64-unknown-none");
    std::process::exit(2);
}
