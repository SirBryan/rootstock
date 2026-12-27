//! `cargo xtask check`: every check a commit must pass, run side by side.

use std::io;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::manifests::{self, Library};
use crate::vectors;

/// One Cargo command. Cargo locks its target directory while it builds, so each step that builds
/// has a directory of its own and none waits for another.
struct Step {
    name: &'static str,
    args: &'static [&'static str],
    /// The packages it is for, as `-p` arguments; every one if `None`.
    packages: Packages,
    /// What follows `--`.
    rest: &'static [&'static str],
    target_dir: &'static str,
    env: &'static [(&'static str, &'static str)],
}

/// Which packages a step is for. A step for none is left out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Packages {
    Workspace,
    Libraries,
    NoStd,
    /// The step's own arguments name them.
    Named,
}

const STEPS: &[Step] = &[
    Step {
        name: "format",
        args: &["fmt", "--check"],
        packages: Packages::Workspace,
        rest: &[],
        target_dir: "target",
        env: &[],
    },
    Step {
        name: "clippy",
        args: &["clippy", "--all-targets", "--locked"],
        packages: Packages::Workspace,
        rest: DENY_WARNINGS,
        target_dir: "target/check-clippy",
        env: &[],
    },
    // Code for Linux on x86-64, where the translator's code runs, checked from any host.
    Step {
        name: "linux",
        args: &[
            "clippy",
            "--all-targets",
            "--locked",
            "--target=x86_64-unknown-linux-gnu",
        ],
        packages: Packages::Workspace,
        rest: DENY_WARNINGS,
        target_dir: "target/check-linux",
        env: &[],
    },
    // Code for a Mac, where the ARM chip's answers are recorded, checked from any host.
    Step {
        name: "mac",
        args: &[
            "clippy",
            "--all-targets",
            "--locked",
            "--target=aarch64-apple-darwin",
        ],
        packages: Packages::Workspace,
        rest: DENY_WARNINGS,
        target_dir: "target/check-mac",
        env: &[],
    },
    // Clippy stops before the assembler, and a Mac's differs from others. Libraries need no linker, so any host can
    // build them for it.
    Step {
        name: "mac code",
        args: &[
            "build",
            "--lib",
            "--locked",
            "--target=aarch64-apple-darwin",
        ],
        packages: Packages::Libraries,
        rest: &[],
        target_dir: "target/check-mac-code",
        env: &[],
    },
    // Code for an arm64 host, checked from any other.
    Step {
        name: "arm64",
        args: &[
            "clippy",
            "--all-targets",
            "--locked",
            "--target=aarch64-unknown-linux-musl",
        ],
        packages: Packages::Workspace,
        rest: DENY_WARNINGS,
        target_dir: "target/check-arm64",
        env: &[],
    },
    // The crates that go into the monitor, for the bare CPU it runs on.
    Step {
        name: "bare",
        args: &[
            "clippy",
            "--lib",
            "--locked",
            "--target=x86_64-unknown-none",
        ],
        packages: Packages::NoStd,
        rest: DENY_WARNINGS,
        target_dir: "target/check-bare",
        env: &[],
    },
    // The monitor itself, which is a program and so not among the libraries above: as users get it, and
    // with its self-tests.
    Step {
        name: "monitor",
        args: &[
            "clippy",
            "--locked",
            "--target=x86_64-unknown-none",
            "--package=monitor",
        ],
        packages: Packages::Named,
        rest: DENY_WARNINGS,
        target_dir: "target/check-bare",
        env: &[],
    },
    Step {
        name: "selftest",
        args: &[
            "clippy",
            "--locked",
            "--target=x86_64-unknown-none",
            "--package=monitor",
            "--features=selftest,counts,checks",
        ],
        packages: Packages::Named,
        rest: DENY_WARNINGS,
        target_dir: "target/check-bare",
        env: &[],
    },
    Step {
        name: "monitor-arm64",
        args: &[
            "clippy",
            "--locked",
            "--target=aarch64-unknown-none-softfloat",
            "--package=monitor-arm64",
        ],
        packages: Packages::Named,
        rest: DENY_WARNINGS,
        target_dir: "target/check-bare",
        env: &[],
    },
    // `cargo xtask speed --cost` alone builds it.
    Step {
        name: "count",
        args: &[
            "clippy",
            "--locked",
            "--all-targets",
            "--target=x86_64-unknown-linux-gnu",
            "--package=speed",
            "--package=xlate",
            "--features=speed/count,xlate/count",
        ],
        packages: Packages::Named,
        rest: DENY_WARNINGS,
        target_dir: "target/check-linux",
        env: &[],
    },
    // The disk's program for a PC without a system.
    Step {
        name: "disk",
        args: &[
            "clippy",
            "--locked",
            "--target=x86_64-unknown-none",
            "--package=disk",
        ],
        packages: Packages::Named,
        rest: DENY_WARNINGS,
        target_dir: "target/check-bare",
        env: &[],
    },
    // The ARM programs, for the bare ARM CPU.
    Step {
        name: "guests",
        args: &[
            "clippy",
            "--locked",
            "--target=aarch64-unknown-none-softfloat",
            "--package=bare",
        ],
        packages: Packages::Named,
        rest: DENY_WARNINGS,
        target_dir: "target/check-guests",
        env: &[],
    },
    Step {
        name: "tests",
        args: &["nextest", "run", "--locked"],
        packages: Packages::Workspace,
        rest: &[],
        target_dir: "target/check-tests",
        env: &[],
    },
    // Counting is a feature, so the tests of all don't have it.
    Step {
        name: "count tests",
        args: &[
            "nextest",
            "run",
            "--locked",
            "--package=xlate",
            "--test=count",
            "--features=xlate/count",
            // They run translated code, so on an ARM Mac there are none, which nextest takes for a mistake.
            if cfg!(target_arch = "x86_64") {
                "--no-tests=fail"
            } else {
                "--no-tests=pass"
            },
        ],
        packages: Packages::Named,
        rest: &[],
        target_dir: "target/check-tests",
        env: &[],
    },
    // Cargo fails a doctest run that finds no library.
    Step {
        name: "doctests",
        args: &["test", "--doc", "--locked"],
        packages: Packages::Libraries,
        rest: &[],
        target_dir: "target/check-doctests",
        env: &[],
    },
    Step {
        name: "docs",
        args: &["doc", "--no-deps", "--document-private-items", "--locked"],
        packages: Packages::Workspace,
        rest: &[],
        target_dir: "target/check-docs",
        env: &[("RUSTDOCFLAGS", "-Dwarnings")],
    },
];

