//! `cargo xtask programs`: real programs through run-user, against what a real ARM CPU makes of them.
//!
//! `make DIR` builds them in a container and notes what each does there: it needs Docker on an ARM
//! host. `record DIR` only notes that again, after a script that they run has changed. `run DIR` then
//! compares, on any host that run-user runs on, x86-64 or arm64, and `speed DIR` compares the loads of
//! `scripts/programs/loads` with the same programs made for this CPU. DIR moves between hosts as a
//! whole, and no part of it by itself; it stays out of the repository, as it holds other people's programs.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::vm::succeeded;

const IMAGE: &str = "alpine:3.20";
const MISLED: &str = "-misled";
/// The same programs for ARMv8.4, with signed returns and atomics in one instruction, in a directory beside the others.
const SIGNED: &str = "signed";
/// The sum over DIR/src that the outputs beside it, in DIR/expected, are of.
const SOURCES: &str = "expected.sources";
/// Far more than any takes, even beside other work.
const LIMIT: Duration = Duration::from_secs(300);
/// All that a program finds in its environment.
const ENVIRONMENT: [(&str, &str); 6] = [
    ("HOME", "/"),
    ("LC_ALL", "C"),
    ("PYTHONDONTWRITEBYTECODE", "1"),
    ("PYTHONHOME", "python"),
    ("PYTHONHASHSEED", "1"),
    ("TZ", "UTC0"),
];

/// A name, and the arguments after it, of which the first is a program. They run in DIR.
const PROGRAMS: &[(&str, &[&str])] = &[
    ("hello", &["hello", "x"]),
    ("libc", &["libc"]),
    ("libc-O0", &["libc-O0"]),
    ("throws", &["throws"]),
    ("echo", &["busybox", "echo", "hi"]),
    ("sh", &["busybox", "sh", "src/script.sh"]),
    ("awk", &["busybox", "awk", AWK]),
    ("awk-file", &["busybox", "awk", AWK_FILE, "src/sqlite3.h"]),
    ("sha256", &["busybox", "sha256sum", "aarch64/python"]),
    ("digest-sha256", &["digest", "sha256", "aarch64/python"]),
    ("digest-sha512", &["digest", "sha512", "aarch64/python"]),
    ("digest-sha3", &["digest", "sha3-256", "aarch64/python"]),
    ("sha512", &["busybox", "sha512sum", "aarch64/python"]),
    ("sha3", &["busybox", "sha3sum", "aarch64/python"]),
    ("md5", &["busybox", "md5sum", "aarch64/python"]),
    ("cksum", &["busybox", "cksum", "aarch64/python"]),
    ("sort", &["busybox", "sort", "src/sqlite3.h"]),
    (
        "grep",
        &[
            "busybox",
            "grep",
            "-cE",
            "^#define +SQLITE_[A-Z]+",
            "src/sqlite3.h",
        ],
    ),
    (
        "sed",
        &[
            "busybox",
            "sed",
            "-n",
            r"s/^#define \(SQLITE_[A-Z]*\) .*/\1/p",
            "src/sqlite3.h",
        ],
    ),
    ("gzip", &["busybox", "gzip", "-c", "src/sqlite3.c"]),
    ("bc", &["busybox", "bc", "src/numbers.bc"]),
    ("od", &["busybox", "od", "-c", "aarch64/hello"]),
    ("base64", &["busybox", "base64", "aarch64/hello"]),
    (
        "diff",
        &["busybox", "diff", "src/script.lua", "src/script.sh"],
    ),
    ("ls", &["busybox", "ls", "-R1", "tcc"]),
    ("date", &["busybox", "date", "-u", "-d", "@1000000000"]),
    ("factor", &["busybox", "factor", "1234567890123456789"]),
    ("lua", &["lua", "src/script.lua"]),
    (
        "tcc-preprocess",
        &[
            "tcc",
            "-Btcc",
            "-nostdinc",
            "-Itcc/include",
            "-E",
            "src/sqlite3.c",
        ],
    ),
    (
        "tcc-run",
        &["tcc", "-Btcc", "-nostdlib", "-run", "src/compiled.c", "x"],
    ),
    ("sql", &["sql"]),
    (
        "speedtest1",
        &["speedtest1", "--memdb", "--size", "5", "--verify"],
    ),
    (
        "fuzzcheck-1",
        &["fuzzcheck", "--limit-mem", "40M", "fuzz/fuzzdata1.db"],
    ),
    (
        "fuzzcheck-2",
        &["fuzzcheck", "--limit-mem", "40M", "fuzz/fuzzdata2.db"],
    ),
    (
        "fuzzcheck-3",
        &["fuzzcheck", "--limit-mem", "40M", "fuzz/fuzzdata3.db"],
    ),
    (
        "fuzzcheck-4",
        &["fuzzcheck", "--limit-mem", "40M", "fuzz/fuzzdata4.db"],
    ),
    (
        "fuzzcheck-5",
        &["fuzzcheck", "--limit-mem", "40M", "fuzz/fuzzdata5.db"],
    ),
    (
        "fuzzcheck-6",
        &["fuzzcheck", "--limit-mem", "40M", "fuzz/fuzzdata6.db"],
    ),
    (
        "fuzzcheck-7",
        &["fuzzcheck", "--limit-mem", "40M", "fuzz/fuzzdata7.db"],
    ),
    (
        "fuzzcheck-8",
        &["fuzzcheck", "--limit-mem", "40M", "fuzz/fuzzdata8.db"],
    ),
    ("python", &["python", "src/script.py"]),
    ("python-tests", PYTHON_TESTS),
];

