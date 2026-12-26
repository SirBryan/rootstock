//! `cargo xtask speed`: the programs of `crates/speed`, by this CPU and translated from ARM.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Builds the programs for ARM and for this CPU, as fast as each can be, and runs them. `arguments` are
/// those of the `speed` binary, behind the ARM file.
pub(crate) fn run(root: &Path, arguments: &[&str]) -> ExitCode {
    // As Apple's compiler makes them: for its first chip, with frame pointers. That memory takes accesses
    // at any address has no stable name yet, so the compiler warns.
    let flags = "-Ctarget-cpu=apple-m1 -Cforce-frame-pointers=yes -Ctarget-feature=-strict-align";
    let Some(arm) = build(root, "aarch64-unknown-none", flags) else {
        return ExitCode::FAILURE;
    };
    let Some(this) = build(root, "x86_64-unknown-linux-gnu", "-Ctarget-cpu=x86-64-v3") else {
        return ExitCode::FAILURE;
    };
    match Command::new(this).arg(arm).args(arguments).status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("xtask: starting the programs: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The binary, if it was built.
fn build(root: &Path, target: &str, flags: &str) -> Option<PathBuf> {
    let directory = root.join("target/speed");
    let status = Command::new("cargo")
        .args([
            "build",
            "--quiet",
            "--locked",
            "--profile=dist",
            "--package=speed",
        ])
        .arg(format!("--target={target}"))
        .env("CARGO_TARGET_DIR", &directory)
        .env("RUSTFLAGS", flags)
        .current_dir(root)
        .status();
    match status {
        Ok(status) if status.success() => Some(directory.join(target).join("dist/speed")),
        Ok(status) => {
            eprintln!("xtask: building the programs for {target}: {status}");
            None
        }
        Err(error) => {
            eprintln!("xtask: cargo did not start: {error}");
            None
        }
    }
}
