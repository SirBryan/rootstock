//! What Cargo itself lets a manifest or the lockfile get wrong.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

/// Whether the workspace has a library: Cargo fails a doctest run that finds none.
pub(crate) fn has_library(root: &Path) -> bool {
    fs::read_dir(root.join("crates")).is_ok_and(|crates| {
        crates
            .flatten()
            .any(|entry| entry.path().join("src/lib.rs").is_file())
    })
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
    let mut packages = vec![root.join("xtask")];
    let crates = root.join("crates");
    if crates.is_dir() {
        for entry in fs::read_dir(crates)? {
            packages.push(entry?.path());
        }
    }
    for package in packages {
        let manifest = package.join("Cargo.toml");
        if manifest.is_file() && !inherits_lints(&fs::read_to_string(&manifest)?) {
            let shown = manifest.strip_prefix(root).unwrap_or(&manifest).display();
            problems.push(format!("{shown}: add `[lints]` with `workspace = true`"));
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
    manifest
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "[lints]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .any(|line| line.split_whitespace().eq(["workspace", "=", "true"]))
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
    fn an_unused_patch_in_the_lockfile_is_found() {
        assert!(has_unused_patch(
            "version = 4\n\n[[patch.unused]]\nname = \"a\"\n"
        ));
        assert!(!has_unused_patch(
            "version = 4\n\n[[package]]\nname = \"a\"\n"
        ));
    }
}