/// Those that take longer than all the others together: they run only if they are asked for by name.
const LONG: &[&str] = &[
    "fuzzcheck-1",
    "fuzzcheck-2",
    "fuzzcheck-3",
    "fuzzcheck-5",
    "fuzzcheck-6",
    "fuzzcheck-7",
    "fuzzcheck-8",
];

/// Python's own tests, of those that need no other process and no thread.
const PYTHON_TESTS: &[&str] = &[
    "python",
    "-m",
    "unittest",
    "test.test_binascii",
    "test.test_bisect",
    "test.test_class",
    "test.test_collections",
    "test.test_complex",
    "test.test_deque",
    "test.test_dict",
    "test.test_generators",
    "test.test_grammar",
    "test.test_heapq",
    "test.test_list",
    "test.test_long",
    "test.test_memoryview",
    "test.test_pow",
    "test.test_range",
    "test.test_slice",
    "test.test_string",
    "test.test_strtod",
    "test.test_syntax",
    "test.test_textwrap",
    "test.test_tuple",
    "test.test_zlib",
];

const AWK: &str = r#"BEGIN {
    for (i = 0; i < 1000; i++) sum += i * 1.5
    print sum, sin(1), exp(2), 2 ^ 0.5
    n = split("a b c", parts); print n, parts[3], toupper("abc"), substr("a b c", 2, 3)
    printf "%5.3f|%-6s|%x\n", 3.14159, "ab", 255
}"#;
const AWK_FILE: &str = "{ for (i = 1; i <= NF; i++) seen[$i]++ }
    END { for (word in seen) n += seen[word] * length(word); print NR, n }";

const USAGE: &str = "\
usage: cargo xtask programs make DIR
       cargo xtask programs record DIR
       cargo xtask programs run DIR [NAME...]
       cargo xtask programs speed DIR [NAME... | --hot NAME [UNITS] | --cost [NAME...]]";

