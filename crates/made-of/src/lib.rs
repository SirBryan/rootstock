//! For build scripts: a number for all that a crate is made of, which is another one as soon as any of it changes.
//!
//! It is taken of the sources of the crate and of every crate that it depends on, as their `Cargo.toml` say, so nobody keeps a list. And
//! of the features and settings that cargo builds the crate with, and the compiler's version. What can't be told by these is refused, and
//! the build with it: a dependency from outside of the workspace, one that has features of its own, as only cargo knows which of them are
//! on, a source that takes in a file by its name or a variable, and any form of a `Cargo.toml` that isn't read here.
//!
//! ```no_run
//! // build.rs
//! fn main() -> std::io::Result<()> {
//!     made_of::tell()
//! }
//! ```
//!
//! ```ignore
//! // The crate then has MADE_OF, the number, and MADE_OF_CRATES, the names.
//! include!(concat!(env!("OUT_DIR"), "/made_of.rs"));
//! ```

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::env::{var, vars};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::io::{self, Error};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, str};

/// Not part of a crate as others are built with it.
const BESIDE: [&str; 6] = [
    "README.md",
    "benches",
    "examples",
    "target",
    "tests",
    "Cargo.lock",
];

/// For the build script of the crate it is about.
///
/// # Errors
/// What can't be read, or be told by the sources.
pub fn tell() -> io::Result<()> {
    let env = |name: &str| var(name).map_err(|_| refused(format!("cargo doesn't say {name}")));
    let crates = crates(Path::new(&env("CARGO_MANIFEST_DIR")?))?;
    let mut hash = DefaultHasher::new();
    for (name, dir) in &crates {
        println!("cargo::rerun-if-changed={}", dir.display());
        name.hash(&mut hash);
        sources(dir, &mut hash)?;
    }
    println!("cargo::rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    for (name, value) in settings(vars()) {
        (name, value).hash(&mut hash);
    }
    let version = Command::new(env("RUSTC")?).arg("-vV").output()?;
    for line in String::from_utf8_lossy(&version.stdout).lines() {
        // The same compiler on another machine makes the same.
        if !line.starts_with("host: ") {
            line.hash(&mut hash);
        }
    }
    let mut text =
        String::from("/// A number for all that this crate is made of: `made-of` says how.\n");
    let names: Vec<&String> = crates.keys().collect();
    // Writing to a string doesn't fail.
    let _ = write!(
        text,
        "pub const MADE_OF: u64 = {:#x};\n/// The crates that it is of.\npub const MADE_OF_CRATES: &[&str] = &{names:?};\n",
        hash.finish()
    );
    fs::write(Path::new(&env("OUT_DIR")?).join("made_of.rs"), text)
}

fn refused(why: String) -> Error {
    Error::other(why)
}

/// What cargo builds a crate with, but for where.
fn settings(all: impl Iterator<Item = (String, String)>) -> BTreeMap<String, String> {
    let names = ["TARGET", "OPT_LEVEL", "CARGO_ENCODED_RUSTFLAGS"];
    all.filter(|(name, _)| {
        let is_of = |start: &&str| name.starts_with(start);
        names.contains(&name.as_str()) || ["CARGO_CFG_", "CARGO_FEATURE_"].iter().any(is_of)
    })
    .collect()
}

