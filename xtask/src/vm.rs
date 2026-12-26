//! `cargo xtask vm`: the tests that need KVM.

use std::path::Path;
use std::process::{Command, ExitCode};

const TARGET: &str = "x86_64-unknown-none";
/// Of the ARM programs in `bare`.
pub(crate) const GUEST_TARGET: &str = "aarch64-unknown-none-softfloat";

/// Builds the monitor with its self-tests and runs the ignored tests of run-vm on it. `tests` go to
/// nextest as they are: a filter, or its options.
pub(crate) fn run(root: &Path, tests: &[&str]) -> ExitCode {
    let target = root.join("target");
    let build = Command::new("cargo")
        .args([
            "build",
            "--release",
            "--locked",
            "--package=monitor",
            "--features=selftest",
        ])
        .arg(format!("--target={TARGET}"))
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(root)
        .status();
    if !succeeded("building the monitor", build) {
        return ExitCode::FAILURE;
    }
    let tests = Command::new("cargo")
        .args([
            "nextest",
            "run",
            "--locked",
            "--package=run-vm",
            "--run-ignored=only",
        ])
        .args(tests)
        .env("CARGO_TARGET_DIR", &target)
        .env(
            "ROOTSTOCK_MONITOR",
            target.join(TARGET).join("release/monitor"),
        )
        .current_dir(root)
        .status();
    if succeeded("the tests on KVM", tests) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

pub(crate) fn succeeded(what: &str, status: std::io::Result<std::process::ExitStatus>) -> bool {
    match status {
        Ok(status) if status.success() => return true,
        Ok(status) => eprintln!("xtask: {what}: {status}"),
        Err(error) => eprintln!("xtask: {what}: did not start: {error}"),
    }
    false
}