pub(crate) fn run(root: &Path, args: &[&str]) -> ExitCode {
    let result = match args {
        ["make", directory] => fs::create_dir_all(directory)
            .and_then(|()| fs::canonicalize(directory))
            .and_then(|directory| make(root, &directory)),
        ["record", directory] => {
            fs::canonicalize(directory).and_then(|directory| record(root, &directory))
        }
        ["run", directory, wanted @ ..] => {
            fs::canonicalize(directory).and_then(|directory| compare(root, &directory, wanted))
        }
        ["speed", directory, arguments @ ..] => {
            fs::canonicalize(directory).and_then(|directory| speed(root, &directory, arguments))
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("xtask: programs: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Builds the programs, and records what they do.
fn make(root: &Path, directory: &Path) -> io::Result<bool> {
    let mount = |path: &Path, to: &str| format!("{}:{to}", path.display());
    for (cpu, what) in [("arm64", ""), ("arm64", SIGNED), ("amd64", "")] {
        let status = Command::new("docker")
            .args([
                "run",
                "--rm",
                &format!("--platform=linux/{cpu}"),
                "--volume",
            ])
            .arg(mount(&root.join("scripts/programs"), "/source:ro"))
            .arg("--volume")
            .arg(mount(directory, "/made"))
            .args([IMAGE, "sh", "/source/build.sh", what])
            .status();
        if !succeeded(&format!("building the programs for {cpu} {what}"), status) {
            return Ok(false);
        }
    }
    record(root, directory)
}

/// Gives the programs the repository's scripts, and keeps what each does on this host's CPU in DIR/expected.
fn record(root: &Path, directory: &Path) -> io::Result<bool> {
    let mount = |path: &Path, to: &str| format!("{}:{to}", path.display());
    let sources = directory.join("src");
    for ours in in_order(&root.join("scripts/programs/src"))? {
        let theirs = sources.join(ours.file_name().unwrap_or_default());
        let new = fs::read(&ours)?;
        if fs::read(&theirs).is_ok_and(|old| old == new) {
            continue;
        }
        if ours
            .extension()
            .is_some_and(|extension| extension == "c" || extension == "cc")
        {
            eprintln!(
                "{} is not what the programs were made of: `make` them again",
                ours.display()
            );
            return Ok(false);
        }
        fs::write(theirs, new)?;
    }
    let expected = directory.join("expected");
    fs::create_dir_all(&expected)?;
    let mut right = true;
    let signed = directory.join("signed-says");
    for (name, arguments) in PROGRAMS {
        for (programs, to) in [("aarch64", &expected.join(name)), (SIGNED, &signed)] {
            let mut command = Command::new("docker");
            command
                .args(["run", "--rm", "--platform=linux/arm64", "--network=none"])
                .args(["--volume", &mount(directory, "/made:ro"), "--workdir=/made"]);
            for (key, value) in ENVIRONMENT {
                command.arg(format!("--env={key}={value}"));
            }
            command.args([IMAGE, &format!("{programs}/{}", arguments[0])]);
            command.args(&arguments[1..]);
            let ran = output(command, to)?;
            // Docker's own failures.
            if ran.status.is_none_or(|status| (125..128).contains(&status)) {
                eprintln!("{name}: {programs} did not run: {}", ran.said.join("\n"));
                right = false;
            }
        }
        let [expects, says] = [&expected.join(name), &signed].map(fs::read);
        let (expects, says) = (expects?, says?);
        if expects != says {
            let difference = first_difference(&expects, &says);
            eprintln!("{name}: the signed one says something else here: {difference}");
            right = false;
        }
    }
    fs::remove_file(signed)?;
    // Last, so that outputs of which only some are new have the old sum, or none.
    if right {
        fs::write(directory.join(SOURCES), sum(&sources)?)?;
    }
    Ok(right)
}

fn in_order(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

/// Another number for other files, names or contents: FNV-1a, by eight bytes at a time.
fn sum(directory: &Path) -> io::Result<String> {
    let mut sum = 0xcbf2_9ce4_8422_2325_u64;
    for path in in_order(directory)? {
        let name = path.file_name().unwrap_or_default().as_encoded_bytes();
        let contents = fs::read(&path)?;
        let lengths = [name.len() as u64, contents.len() as u64];
        let words = name.chunks(8).chain(contents.chunks(8)).map(|bytes| {
            let mut word = [0; 8];
            word[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(word)
        });
        for word in lengths.into_iter().chain(words) {
            sum = (sum ^ word).wrapping_mul(0x100_0000_01b3);
        }
    }
    Ok(format!("{sum:016x}\n"))
}

/// What is wrong with DIR, where the outputs in it are not of the sources in it.
fn of_other_sources(directory: &Path) -> io::Result<Option<String>> {
    let (now, then) = (
        sum(&directory.join("src"))?,
        fs::read_to_string(directory.join(SOURCES)).unwrap_or_default(),
    );
    Ok((now != then).then(|| {
        format!(
            "these outputs are of other sources: {} has {:?} for the sum over src, which is {:?} now. Copy the \
             directory as a whole, or `record` it again",
            directory.join(SOURCES).display(),
            then.trim_end(),
            now.trim_end(),
        )
    }))
}

/// Runs the programs as they are, and the signed ones, which have the same to say. Where they are translated, twice more
/// with a store: once to fill it, once to take from it. And once with units that were made with false words around theirs,
/// which must not matter (`crates/run-user/src/misled.rs`).
fn compare(root: &Path, directory: &Path, wanted: &[&str]) -> io::Result<bool> {
    if let Some(wrong) = of_other_sources(directory)? {
        eprintln!("xtask: programs: {wrong}");
        return Ok(false);
    }
    let target = root.join("target");
    let build = Command::new("cargo")
        .args(["build", "--release", "--locked", "--package=run-user"])
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(root)
        .status();
    if !succeeded("building run-user", build) {
        return Ok(false);
    }
    let made = target.join("programs");
    let _ = fs::remove_dir_all(&made);
    fs::create_dir_all(&made)?;
    let mut right = true;
    let mut out = io::stdout().lock();
    let has_signed = directory.join(SIGNED).is_dir();
    if !has_signed {
        writeln!(out, "no signed programs are there: `make` makes them")?;
    }
    for name in wanted {
        if !PROGRAMS.iter().any(|(other, _)| other == name) {
            writeln!(out, "{name}: no such program")?;
            right = false;
        }
    }
    for (name, arguments) in PROGRAMS {
        let runs = match wanted {
            [] => !LONG.contains(name),
            _ => wanted.contains(name),
        };
        if !runs {
            continue;
        }
        let expected = directory.join("expected").join(name);
        let store = made.join(format!("{name}.store"));
        let expects = fs::read(&expected)?;
        // What run-user or the program said, and what differs, but the same thing once only.
        let mut notes: Vec<String> = Vec::new();
        write!(out, "{name:16}")?;
        let is_translated = cfg!(target_arch = "x86_64");
        let ways = [
            ("", None, true),
            (SIGNED, None, has_signed),
            ("-filling", Some(&store), is_translated),
            ("-stored", Some(&store), is_translated),
            (MISLED, None, is_translated),
        ];
        for (how, store, _) in ways.into_iter().filter(|(.., runs)| *runs) {
            let mut command = Command::new(target.join("release/run-user"));
            command.current_dir(directory).env_clear().envs(ENVIRONMENT);
            if let Some(store) = store {
                command.arg("--store").arg(store);
            }
            if how == MISLED {
                command.args(["--misled", "1"]);
            }
            let programs = if how == SIGNED { SIGNED } else { "aarch64" };
            command.arg(Path::new(programs).join(arguments[0]));
            command.args(&arguments[1..]);
            let to = made.join(format!("{name}{how}"));
            let ran = output(command, &to)?;
            let made = fs::read(&to)?;
            let same = made == expects;
            right &= same;
            let time = format!("{:.2} s", ran.took.as_secs_f64());
            write!(out, "{:>10}{}", time, if same { "" } else { " WRONG" })?;
            let mut news = ran.said;
            if !same {
                news.push(first_difference(&expects, &made));
            }
            news.retain(|note| !notes.contains(note));
            notes.append(&mut news);
        }
        writeln!(out)?;
        for note in notes {
            writeln!(out, "    {note}")?;
        }
        out.flush()?;
    }
    Ok(right)
}

/// The first line that is not as it should be.
fn first_difference(expects: &[u8], made: &[u8]) -> String {
    let mut expects = expects.split(|&byte| byte == b'\n');
    let mut made = made.split(|&byte| byte == b'\n');
    let short = |line: Option<&[u8]>| match line {
        Some(line) => format!(
            "{:?}",
            String::from_utf8_lossy(&line[..line.len().min(100)])
        ),
        None => "nothing".into(),
    };
    let mut number = 1;
    loop {
        let (a, b) = (expects.next(), made.next());
        if a != b {
            return format!("line {number}: expected {}, got {}", short(a), short(b));
        }
        number += 1;
    }
}

/// Compares the loads' times, or shows where one's time goes.
fn speed(root: &Path, directory: &Path, arguments: &[&str]) -> io::Result<bool> {
    let target = root.join("target");
    let how = arguments.first().copied();
    // With the counts it is another program, and stays beside this one.
    let (target, features): (_, &[&str]) = match how {
        Some("--cost") => (target.join("count"), &["--features=speed/count"]),
        _ => (target, &[]),
    };
    let build = Command::new("cargo")
        .args(["build", "--quiet", "--profile=dist", "--locked"])
        .args(["--package=run-user", "--package=speed"])
        .args(features)
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(root)
        .status();
    if !succeeded("building run-user and speed", build) {
        return Ok(false);
    }
    let mut command = Command::new(target.join("dist/speed"));
    command.arg("--loads").arg(directory);
    command.arg(root.join("scripts/programs/loads"));
    if !matches!(how, Some("--hot" | "--cost" | "--branches")) {
        command.arg(target.join("dist/run-user"));
    }
    Ok(succeeded("the loads", command.args(arguments).status()))
}

struct Ran {
    /// `None` where a signal ended it or it took too long.
    status: Option<i32>,
    took: Duration,
    /// The lines it wrote to standard error, or the last of them.
    said: Vec<String>,
}

/// Runs a command, and puts what it writes and its status into the file `to`.
fn output(mut command: Command, to: &Path) -> io::Result<Ran> {
    let errors = PathBuf::from(format!("{}.stderr", to.display()));
    let mut child = command
        .stdin(Stdio::null())
        .stdout(File::create(to)?)
        .stderr(File::create(&errors)?)
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        if started.elapsed() > LIMIT {
            child.kill()?;
            child.wait()?;
            break None;
        }
        thread::sleep(Duration::from_millis(2));
    };
    let took = started.elapsed();
    let written = fs::read(to)?;
    let mut file = BufWriter::new(File::create(to)?);
    for line in written.split_inclusive(|&byte| byte == b'\n') {
        let kept = without_times(line);
        file.write_all(kept)?;
        if kept.len() < line.len() {
            file.write_all(b"\n")?;
        }
    }
    writeln!(
        file,
        "status {}",
        status.map_or("none".into(), |n| n.to_string())
    )?;
    file.flush()?;
    let said = String::from_utf8_lossy(&fs::read(&errors)?).into_owned();
    fs::remove_file(&errors)?;
    let lines: Vec<&str> = said.lines().collect();
    let said = lines[lines.len().saturating_sub(12)..]
        .iter()
        .map(|line| (*line).to_owned())
        .collect();
    Ok(Ran { status, took, said })
}

/// A line up to where SQLite's test programs say how long something took.
fn without_times(line: &[u8]) -> &[u8] {
    let is_time = |text: &[u8]| {
        text.iter()
            .all(|byte| byte.is_ascii_digit() || *byte == b'.')
    };
    if let Some(start) = line.strip_suffix(b" seconds\n")
        && let Some(at) = start.iter().rposition(|&byte| byte == b' ')
        && is_time(&start[at + 1..])
    {
        return &start[..at];
    }
    if let Some(start) = line.strip_suffix(b"s\n")
        && let Some(at) = start.iter().rposition(|&byte| byte == b' ')
        && start[at + 1..].contains(&b'.')
        && is_time(&start[at + 1..])
    {
        return &start[..at];
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_line_that_differs_is_told() {
        let told = |a: &str, b: &str| first_difference(a.as_bytes(), b.as_bytes());
        assert_eq!(
            told("a\nb\nc", "a\nx\ny"),
            r#"line 2: expected "b", got "x""#
        );
        assert_eq!(told("a", "a\n"), r#"line 2: expected nothing, got """#);
    }

    #[test]
    fn outputs_of_other_sources_are_told_from_wrong_ones() {
        let directory = std::env::temp_dir().join(format!("xtask-sources-{}", std::process::id()));
        let script = directory.join("src/script.sh");
        fs::create_dir_all(directory.join("src")).unwrap();
        fs::write(&script, "echo a\n").unwrap();
        let wrong = || of_other_sources(&directory).unwrap();
        assert!(wrong().is_some(), "no sum at all");
        fs::write(
            directory.join(SOURCES),
            sum(&directory.join("src")).unwrap(),
        )
        .unwrap();
        assert_eq!(wrong(), None);
        fs::write(&script, "echo b\n").unwrap();
        assert!(wrong().unwrap().contains("of other sources"));
        fs::write(&script, "echo a\n").unwrap();
        assert_eq!(wrong(), None);
        fs::rename(&script, directory.join("src/other.sh")).unwrap();
        assert!(wrong().is_some(), "another name");
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn times_are_cut_off_and_nothing_else_is() {
        let cut = |line: &str| String::from_utf8(without_times(line.as_bytes()).to_vec()).unwrap();
        assert_eq!(cut(" 100 - inserts...    0.031s\n"), " 100 - inserts...   ");
        assert_eq!(cut("0 errors in 1.853 seconds\n"), "0 errors in");
        for line in ["these words\n", "in 12s\n", "0.5s", "many seconds\n"] {
            assert_eq!(cut(line), line);
        }
    }
}
