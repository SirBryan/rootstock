//! `run-user [--store FILE] PROGRAM [ARGS...]`: runs a static arm64 Linux program on an x86-64 host,
//! with the environment this one has. With a store, what is translated is kept in that file, and the
//! next run takes it from there.
//!
//! It ends as the program did: with its status, or with 128 and the number of the signal that ended
//! it. 125 says that it was not the program's doing.

use std::process::ExitCode;

const NOT_THE_PROGRAM: u8 = 125;

fn main() -> ExitCode {
    let status = start().unwrap_or_else(|error| {
        eprintln!("run-user: {error}");
        NOT_THE_PROGRAM
    });
    ExitCode::from(status)
}

#[cfg(not(target_arch = "x86_64"))]
fn start() -> Result<u8, String> {
    Err("this host's CPU is not an x86-64 one".to_owned())
}

#[cfg(target_arch = "x86_64")]
fn start() -> Result<u8, String> {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use cache::store::Kept;
    use linux_user::{Program, StdOs};
    use run_user::{End, StoreFile, identity, run};
    use state::{Features, Plan};
    use xlate::Translator;

    /// FP and ASIMD, which every arm64 Linux has.
    const HWCAP: [u64; 2] = [0b11, 0];

    const USAGE: &str = "usage: run-user [--store FILE] PROGRAM [ARGS...]";

    let mut arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut store = None;
    if arguments.first().is_some_and(|first| first == "--store") {
        if arguments.len() < 2 {
            return Err(USAGE.to_owned());
        }
        store = arguments.drain(..2).next_back();
    }
    let name = arguments.first().ok_or(USAGE)?;
    let named = |error| format!("{}: {error}", name.display());
    let path = std::fs::canonicalize(name).map_err(named)?;
    let file = std::fs::read(&path).map_err(named)?;
    let environment: Vec<OsString> = std::env::vars_os()
        .map(|(mut variable, value)| {
            variable.push("=");
            variable.push(value);
            variable
        })
        .collect();
    fn bytes(strings: &[OsString]) -> Vec<&[u8]> {
        strings.iter().map(|s| OsStr::as_bytes(s)).collect()
    }
    let program = Program {
        file: &file,
        path: path.as_os_str().as_bytes(),
        arguments: &bytes(&arguments),
        environment: &bytes(&environment),
    };

    let mut os = StdOs::new().map_err(|error| format!("the standard streams: {error}"))?;
    let plan = Plan::new(Features::default());
    let store = store
        .map(|path| Ok((StoreFile::open(Path::new(&path))?, identity(&plan, HWCAP)?)))
        .transpose()
        .map_err(|error: std::io::Error| format!("the translation file: {error}"))?;
    let kept = store.as_ref().map(|(file, by)| Kept::open(file, *by));
    let end = run(
        &program,
        HWCAP,
        &mut os,
        &mut Translator::new(plan.clone()),
        &plan,
        kept.as_ref(),
    )
    .map_err(|error| format!("{}: {error}", name.display()))?;
    match end {
        End::Status(status) => Ok(status),
        End::Signal { number, .. } => {
            eprintln!("run-user: {}: {end}", name.display());
            Ok(128 + number)
        }
    }
}
