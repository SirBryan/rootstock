//! `cargo xtask vm`: the tests that need KVM.

use std::path::Path;
use std::process::{Command, ExitCode};

use crate::frames;

const SELFTEST: &str = "--features=selftest";
pub(crate) const TARGET: &str = "x86_64-unknown-none";
/// Of the ARM programs in `bare`.
pub(crate) const GUEST_TARGET: &str = "aarch64-unknown-none-softfloat";

/// Of the tests that also run on the monitor as users get it: those that look at how much of each stack was used.
const ON_DIST: &str = "binary(machinery) + test(bare_programs_see)";

/// The one that runs on the very file that users get, which has no tests of its own and none of what is only there for them.
const ON_USERS: &str = "test(a_program_has_all_that_macos_has)";

/// What the names of those begin with that start Linux.
const LINUX: &str = "linux_";

/// Builds the monitor with its self-tests and the ARM programs of `bare`, and runs the ignored tests of run-vm on them.
/// `tests` go to nextest as they are: a filter, or its options. But for a first `--counts`: then the monitor counts what
/// leaves translated code, and the tests that start Linux show it. With `--checks` it compares what vCPUs may enter with
/// ARM's tables instead, and the ARM programs fail where it finds something wrong. With `--better` it does that too, and makes second
/// versions of all code that runs, which no other monitor makes yet. With `--work` units count the ARM instructions they do.
///
/// The tests that start Linux are left out if `ROOTSTOCK_LINUX` names no kernels to start. The last line says so.
///
/// Without `tests` there is a second monitor beside the first, of the profile that users get: more is inlined there, so
/// its functions take other parts of the stacks. [`ON_DIST`] runs on that one too, and each function's part has a limit. That one has the
/// self-tests as well, so [`ON_USERS`] runs on a third.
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
        ["--checks", rest @ ..] => ("--features=selftest,checks", rest),
        ["--better", rest @ ..] => ("--features=selftest,better", rest),
        ["--work", rest @ ..] => ("--features=selftest,work", rest),
        _ => (SELFTEST, tests),
    };
    // An empty one names none either: for whoever wants to be without them where it is set.
    let linux = std::env::var_os("ROOTSTOCK_LINUX").filter(|from| !from.is_empty());
    let is_all = tests.is_empty();
    let mut tests = tests.to_vec();
    if linux.is_none() {
        if !tests.contains(&"--") {
            tests.push("--");
        }
        tests.extend(["--skip", LINUX]);
    }
    let programs = target.join(GUEST_TARGET).join("release/bare");
    let test = |monitor: &Path, tests: &[&str]| {
        let mut nextest = Command::new("cargo");
        nextest
            .args(["nextest", "run", "--locked", "--package=run-vm"])
            .arg("--run-ignored=only")
            .args(tests)
            .env("CARGO_TARGET_DIR", &target)
            .env("ROOTSTOCK_MONITOR", monitor)
            .env("ROOTSTOCK_BARE", &programs)
            .env(
                "ROOTSTOCK_LINUX_EXAMPLE",
                target.join("release/examples/linux"),
            )
            .env(
                "ROOTSTOCK_BETTER",
                if features.contains("better") { "1" } else { "" },
            )
            .env(
                "ROOTSTOCK_CHECKS",
                if features.contains("checks") { "1" } else { "" },
            )
            .current_dir(root);
        nextest
    };
    let monitor = ["--package=monitor", features, &format!("--target={TARGET}")];
    let run_beside = |what: &str, file: &Path, tests: &str| {
        // Told at the end, or it would stand between the lines of the others.
        let output = test(file, &["-E", tests]).output();
        let (status, told) = match output {
            Ok(output) => (Ok(output.status), [output.stdout, output.stderr].concat()),
            Err(error) => (Err(error), Vec::new()),
        };
        eprintln!("xtask: on {what}:");
        eprintln!("{}", String::from_utf8_lossy(&told));
        succeeded(&format!("the tests on {what}"), status)
    };
    let of_users = || {
        // The next build has the same place for its file, so this comes first.
        let is_right = features != SELFTEST
            || frames::built(root, &[])
                .is_some_and(|file| run_beside("the file that users get", &file, ON_USERS));
        let Some(file) = frames::built(root, &[features]) else {
            return false;
        };
        let passed = run_beside(
            "the monitor as users get it, with self-tests",
            &file,
            ON_DIST,
        );
        frames::are_small(&file) && passed && is_right
    };
    let of_release = || {
        if !build("building the monitor", &monitor) {
            return false;
        }
        let file = target.join(TARGET).join("release/monitor");
        succeeded("the tests on KVM", test(&file, &tests).status())
    };
    let for_both = ["--package=bare", &format!("--target={GUEST_TARGET}")];
    if !build("building the ARM programs", &for_both) {
        return ExitCode::FAILURE;
    }
    let example = ["--package=run-vm", "--example=linux"];
    if linux.is_some() && !build("building the example that starts Linux", &example) {
        return ExitCode::FAILURE;
    }
    let passed = if is_all {
        std::thread::scope(|scope| {
            let beside = scope.spawn(of_users);
            let passed = of_release();
            beside.join().unwrap_or(false) && passed
        })
    } else {
        of_release()
    };
    match linux {
        None => eprintln!("NOT RUN: Linux, as ROOTSTOCK_LINUX isn't set"),
        Some(from) => eprintln!(
            "xtask: Linux: from {}, initramfs {}",
            from.display(),
            checksum(&Path::new(&from).join("initramfs.cpio"))
        ),
    }
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Which programs Linux ran decides what the times of two runs say of each other.
fn checksum(file: &Path) -> String {
    let output = Command::new("sha256sum").arg(file).output();
    let text = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
    let sum = text.ok().and_then(|text| text.get(..12).map(str::to_owned));
    sum.unwrap_or_else(|| "without a checksum".into())
}

pub(crate) fn succeeded(what: &str, status: std::io::Result<std::process::ExitStatus>) -> bool {
    match status {
        Ok(status) if status.success() => return true,
        Ok(status) => eprintln!("xtask: {what}: {status}"),
        Err(error) => eprintln!("xtask: {what}: did not start: {error}"),
    }
    false
}