const DENY_WARNINGS: &[&str] = &["--", "-Dwarnings"];

struct Outcome {
    name: &'static str,
    /// What to show of a failure, or `None` for a pass.
    failure: Option<String>,
    took: Duration,
}

/// Runs every check, prints each one's result as it ends, and fails if any failed.
pub(crate) fn run(root: &Path) -> ExitCode {
    let start = Instant::now();
    let libraries = match manifests::libraries(root) {
        Ok(libraries) => libraries,
        Err(error) => {
            eprintln!("xtask: listing the crates: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut failed = Vec::new();
    thread::scope(|scope| {
        let (sender, outcomes) = mpsc::channel();
        for step in STEPS {
            let Some(packages) = package_args(step.packages, &libraries) else {
                continue;
            };
            let sender = sender.clone();
            scope.spawn(move || sender.send(run_step(root, step, &packages)));
        }
        let own = [
            ("manifests", manifests::problems as Problems),
            ("vectors", vectors::problems),
        ];
        for (name, problems) in own {
            let sender = sender.clone();
            scope.spawn(move || sender.send(look(root, name, problems)));
        }
        drop(sender);
        for outcome in outcomes {
            let seconds = outcome.took.as_secs_f64();
            match outcome.failure {
                None => println!("ok      {:<10} {seconds:6.1} s", outcome.name),
                Some(output) => {
                    println!("FAILED  {:<10} {seconds:6.1} s\n{output}", outcome.name);
                    failed.push(outcome.name);
                }
            }
        }
    });
    let seconds = start.elapsed().as_secs_f64();
    if failed.is_empty() {
        println!("check passed in {seconds:.1} s");
        ExitCode::SUCCESS
    } else {
        println!("check failed in {seconds:.1} s: {}", failed.join(", "));
        ExitCode::FAILURE
    }
}

/// Cargo's arguments that choose `packages`, or `None` where the workspace has none of them.
fn package_args(packages: Packages, libraries: &[Library]) -> Option<Vec<String>> {
    if packages == Packages::Workspace {
        return Some(vec!["--workspace".to_owned()]);
    }
    if packages == Packages::Named {
        return Some(Vec::new());
    }
    let args: Vec<String> = libraries
        .iter()
        .filter(|library| packages == Packages::Libraries || library.no_std)
        .map(|library| format!("--package={}", library.name))
        .collect();
    (!args.is_empty()).then_some(args)
}

fn run_step(root: &Path, step: &Step, packages: &[String]) -> Outcome {
    let start = Instant::now();
    // `cargo fmt` alone calls the workspace `--all`.
    let fmt = step.args.first() == Some(&"fmt");
    let output = Command::new("cargo")
        .args(step.args)
        .args(
            packages
                .iter()
                .map(|arg| if fmt { "--all" } else { arg.as_str() }),
        )
        .args(step.rest)
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join(step.target_dir))
        .envs(step.env.iter().copied())
        .stdin(Stdio::null())
        .output();
    let failure = match output {
        Ok(output) if output.status.success() => None,
        Ok(output) => {
            let [out, error] = [output.stdout, output.stderr]
                .map(|text| String::from_utf8_lossy(&text).into_owned());
            Some(missing(step, &error).unwrap_or(out + &error))
        }
        Err(error) => Some(format!("cargo did not start: {error}")),
    };
    Outcome {
        name: step.name,
        failure,
        took: start.elapsed(),
    }
}

/// What to do if the step failed for want of its target's libraries. rustup brings those that
/// `rust-toolchain.toml` lists with a new toolchain only, not with one that is already there.
fn missing(step: &Step, error: &str) -> Option<String> {
    let target = step
        .args
        .iter()
        .find_map(|argument| argument.strip_prefix("--target="))?;
    let lacks = error.contains(&format!("the `{target}` target may not be installed"));
    lacks.then(|| {
        format!("This machine's toolchain lacks {target}. Run `rustup target add {target}` in the repository.")
    })
}

/// What is wrong in the files under a directory, a line each.
type Problems = fn(&Path) -> io::Result<Vec<String>>;

fn look(root: &Path, name: &'static str, problems: Problems) -> Outcome {
    let start = Instant::now();
    let failure = match problems(root) {
        Ok(problems) if problems.is_empty() => None,
        Ok(problems) => Some(problems.join("\n")),
        Err(error) => Some(format!("reading the files: {error}")),
    };
    Outcome {
        name,
        failure,
        took: start.elapsed(),
    }
}
