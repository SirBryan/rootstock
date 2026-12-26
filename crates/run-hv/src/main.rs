//! Runs the ARM programs of `bare` on this Mac's own CPU, under Apple's hypervisor, and compares
//! what they write with the recording, or records it anew. `cargo xtask referee` builds, signs and
//! starts it.
//!
//! The machine is the one `bare` describes. The hypervisor gives the memory, the interrupt controller
//! and the timers; `machine` adds the serial port and PSCI. Exceptions, page tables and registers of
//! EL1 are the CPU's own business, so what the programs see of them is the chip's answer.
//!
//! On any other host it is an empty program.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod hv;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod machine;

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn main() {
    eprintln!("run-hv needs an ARM Mac");
    std::process::exit(2);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn main() -> std::process::ExitCode {
    let mut args = std::env::args().skip(1);
    let (Some(image), Some(answers)) = (args.next(), args.next()) else {
        eprintln!("usage: run-hv IMAGE ANSWERS [--record] [PROGRAM...]");
        return std::process::ExitCode::from(2);
    };
    let mut names: Vec<String> = args.collect();
    let record = names.iter().any(|name| name == "--record");
    names.retain(|name| name != "--record");
    match machine::referee(image.as_ref(), answers.as_ref(), &names, record) {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(error) => {
            eprintln!("run-hv: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
