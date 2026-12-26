//! What Cargo itself lets a manifest or the lockfile get wrong.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A crate of `crates/` with a library. Its directory has its package's name.
pub(crate) struct Library {
    pub(crate) name: String,
    /// It says `#![no_std]`, so it must build for the bare CPU.
    pub(crate) no_std: bool,
}

/// The libraries in `crates/`, by name.
pub(crate) fn libraries(root: &Path) -> io::Result<Vec<Library>> {
    let mut libraries = Vec::new();
    for package in packages(root)? {
        let source = package.join("src/lib.rs");
        if let (true, Some(name)) = (source.is_file(), package.file_name()) {
            let no_std = is_no_std(&fs::read_to_string(&source)?);
            libraries.push(Library {
                name: name.to_string_lossy().into_owned(),
                no_std,
            });
        }
    }
    libraries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(libraries)
}

/// The directories of `crates/` that hold a manifest.
fn packages(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut packages = Vec::new();
    for entry in fs::read_dir(root.join("crates"))? {
        let path = entry?.path();
        if path.join("Cargo.toml").is_file() {
            packages.push(path);
        }
    }
    Ok(packages)
}

fn is_no_std(source: &str) -> bool {
    source.lines().any(|line| line.trim() == "#![no_std]")
}

/// Every problem in the staged lockfile and the crates' manifests, a line each.
pub(crate) fn problems(root: &Path) -> io::Result<Vec<String>> {
    let mut problems = Vec::new();
    if has_unused_patch(&staged_lockfile(root)?) {
        problems.push(
            "Cargo.lock: [[patch.unused]] is staged, from a Cargo config above this checkout; run \
             `git config filter.lockfile.clean scripts/clean-lockfile` and stage it again"
                .to_owned(),
        );
    }
    for package in packages(root)?.into_iter().chain([root.join("xtask")]) {
        let path = package.join("Cargo.toml");
        let shown = path.strip_prefix(root).unwrap_or(&path).display();
        let manifest = fs::read_to_string(&path)?;
        if !inherits_lints(&manifest) {
            problems.push(format!("{shown}: add `[lints]` with `workspace = true`"));
        }
        if !package.join("README.md").is_file() {
            problems.push(format!("{shown}: write a README.md beside it"));
        }
        let directory = package.file_name().unwrap_or_default().to_string_lossy();
        if package_name(&manifest) != Some(&*directory) {
            problems.push(format!(
                "{shown}: name the package `{directory}`, as its directory"
            ));
        }
    }
    Ok(problems)
}

/// The lockfile as the next commit will hold it. The one on disk may rightly differ
/// (scripts/clean-lockfile).
fn staged_lockfile(root: &Path) -> io::Result<String> {
    let output = Command::new("git")
        .args(["show", ":Cargo.lock"])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("Cargo.lock is not staged or committed"));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

fn has_unused_patch(lockfile: &str) -> bool {
    lockfile
        .lines()
        .any(|line| line.trim() == "[[patch.unused]]")
}

fn inherits_lints(manifest: &str) -> bool {
    table(manifest, "[lints]").any(|line| line.split_whitespace().eq(["workspace", "=", "true"]))
}

fn package_name(manifest: &str) -> Option<&str> {
    table(manifest, "[package]").find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "name").then(|| value.trim().trim_matches('"'))
    })
}

/// The lines of the table that starts with `header`, trimmed.
fn table<'a>(manifest: &'a str, header: &str) -> impl Iterator<Item = &'a str> {
    manifest
        .lines()
        .map(str::trim)
        .skip_while(move |line| *line != header)
        .skip(1)
        .take_while(|line| !line.starts_with('['))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_inherits_lints_only_through_its_lints_table() {
        assert!(inherits_lints(
            "[package]\nname = \"a\"\n\n[lints]\nworkspace = true\n"
        ));
        assert!(!inherits_lints("[package]\nname = \"a\"\n"));
        assert!(!inherits_lints(
            "[lints]\n\n[dependencies.log]\nworkspace = true\n"
        ));
    }

    #[test]
    fn a_package_is_named_by_its_package_table() {
        assert_eq!(
            package_name("[lib]\nname = \"b\"\n[package]\nname = \"a\"\n"),
            Some("a")
        );
        assert_eq!(package_name("[lib]\nname = \"b\"\n"), None);
    }

    #[test]
    fn a_no_std_crate_says_so_in_code() {
        assert!(is_no_std("//! Words.\n#![no_std]\n"));
        assert!(!is_no_std("//! Not `#![no_std]`.\n"));
    }

    #[test]
    fn an_unused_patch_in_the_lockfile_is_found() {
        assert!(has_unused_patch(
            "version = 4\n\n[[patch.unused]]\nname = \"a\"\n"
        ));
        assert!(!has_unused_patch(
            "version = 4\n\n[[package]]\nname = \"a\"\n"
        ));
    }
}