/// The crate in this directory and all that it depends on when it is built, by name.
///
/// # Errors
/// See the module.
pub fn crates(root: &Path) -> io::Result<BTreeMap<String, PathBuf>> {
    let workspace = root.ancestors().skip(1).find_map(|dir| {
        let text = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
        text.contains("[workspace]")
            .then(|| (dir.to_path_buf(), text))
    });
    let (top, text) = workspace.ok_or_else(|| refused(format!("{root:?} has no workspace")))?;
    let mut all = BTreeMap::new();
    let mut next = vec![root.to_path_buf()];
    while let Some(dir) = next.pop() {
        let manifest = fs::read_to_string(dir.join("Cargo.toml"))?;
        is_plain(&manifest).map_err(|why| refused(format!("{dir:?}: {why}")))?;
        let name = value(&manifest, "package", "name");
        let name = name.ok_or_else(|| refused(format!("{dir:?} has no name")))?;
        if all.contains_key(&name) {
            continue;
        }
        if dir != root && lines(&manifest, |table| table == "features").count() > 0 {
            return Err(refused(format!(
                "{name} has features, and nobody could tell which are on in what {root:?} is made of"
            )));
        }
        for dependency in dependencies(&manifest)? {
            let line = value(&text, "workspace.dependencies", &dependency);
            let path = line.as_deref().and_then(path_of);
            let path = path.ok_or_else(|| {
                refused(format!(
                    "{name} depends on {dependency}, which is not of the workspace"
                ))
            })?;
            next.push(top.join(path));
        }
        all.insert(name, dir);
    }
    Ok(all)
}

/// Whether all tables of a crate's manifest are written as [`lines`] knows them.
///
/// # Errors
/// What isn't.
fn is_plain(manifest: &str) -> Result<(), String> {
    let mut has_header = false;
    let is_name = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    for line in manifest.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        has_header |= line.starts_with('[');
        let is_header = |line: &str| {
            let name = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'));
            // As in `[[bench]]`.
            let one = |name: &str| name.strip_prefix('[')?.strip_suffix(']').map(str::to_owned);
            let name = name.map(|name| one(name).unwrap_or_else(|| name.to_owned()));
            name.is_some_and(|name| {
                let rest = name
                    .strip_prefix("target.'cfg(")
                    .and_then(|rest| rest.split_once(")'."));
                rest.map_or(&*name, |(_, rest)| rest).chars().all(is_name)
            })
        };
        if !has_header || line.starts_with('[') && !is_header(line) || line.contains("..") {
            return Err(format!("{line} is a form that made-of doesn't read"));
        }
    }
    Ok(())
}

/// A line that has a file or a variable shape the code, which nobody would see here: but for tests, for what a build script wrote and for
/// the documentation.
fn from_outside(source: &str) -> Option<&str> {
    // In pieces, as this file is looked at as well.
    let words = [
        concat!("#[", "path"),
        concat!("include", "!("),
        concat!("include_str", "!("),
        concat!("include_bytes", "!("),
        concat!("env", "!("),
    ];
    let code = source.split("#[cfg(test)]\nmod tests").next()?;
    code.lines().map(str::trim).find(|line| {
        let is_known = ["\"OUT_DIR\"", "\"../README.md\""]
            .iter()
            .any(|name| line.contains(name));
        !line.starts_with("//") && !is_known && words.iter().any(|word| line.contains(word))
    })
}

/// The lines with something in them of the tables whose header is right.
fn lines(manifest: &str, is_right: impl Fn(&str) -> bool) -> impl Iterator<Item = &str> {
    let mut is_in = false;
    manifest.lines().map(str::trim).filter(move |line| {
        if let Some(header) = line.strip_prefix('[') {
            is_in = is_right(header.trim_end_matches(']'));
            return false;
        }
        is_in && !line.is_empty() && !line.starts_with('#')
    })
}

/// The value of a key in a table, without quotes.
fn value(manifest: &str, table: &str, key: &str) -> Option<String> {
    let mut lines = lines(manifest, |its| its == table);
    lines.find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == key).then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// The path in `{ path = "..." }`, if that is all there is.
fn path_of(value: &str) -> Option<&str> {
    let inside = value.strip_prefix('{')?.strip_suffix('}')?.trim();
    let path = inside
        .strip_prefix("path")?
        .trim_start()
        .strip_prefix('=')?;
    let path = path.trim().strip_prefix('"')?.strip_suffix('"')?;
    (!path.contains('"')).then_some(path)
}

