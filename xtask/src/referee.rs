//! `cargo xtask referee`: the ARM programs of `bare` on an ARM Mac's own CPU.

use std::path::Path;
use std::process::{Command, ExitCode};

use crate::vm::{GUEST_TARGET, succeeded};

/// Builds the programs and `run-hv`, signs that for Apple's hypervisor, and starts it with `args`: `--record`, and the
/// names of programs.
pub(crate) fn run(root: &Path, args: &[&str]) -> ExitCode {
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
    let guest = format!("--target={GUEST_TARGET}");
    let program = target.join("release/run-hv");
    let good = build("building the ARM programs", &["--package=bare", &guest])
        && build("building run-hv", &["--package=run-hv"])
        && succeeded(
            "signing run-hv",
            Command::new("codesign")
                .args(["--force", "--sign=-", "--entitlements"])
                .arg(root.join("crates/run-hv/hypervisor.plist"))
                .arg(&program)
                .status(),
        )
        && succeeded(
            "the referee",
            Command::new(&program)
                .arg(target.join(GUEST_TARGET).join("release/bare"))
                .arg(root.join("crates/bare/answers"))
                .args(args)
                .status(),
        );
    if good {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
