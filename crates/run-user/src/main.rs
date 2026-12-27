//! `run-user [--store FILE] PROGRAM [ARGS...]`: runs a static arm64 Linux program, with the environment
//! this one has.
//!
//! On an x86-64 host it is translated. With a store, what is translated is kept in that file, and the
//! next run takes it from there. On an arm64 one it runs in place, and there is nothing to keep.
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

#[cfg(not(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_os = "linux")
)))]
fn start() -> Result<u8, String> {
    Err("no ARM program runs on this host".to_owned())
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_os = "linux")
))]
fn start() -> Result<u8, String> {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;

    use linux_user::{Program, StdOs};
    use run_user::End;

    let mut arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut store = None;
    if arguments.first().is_some_and(|first| first == "--store") {
        if arguments.len() < 2 {
            return Err(host::USAGE.to_owned());
        }
        store = arguments.drain(..2).next_back();
    }
    let name = arguments.first().ok_or(host::USAGE)?;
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
    let end = host::run(&program, store.as_deref(), &mut os)
        .map_err(|error| format!("{}: {error}", name.display()))?;
    match end {
        End::Status(status) => Ok(status),
        End::Signal { number, .. } => {
            eprintln!("run-user: {}: {end}", name.display());
            Ok(128 + number)
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod host {
    use std::error::Error;
    use std::ffi::OsStr;
    use std::io;
    use std::path::Path;

    use by_hand::Translator;
    use cache::store::{Kept, Room};
    use linux_user::{Program, StdOs};
    use run_user::{End, HWCAP, StoreFile, features, identity};
    use state::Plan;

    pub(crate) const USAGE: &str = "usage: run-user [--store FILE] PROGRAM [ARGS...]";

    pub(crate) fn run(
        program: &Program<'_>,
        store: Option<&OsStr>,
        os: &mut StdOs,
    ) -> Result<End, Box<dyn Error>> {
        /// Bytes for the units that stay in memory, and what is known of others.
        const ROOM: Room = Room::of(128 << 20);
        let plan = Plan::new(features());
        let store = store
            .map(|path| Ok((StoreFile::open(Path::new(path))?, identity(&plan, HWCAP)?)))
            .transpose()
            .map_err(|error: io::Error| format!("the translation file: {error}"))?;
        let kept = store.as_ref().map(|(file, by)| Kept::open(file, *by, ROOM));
        let mut translator = Translator::new(plan.clone());
        Ok(run_user::run(
            program,
            HWCAP,
            os,
            &mut translator,
            &plan,
            kept.as_ref(),
        )?)
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
mod host {
    use std::error::Error;
    use std::ffi::OsStr;

    use linux_user::{Program, StdOs};
    use run_user::End;

    pub(crate) const USAGE: &str = "usage: run-user PROGRAM [ARGS...]";
    /// AT_HWCAP's bits, of what `inplace` has for every instruction of the feature: FP, ASIMD, CRC32,
    /// ATOMICS, LRCPC, ASIMDDP, ILRCPC, SB, PACA and PACG.
    const HWCAP: u64 =
        1 | 1 << 1 | 1 << 7 | 1 << 8 | 1 << 15 | 1 << 20 | 1 << 26 | 1 << 29 | 1 << 30 | 1 << 31;

    pub(crate) fn run(
        program: &Program<'_>,
        store: Option<&OsStr>,
        os: &mut StdOs,
    ) -> Result<End, Box<dyn Error>> {
        if store.is_some() {
            return Err("nothing is translated here, so there is nothing to keep".into());
        }
        Ok(run_user::run(program, [HWCAP, 0], os)?)
    }
}
