//! `cargo xtask case`: the measuring programs of `bare` on the monitor.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::vm::{GUEST_TARGET, TARGET, succeeded};

/// `arguments`: `--counts` for a monitor that counts, and shows that in place of a comparison; `--small-pages` for turns in
/// which the host has only small pages for the ARM memory; `--code` to have the CPU count in ARM's code alone; `--before FILE` for another monitor to take turns with this tree's,
/// as often as wanted; and the names of cases, or none for all.
pub(crate) fn run(root: &Path, arguments: &[&str]) -> ExitCode {
    let (mut counts, mut small, mut code) = (false, false, false);
    let (mut others, mut names) = (Vec::new(), Vec::new());
    let mut arguments = arguments.iter();
    while let Some(&argument) = arguments.next() {
        match argument {
            "--counts" => counts = true,
            "--small-pages" => small = true,
            "--code" => code = true,
            "--before" => others.extend(arguments.next().copied()),
            name => names.push(name),
        }
    }
    // Not where `cargo xtask vm` has a monitor with self-tests.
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
    let features = if counts {
        "--features=counts"
    } else {
        "--features="
    };
    let for_monitor = format!("--target={TARGET}");
    let for_guest = format!("--target={GUEST_TARGET}");
    if !build(
        "building the monitor",
        &[
            "--profile=dist",
            "--package=monitor",
            features,
            &for_monitor,
        ],
    ) || !build(
        "building the ARM programs",
        &["--release", "--package=bare", &for_guest],
    ) || !build(
        "building what starts them",
        &["--release", "--package=run-vm", "--example=case"],
    ) {
        return ExitCode::FAILURE;
    }
    let file = |parts: [&str; 3]| -> PathBuf { target.join(parts.iter().collect::<PathBuf>()) };
    let mut cases = Command::new(file(["release", "examples", "case"]));
    cases.arg(file([GUEST_TARGET, "release", "bare"]));
    if counts {
        cases.arg("--counts");
    } else if small {
        cases.arg("--small-pages");
    } else if code {
        cases.arg("--code");
    }
    // The others first: this tree's is told as a part of the first one's.
    cases
        .args(others)
        .arg(file([TARGET, "dist", "monitor"]))
        .arg("--")
        .args(names);
    if succeeded("the cases", cases.status()) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