/// The names of what a crate depends on when others are built with it.
fn dependencies(manifest: &str) -> io::Result<Vec<String>> {
    let tables = ["dependencies", "build-dependencies"];
    let is_one = |header: &str| {
        let last = header.rsplit('.').next().unwrap_or(header);
        tables.contains(&last) && header != "workspace.dependencies"
    };
    let headers = manifest
        .lines()
        .filter_map(|line| line.trim().strip_prefix('['));
    for header in headers {
        // One with a table of its own.
        if tables.iter().any(|table| {
            header.starts_with(&format!("{table}.")) || header.contains(&format!(".{table}."))
        }) {
            return Err(refused(format!(
                "[{header} is a form that made-of doesn't read"
            )));
        }
    }
    let names = lines(manifest, is_one).map(|line| {
        let name = line.split(['.', '=', ' ']).next().unwrap_or_default();
        let rest = line[name.len()..].replace(' ', "");
        let is_plain = rest == ".workspace=true" || rest == "={workspace=true}";
        is_plain
            .then(|| name.to_owned())
            .ok_or_else(|| refused(format!("{line} is a form that made-of doesn't read")))
    });
    names.collect()
}

/// All files of a crate's directory, by their names, but for those that others don't get.
fn sources(dir: &Path, hash: &mut DefaultHasher) -> io::Result<()> {
    let mut files = Vec::new();
    let mut next = vec![dir.to_path_buf()];
    while let Some(from) = next.pop() {
        for entry in fs::read_dir(&from)? {
            let entry = entry?;
            let name = entry.file_name();
            let is_beside = |beside: &&str| from == dir && name == **beside;
            if name.to_string_lossy().starts_with('.') || BESIDE.iter().any(is_beside) {
                continue;
            }
            if entry.file_type()?.is_dir() {
                next.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    for file in files {
        let name = file.strip_prefix(dir).map_err(Error::other)?;
        // As it is called on any system.
        let parts = name
            .components()
            .map(|part| part.as_os_str().to_string_lossy());
        parts.collect::<Vec<_>>().join("/").hash(hash);
        let bytes = fs::read(&file)?;
        if name.extension().is_some_and(|name| name == "rs")
            && let Some(line) = from_outside(&String::from_utf8_lossy(&bytes))
        {
            return Err(refused(format!(
                "{file:?} takes something in that made-of doesn't see: {line}"
            )));
        }
        bytes.hash(hash);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::env::temp_dir;
    use std::process::id;

    use super::*;

    /// A workspace whose `top` depends on `middle`, that on `low`, and `beside` on nothing.
    struct Workspace(PathBuf);

    impl Workspace {
        fn new(name: &str) -> Workspace {
            let dir = temp_dir().join(format!("made-of-{name}-{}", id()));
            let all = Workspace(dir);
            all.put(
                "Cargo.toml",
                "[workspace]\n[workspace.dependencies]\n\
                 low = { path = \"crates/low\" }\nmiddle = { path = \"crates/middle\" }\nlibc = \"0.2\"\n",
            );
            all.package("top", "[dependencies]\nmiddle.workspace = true\n");
            all.package(
                "middle",
                "[target.'cfg(unix)'.build-dependencies]\nlow = { workspace = true }\n",
            );
            all.package("low", "[dev-dependencies]\nlibc.workspace = true\n");
            all.package("beside", "");
            all
        }

        fn put(&self, name: &str, text: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn package(&self, name: &str, more: &str) {
            let manifest = format!("[package]\nname = \"{name}\"\n\n{more}");
            self.put(&format!("crates/{name}/Cargo.toml"), &manifest);
            self.put(&format!("crates/{name}/src/lib.rs"), "// Nothing.\n");
        }

        fn top(&self) -> io::Result<(Vec<String>, u64)> {
            let crates = crates(&self.0.join("crates/top"))?;
            let mut hash = DefaultHasher::new();
            for dir in crates.values() {
                sources(dir, &mut hash)?;
            }
            Ok((crates.into_keys().collect(), hash.finish()))
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_change_of_what_a_crate_is_made_of_changes_the_number_and_no_other_does() {
        let all = Workspace::new("change");
        let (names, number) = all.top().unwrap();
        assert_eq!(names, ["low", "middle", "top"]);
        for (file, counts) in [
            ("crates/beside/src/lib.rs", false),
            ("crates/low/tests/one.rs", false),
            ("crates/low/README.md", false),
            ("crates/low/src/lib.rs", true),
            ("crates/middle/src/deep/more.rs", true),
            ("crates/top/build.rs", true),
        ] {
            let before = fs::read_to_string(all.0.join(file)).ok();
            all.put(file, "// Something else.\n");
            assert_eq!(all.top().unwrap().1 != number, counts, "{file}");
            match before {
                Some(text) => all.put(file, &text),
                None => fs::remove_file(all.0.join(file)).unwrap(),
            }
            assert_eq!(all.top().unwrap().1, number);
        }
    }

    #[test]
    fn what_the_sources_do_not_tell_is_refused() {
        let all = Workspace::new("refused");
        for more in [
            "[features]\nother = []\n",
            "[dependencies]\nlibc.workspace = true\n",
            "[dependencies]\nlow = { path = \"../low\" }\n",
            "[dependencies]\nlow = { workspace = true, features = [\"x\"] }\n",
            "[dependencies.low]\nworkspace = true\n",
            "[dependencies]\nunknown.workspace = true\n",
            "[features] # Why.\nother = []\n",
            "[ features ]\nother = []\n",
            "[\"features\"]\nother = []\n",
            "[dependencies] # Why.\nlibc.workspace = true\n",
            "[lib]\npath = \"../beside/src/lib.rs\"\n",
        ] {
            all.package("low", more);
            assert!(all.top().is_err(), "{more}");
        }
        all.package("low", "");
        assert!(all.top().is_ok());
        let manifest = fs::read_to_string(all.0.join("crates/low/Cargo.toml")).unwrap();
        all.put(
            "crates/low/Cargo.toml",
            &format!("features.other = []\n{manifest}"),
        );
        assert!(all.top().is_err());
        all.package(
            "low",
            "[[bench]]\nname = \"one\"\n[target.'cfg(any(unix, x = \"[y]\"))'.dependencies]\n",
        );
        assert!(all.top().is_ok());
        // Its own features are known to the build script.
        all.package("top", "[features]\nother = []\n");
        assert!(all.top().is_ok());
    }

    #[test]
    fn a_source_that_takes_in_what_is_not_seen_is_refused() {
        let all = Workspace::new("outside");
        for (line, is_seen) in [
            ("#[path = \"../../beside/src/lib.rs\"]\nmod other;", false),
            (
                "const TEXT: &str = include_str!(\"../../beside/src/lib.rs\");",
                false,
            ),
            ("include!(\"table.rs\");", false),
            ("const NAME: Option<&str> = option_env!(\"NAME\");", false),
            (
                "include!(concat!(env!(\"OUT_DIR\"), \"/made_of.rs\"));",
                true,
            ),
            ("#[doc = include_str!(\"../README.md\")]", true),
            ("// Not include!(\"table.rs\").", true),
            (
                "#[cfg(test)]\nmod tests {\n    const TEXT: &str = include_str!(\"x\");\n}",
                true,
            ),
        ] {
            all.put("crates/low/src/lib.rs", &format!("{line}\n"));
            assert_eq!(all.top().is_ok(), is_seen, "{line}");
        }
    }

    #[test]
    fn features_flags_and_the_target_count_and_directories_do_not() {
        let all = [
            ("TARGET", true),
            ("CARGO_CFG_TARGET_FEATURE", true),
            ("CARGO_FEATURE_COUNT", true),
            ("CARGO_ENCODED_RUSTFLAGS", true),
            ("OUT_DIR", false),
            ("HOME", false),
            ("NUM_JOBS", false),
        ];
        let given = all
            .iter()
            .map(|(name, _)| ((*name).to_owned(), String::new()));
        let found = settings(given);
        for (name, counts) in all {
            assert_eq!(found.contains_key(name), counts, "{name}");
        }
    }
}
