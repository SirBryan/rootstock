//! For build scripts: a number for all that a crate is made of, which is another one as soon as any of it changes.
//!
//! It is taken of the sources of the crate and of every crate that it depends on, as their `Cargo.toml` say, so nobody keeps a list. And
//! of the features and settings that cargo builds the crate with, and the compiler's version. What can't be told by these is refused, and
//! the build with it: a dependency from outside of the workspace, one that has features of its own, as only cargo knows which of them are
//! on, a source that takes in a file by its name or a variable, and any form of a `Cargo.toml` that isn't read here.
//!
//! Left out is what the compiler doesn't read either: the file and the directory of a module that is there for tests, or for a feature that
//! is off, as `left_out` tells them.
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
        // The others have no features.
        let has = |feature: &str| var(variable(feature)).is_ok();
        sources(dir, &has, &mut hash)?;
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
        concat!("path", " = \""),
        concat!("include", "!("),
        concat!("include_str", "!("),
        concat!("include_bytes", "!("),
        concat!("env", "!("),
    ];
    let code = source.split("#[cfg(test)]\nmod tests {").next()?;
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

/// The variable that cargo sets for a feature that is on.
fn variable(feature: &str) -> String {
    let name = feature.to_uppercase().replace('-', "_");
    format!("CARGO_FEATURE_{name}")
}

/// The modules that a source names and that the compiler doesn't look for: those with `#[cfg(test)]` or `#[cfg(feature = "...")]`, for one
/// that is off, in the line before their own, where nothing else in the file is like that line. In any other form they count, which is
/// always right. No other file can have them: `#[path]` is refused, and a module is looked for beside the one that names it.
fn left_out<'a>(source: &'a str, has: &'a impl Fn(&str) -> bool) -> impl Iterator<Item = &'a str> {
    let module = |line: &'a str| {
        let line = line.trim().strip_suffix(';')?;
        let name = line.rsplit_once("mod ")?.1;
        let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
        name.chars().all(is_plain).then_some(name)
    };
    let is_off = move |line: &str| {
        let line = line.trim();
        let feature = line.strip_prefix("#[cfg(feature = \"");
        let feature = feature.and_then(|rest| rest.strip_suffix("\")]"));
        line == "#[cfg(test)]" || feature.is_some_and(|name| !name.contains('"') && !has(name))
    };
    let is_once = move |name: &&str| {
        let all = source.lines().filter_map(module);
        all.filter(|other| other == name).count() == 1
    };
    let both = source.lines().zip(source.lines().skip(1));
    both.filter_map(move |(before, line)| is_off(before).then(|| module(line)).flatten())
        .filter(is_once)
}

/// All files of a crate's directory, by their names, but for those that others don't get. `has` says whether a feature is on.
fn sources(dir: &Path, has: &impl Fn(&str) -> bool, hash: &mut DefaultHasher) -> io::Result<()> {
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
    let mut out = Vec::new();
    for file in files.iter().filter(|file| is_rust(file)) {
        let source = fs::read_to_string(file)?;
        // Where the modules of this one are.
        let of_its_own = ["lib.rs", "mod.rs", "main.rs"]
            .iter()
            .any(|name| file.ends_with(name));
        let beside = file.with_extension("");
        let beside = if of_its_own {
            file.parent()
        } else {
            Some(&*beside)
        };
        for name in left_out(&source, has) {
            out.extend(beside.map(|beside| beside.join(name)));
        }
    }
    // Both `name.rs` and `name/`.
    let is_out = |file: &Path| {
        let of = |out: &PathBuf| file.starts_with(out) || file == out.with_extension("rs");
        out.iter().any(of)
    };
    for file in files.iter().filter(|file| !is_out(file)) {
        let name = file.strip_prefix(dir).map_err(Error::other)?;
        // As it is called on any system.
        let parts = name
            .components()
            .map(|part| part.as_os_str().to_string_lossy());
        parts.collect::<Vec<_>>().join("/").hash(hash);
        let bytes = fs::read(file)?;
        if is_rust(file)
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

fn is_rust(file: &Path) -> bool {
    file.extension().is_some_and(|name| name == "rs")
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
            self.top_with(&|_| false)
        }

        fn top_with(&self, has: &impl Fn(&str) -> bool) -> io::Result<(Vec<String>, u64)> {
            let crates = crates(&self.0.join("crates/top"))?;
            let mut hash = DefaultHasher::new();
            for dir in crates.values() {
                sources(dir, has, &mut hash)?;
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
    fn a_module_counts_only_if_the_compiler_may_read_it() {
        let all = Workspace::new("modules");
        let is_on = |feature: &str| feature == "on-too";
        let number = || all.top_with(&is_on).unwrap().1;
        for (named, counts) in [
            ("mod other;", true),
            ("#[cfg(feature = \"off\")]\nmod other;", false),
            ("#[cfg(feature = \"off\")]\npub mod other;", false),
            ("#[cfg(feature = \"off\")]\npub(crate) mod other;", false),
            ("#[cfg(test)]\nmod other;", false),
            ("#[cfg(feature = \"on-too\")]\nmod other;", true),
            // Read in one of two ways.
            (
                "#[cfg(feature = \"off\")]\nmod other;\n#[cfg(not(feature = \"off\"))]\nmod other;",
                true,
            ),
            (
                "#[cfg(feature = \"off\")]\nmod other;\n    pub(crate) mod other;",
                true,
            ),
            // What nobody has to know the meaning of.
            ("#[cfg(not(feature = \"off\"))]\nmod other;", true),
            ("#[cfg(any(test, feature = \"off\"))]\nmod other;", true),
            ("#[cfg(feature = \"off\")]\n#[macro_use]\nmod other;", true),
            ("#[cfg(feature = \"off\")]\nmod one;\nmod other;", true),
        ] {
            for (names, file, all_of_it) in [
                ("src/lib.rs", "src/other.rs", "src/other/deep/more.rs"),
                ("src/one.rs", "src/one/other.rs", "src/one/other/more.rs"),
                ("src/two/mod.rs", "src/two/other.rs", "src/two/other/mod.rs"),
            ] {
                all.put(&format!("crates/top/{names}"), &format!("{named}\n"));
                for file in [file, all_of_it] {
                    let file = format!("crates/top/{file}");
                    all.put(&file, "// One.\n");
                    let before = number();
                    all.put(&file, "// Another.\n");
                    assert_eq!(number() != before, counts, "{names}: {named}, {file}");
                }
                // One of that name elsewhere is another module.
                let before = number();
                all.put("crates/top/src/three/other.rs", "// One.\n");
                assert_ne!(number(), before);
                fs::remove_dir_all(all.0.join("crates/top/src")).unwrap();
            }
        }
        assert_eq!(variable("on-too"), "CARGO_FEATURE_ON_TOO");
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
            (
                "#[cfg_attr(unix, path = \"../../beside/src/lib.rs\")]\nmod other;",
                false,
            ),
            ("#[cfg(test)]\nmod tests;\ninclude!(\"table.rs\");", false),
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
