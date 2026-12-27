//! `cargo xtask disk`: what one read of the disk takes, on the monitor and in an ordinary x86-64 machine, both in QEMU.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::vm::{GUEST_TARGET, TARGET, succeeded};

/// `ways`: how QEMU is to read, as `examples/disk.rs` in run-vm has them. ROOTSTOCK_QEMU names a QEMU for ARM with the accelerator,
/// and ROOTSTOCK_QEMU_PC one for x86-64, if that is to stand beside it. The disk lies in `target`.
pub(crate) fn run(root: &Path, ways: &[&str]) -> ExitCode {
    let Some(qemu) = std::env::var_os("ROOTSTOCK_QEMU") else {
        eprintln!(
            "xtask: ROOTSTOCK_QEMU is to name a qemu-system-aarch64 with the Rootstock accelerator"
        );
        return ExitCode::from(2);
    };
    let target = root.join("target/case");
    let build = |what: &str, args: &[&str]| {
        let mut cargo = Command::new("cargo");
        cargo.args(["build", "--quiet", "--locked"]).args(args);
        let status = cargo
            .env("CARGO_TARGET_DIR", &target)
            .current_dir(root)
            .status();
        succeeded(what, status)
    };
    let (for_pc, for_guest) = (
        format!("--target={TARGET}"),
        format!("--target={GUEST_TARGET}"),
    );
    let steps: [(&str, &[&str]); 4] = [
        (
            "building the monitor",
            &["--profile=dist", "--package=monitor", &for_pc],
        ),
        (
            "building the ARM programs",
            &["--release", "--package=bare", &for_guest],
        ),
        (
            "building the x86-64 program",
            &["--release", "--package=disk", &for_pc],
        ),
        (
            "building what starts them",
            &["--release", "--package=run-vm", "--example=disk"],
        ),
    ];
    if !steps.iter().all(|(what, args)| build(what, args)) {
        return ExitCode::FAILURE;
    }
    let file = |parts: [&str; 3]| -> PathBuf { target.join(parts.iter().collect::<PathBuf>()) };
    let mut reads = Command::new(file(["release", "examples", "disk"]));
    reads.arg(&target).arg("arm").arg(qemu);
    reads
        .arg(file([TARGET, "dist", "monitor"]))
        .arg(file([GUEST_TARGET, "release", "bare"]));
    if let Some(pc) = std::env::var_os("ROOTSTOCK_QEMU_PC") {
        reads
            .arg("pc")
            .arg(pc)
            .arg(file([TARGET, "release", "disk"]));
    }
    if succeeded("the reads", reads.arg("--").args(ways).status()) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
