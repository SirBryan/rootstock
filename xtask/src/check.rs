//! `cargo xtask check`: every check a commit must pass, run side by side.

use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::manifests;

/// One Cargo command. Cargo locks its target directory while it builds, so each step that builds
/// has a directory of its own and none waits for another.
struct Step {
    name: &'static str,
    args: &'static [&'static str],
    target_dir: &'static str,
    env: &'static [(&'static str, &'static str)],
}

const STEPS: &[Step] = &[
    Step {
        name: "format",
        args: &["fmt", "--all", "--check"],
        target_dir: "target",
        env: &[],
    },
    Step {
        name: "clippy",
        args: &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-Dwarnings",
        ],
        target_dir: "target/check-clippy",
        env: &[],
    },
    Step {
        name: "tests",
        args: &["nextest", "run", "--workspace", "--locked"],
        target_dir: "target/check-tests",
        env: &[],
    },
    Step {
        name: "doctests",
        args: &["test", "--doc", "--workspace", "--locked"],
        target_dir: "target/check-doctests",
        env: &[],
    },
    Step {
        name: "docs",
        args: &[
            "doc",
            "--workspace",
            "--no-deps",
            "--document-private-items",
            "--locked",
        ],
        target_dir: "target/check-docs",
        env: &[("RUSTDOCFLAGS", "-Dwarnings")],
    },
];

struct Outcome {
    name: &'static str,
    /// What to show of a failure, or `None` for a pass.
    failure: Option<String>,
    took: Duration,
}

/// Runs every check, prints each one's result as it ends, and fails if any failed.
pub(crate) fn run(root: &Path) -> ExitCode {
    let start = Instant::now();
    let mut failed = Vec::new();
    thread::scope(|scope| {
        let (sender, outcomes) = mpsc::channel();
        let has_library = manifests::has_library(root);
        for step in STEPS
            .iter()
            .filter(|step| has_library || step.name != "doctests")
        {
            let sender = sender.clone();
            scope.spawn(move || sender.send(run_step(root, step)));
        }
        scope.spawn(move || sender.send(check_manifests(root)));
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

fn run_step(root: &Path, step: &Step) -> Outcome {
    let start = Instant::now();
    let output = Command::new("cargo")
        .args(step.args)
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join(step.target_dir))
        .envs(step.env.iter().copied())
        .stdin(Stdio::null())
        .output();
    let failure = match output {
        Ok(output) if output.status.success() => None,
        Ok(output) => Some(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )),
        Err(error) => Some(format!("cargo did not start: {error}")),
    };
    Outcome {
        name: step.name,
        failure,
        took: start.elapsed(),
    }
}

fn check_manifests(root: &Path) -> Outcome {
    let start = Instant::now();
    let failure = match manifests::problems(root) {
        Ok(problems) if problems.is_empty() => None,
        Ok(problems) => Some(problems.join("\n")),
        Err(error) => Some(format!("reading the manifests: {error}")),
    };
    Outcome {
        name: "manifests",
        failure,
        took: start.elapsed(),
    }
}
