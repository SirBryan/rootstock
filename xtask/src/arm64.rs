//! `cargo xtask arm64`: the tests that need an arm64 Linux machine, built here and run there.

use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use crate::vm::{GUEST_TARGET, succeeded};

const HOST_TARGET: &str = "aarch64-unknown-linux-musl";
/// Where everything goes, below `target` here and in the home directory there.
const DIRECTORY: &str = "rootstock-arm64";
/// For `ssh`: without a limit, that of macOS 27 can fail at once for a machine that is there, by a name in `.local`.
const IN_TIME: &str = "ConnectTimeout=10";
/// The crates with such tests.
const TESTED: [&str; 2] = ["run-user", "monitor-arm64"];

/// What the machine runs, in the directory that was copied to it. A user without a right to /dev/kvm needs
/// one to `sudo`. The tests of one file run one after the other, as most such machines are small.
const SCRIPT: &str = "#!/bin/sh
# usage: run [TEST...]: the tests whose names have one of these in them, or all
cd \"$(dirname \"$0\")\" || exit 1
as=; [ -w /dev/kvm ] || as='sudo -n'
export ROOTSTOCK_MONITOR=$PWD/monitor-arm64.bin ROOTSTOCK_BARE=$PWD/bare.bin
[ -n \"$ROOTSTOCK_LINUX\" ] || ROOTSTOCK_LINUX=$PWD/linux
failed=0
for tests in test-*; do
  $as env ROOTSTOCK_MONITOR=\"$ROOTSTOCK_MONITOR\" ROOTSTOCK_BARE=\"$ROOTSTOCK_BARE\" \\
    ROOTSTOCK_LINUX=\"$ROOTSTOCK_LINUX\" ${ROOTSTOCK_LINUX_CPUS:+ROOTSTOCK_LINUX_CPUS=\"$ROOTSTOCK_LINUX_CPUS\"} \\
    \"./$tests\" --include-ignored --nocapture --test-threads=1 \"$@\" || failed=1
done
exit $failed
";

/// Builds the tests and what they start. With a machine, copies all that there by `ssh`, and runs the tests
/// of these names, or all.
pub(crate) fn run(root: &Path, args: &[&str]) -> ExitCode {
    let target = root.join("target");
    let directory = target.join(DIRECTORY);
    if let Err(error) = build(root, &target, &directory) {
        eprintln!("xtask: {error}");
        return ExitCode::FAILURE;
    }
    let [host, tests @ ..] = args else {
        println!("{}/run is for an arm64 Linux machine", directory.display());
        return ExitCode::SUCCESS;
    };
    // Kernels that are there already stay.
    let copied = Command::new("sh")
        .arg("-c")
        .arg("tar -C \"$1\" -cz \"$2\" | ssh -o \"$4\" \"$3\" 'tar -xz'")
        .arg("copy")
        .args([&target, Path::new(DIRECTORY), Path::new(host)])
        .arg(IN_TIME)
        .status();
    if !succeeded("copying the tests", copied) {
        return ExitCode::FAILURE;
    }
    let ran = Command::new("ssh")
        .args(["-o", IN_TIME, host, &format!("{DIRECTORY}/run")[..]])
        .args(tests)
        .status();
    if succeeded("the tests on the arm64 machine", ran) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn build(root: &Path, target: &Path, directory: &Path) -> Result<(), String> {
    let cargo = |args: &[&str]| {
        let mut command = Command::new("cargo");
        command
            .args(args)
            .env("CARGO_TARGET_DIR", target)
            .current_dir(root)
            .stderr(Stdio::inherit());
        command
    };
    if directory.exists() {
        fs::remove_dir_all(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    }
    fs::create_dir_all(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    let keep = |from: &Path, name: &str| {
        let to = directory.join(name);
        let copied = fs::copy(from, &to).map(|_| ());
        copied.map_err(|e| format!("copying {} to {}: {e}", from.display(), to.display()))
    };

    for package in ["monitor-arm64", "bare"] {
        let args = [
            "build",
            "--release",
            "--locked",
            "--target",
            GUEST_TARGET,
            "--package",
            package,
        ];
        if !succeeded(package, cargo(&args).status()) {
            return Err(format!("{package} was not built"));
        }
        let from = target.join(GUEST_TARGET).join("release").join(package);
        keep(&from, &format!("{package}.bin"))?;
    }
    let mut args = vec![
        "test",
        "--no-run",
        "--release",
        "--locked",
        "--target",
        HOST_TARGET,
    ];
    args.push("--message-format=json-render-diagnostics");
    args.extend(TESTED.iter().flat_map(|name| ["--package", name]));
    let output = cargo(&args)
        .output()
        .map_err(|e| format!("cargo test: {e}"))?;
    if !output.status.success() {
        return Err("the tests were not built".into());
    }
    for path in executables(&String::from_utf8_lossy(&output.stdout)) {
        let path = Path::new(path);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        keep(path, &format!("test-{name}"))?;
    }
    let script = directory.join("run");
    fs::write(&script, SCRIPT).map_err(|e| format!("{}: {e}", script.display()))?;
    executable(&script).map_err(|e| format!("{}: {e}", script.display()))
}

/// The tests among the files that cargo's messages, a line of JSON each, name as executables. A path with a `\"`
/// or a `\\` in it is none that this repository makes.
fn executables(messages: &str) -> Vec<&str> {
    let of = |line| {
        let (_, profile): (&str, &str) = str::split_once(line, "\"profile\":{")?;
        let (_, rest) = line.split_once("\"executable\":\"")?;
        let is_test = profile.split_once('}')?.0.contains("\"test\":true");
        is_test.then_some(rest.split_once('"')?.0)
    };
    messages.lines().filter_map(of).collect()
}

#[cfg(unix)]
fn executable(file: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(file, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn executable(_: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tests_are_what_cargo_calls_executables() {
        let messages = r#"
            {"target":{"test":true},"profile":{"test":true},"executable":null}
            {"target":{"test":true},"profile":{"test":false},"executable":"/x/run-user"}
            {"target":{"test":true},"profile":{"debug":0,"test":true},"executable":"/x/chip-1","fresh":true}
        "#;
        assert_eq!(executables(messages), ["/x/chip-1"]);
    }
}
