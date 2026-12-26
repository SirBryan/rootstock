//! `cargo xtask vm`: the tests that need KVM.

use std::path::Path;
use std::process::{Command, ExitCode};

const TARGET: &str = "x86_64-unknown-none";
/// Of the ARM programs in `bare`.
pub(crate) const GUEST_TARGET: &str = "aarch64-unknown-none-softfloat";

/// Builds the monitor with its self-tests and the ARM programs of `bare`, and runs the ignored tests of run-vm on them.
/// `tests` go to nextest as they are: a filter, or its options. But for a first `--counts`: then the monitor counts what
/// leaves translated code, and the tests that start Linux show it.
pub(crate) fn run(root: &Path, tests: &[&str]) -> ExitCode {
    let target = root.join("target");
    let build = |what: &str, args: &[&str]| {
        let status = Command::new("cargo")
            .args(["build", "--release", "--locked"])
            .args(args)
            .env("CARGO_TARGET_DIR", &target)
            .current_dir(root)
            .status();
        succeeded(what, status)
    };
    let (features, tests) = match tests {
        ["--counts", rest @ ..] => ("--features=selftest,counts", rest),
        _ => ("--features=selftest", tests),
    };
    let monitor = ["--package=monitor", features, &format!("--target={TARGET}")];
    let programs = ["--package=bare", &format!("--target={GUEST_TARGET}")];
    if !build("building the monitor", &monitor) || !build("building the ARM programs", &programs) {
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
        .env(
            "ROOTSTOCK_BARE",
            target.join(GUEST_TARGET).join("release/bare"),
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
