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
    let counts = arguments.first() == Some(&"--cost");
    let features: &[&str] = if counts { &["--features=count"] } else { &[] };
    let flags = "-Ctarget-cpu=x86-64-v3";
    let this = build_package(
        root,
        "speed",
        "x86_64-unknown-linux-gnu",
        Some(flags),
        features,
    );
    let Some(this) = this else {
        return ExitCode::FAILURE;
    };
    let mut programs = Command::new(this);
    programs.arg(arm);
    if let [how @ ("--kernel" | "--where" | "--whole"), names @ ..] = arguments {
        // No floating point: this target has it done by calls of a library.
        let flags = "-Ctarget-cpu=x86-64-v3 -Crelocation-model=static";
        let Some(small) = build(root, "x86_64-unknown-none", flags) else {
            return ExitCode::FAILURE;
        };
        programs.arg(how).arg(small).args(names);
    } else {
        programs.args(arguments);
    }
    if let ["--vm" | "--kernel" | "--where" | "--whole", ..] = arguments {
        let counts = arguments.first() == Some(&"--where");
        let features: &[&str] = if counts { &["--features=counts"] } else { &[] };
        let target = "x86_64-unknown-none";
        let Some(monitor) = build_package(root, "monitor", target, None, features) else {
            return ExitCode::FAILURE;
        };
        programs.env("ROOTSTOCK_MONITOR", monitor);
    }
    match programs.status() {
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
    build_package(root, "speed", target, Some(flags), &[])
}

/// `flags` in place of those the target has in `.cargo/config.toml`.
fn build_package(
    root: &Path,
    package: &str,
    target: &str,
    flags: Option<&str>,
    more: &[&str],
) -> Option<PathBuf> {
    let directory = root.join("target/speed");
    let status = Command::new("cargo")
        .args(["build", "--quiet", "--locked", "--profile=dist"])
        .arg(format!("--package={package}"))
        .arg(format!("--target={target}"))
        .args(more)
        .env("CARGO_TARGET_DIR", &directory)
        .envs(flags.map(|flags| ("RUSTFLAGS", flags)))
        .current_dir(root)
        .status();
    match status {
        Ok(status) if status.success() => Some(directory.join(target).join("dist").join(package)),
        Ok(status) => {
            eprintln!("xtask: building {package} for {target}: {status}");
            None
        }
        Err(error) => {
            eprintln!("xtask: cargo did not start: {error}");
            None
        }
    }
}
