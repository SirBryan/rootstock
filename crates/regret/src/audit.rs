//! Looks for bounds that nobody counts, in the sources of the crates that have any.
//!
//! A constant is taken for a bound if a list or a table is as long as it, by how it is used: see [`is_length`]. Code for tests, and what
//! is there only to look at the rest, has none that matter.
extern crate std;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::string::{String, ToString};
use std::vec::Vec;
use std::{format, println};

use crate::CONSTANTS;

const CRATES: [&str; 5] = ["cache", "image", "mmu", "monitor", "runtime"];

/// Files that only look at the rest, by how their paths begin.
const LOOK: [&str; 12] = [
    "cache/checks",
    "cache/model",
    "cache/orders",
    "cache/tests",
    "monitor/checks",
    "monitor/counts",
    "monitor/orders",
    "monitor/quiet",
    "monitor/said",
    "monitor/samples",
    "monitor/selftest",
    "monitor/timeline",
];

/// Bounds that throw something away and don't say so yet.
const NOT_YET: &[&str] = &[
    // What is put off is counted by the cache's own tally.
    "cache/lib.rs PLACES",
    "cache/lib.rs MOST",
    "cache/lib.rs MOST",
    // The cache's tally has the units of such a page with those that made room for notes.
    "cache/lib.rs MOST_STARTS",
    "cache/runs.rs LOG",
    "cache/runs.rs MANY",
    // Without its table's word a run is walked to, page by page, and the asks count those.
    "cache/runs.rs TABLES",
    // What was late before is waited for once more.
    "cache/store/fetch.rs LATE",
    "cache/store/kept.rs FOR_A_WORD",
    "cache/store/kept.rs OUTDATED",
    "cache/store/kept.rs REFUSED",
    // A page that has no place there, or that is written by more mappings, takes a look at all tables to be watched again.
    "mmu/shadow/watch.rs LET_GO",
    "mmu/shadow/watch.rs MAPS",
    "mmu/shadow/watch.rs OPEN",
    "mmu/shadow/watch.rs WANTED",
    // The same for all words of tables under registers that weren't seen for so long.
    "monitor/codes.rs MOST",
    // Of hot code: whoever wants the ways of a page that went asks it again, and what is met often is met again.
    "monitor/better.rs WAITING",
    "monitor/follow.rs MOST",
    "monitor/hot.rs PAGES",
    "monitor/hot.rs ROOM",
    "monitor/spaces.rs MOST",
];

/// Constants that something is as long as, but nothing is thrown away for want of more, with the reason.
const OTHERS: &[(&str, &[&str])] = &[
    (
        "The size of something, or a number that stands for something",
        &[
            "cache/chunks.rs EACH",
            "image/image.rs RELOC",
            "cache/lib.rs GATES",
            "cache/lib.rs LEN",
            "cache/lines.rs LINE",
            "cache/lines.rs LINES",
            "cache/pages/record.rs ASLEEP",
            "cache/placed.rs EACH",
            "cache/queue.rs BLOCK",
            "cache/queue.rs EACH",
            "cache/regions.rs WORDS",
            "image/sha256.rs BLOCK",
            "image/sha256.rs UNKNOWN",
            "image/side.rs LEN",
            "image/side.rs WIDE",
            "image/side.rs WIDE",
            "image/side/forms.rs COUNT",
            "image/source.rs DIGEST",
            "image/source.rs FEW",
            "image/trail.rs ALL",
            "cache/stops.rs MOST",
            "cache/store.rs ALIGN",
            "cache/store.rs FIXED",
            "cache/store.rs HEADER",
            "cache/store.rs IDENTITY",
            "cache/store.rs INDEX_ROW",
            "cache/store.rs LONGEST",
            "image/join.rs WORDS",
            "cache/store/kept.rs NEW",
            "cache/store/ring.rs HEAD",
            "cache/store/sums.rs BLOCK",
            "cache/store/table.rs LINE",
            "cache/store/table.rs WORDS",
            "cache/x86.rs CODE",
            "cache/x86.rs EACH",
            "cache/x86.rs EXIT_LEN",
            "cache/x86.rs FRONT_GATE_LEN",
            "cache/x86.rs GATE_LEN",
            "cache/x86.rs LEN",
            "cache/x86.rs REGION_FRONT",
            "cache/x86.rs SHUT_LEN",
            "mmu/shadow.rs LARGE_BITS",
            "mmu/shadow.rs PAGES",
            "mmu/shadow.rs WORDS",
            "mmu/shadow/origins.rs ENTRIES",
            "mmu/shadow/origins.rs QUARTERS",
            "mmu/shadow/watch.rs BITS",
            "mmu/shadow/watch.rs PAGES",
            "mmu/walk.rs LEVELS",
            "mmu/walk.rs TOGETHER",
            "monitor/calls.rs USUAL",
            "monitor/code.rs MEM",
            "monitor/code.rs OP",
            "monitor/code.rs SHUT",
            "monitor/code.rs STUB",
            "monitor/frames.rs FRAME",
            "monitor/apart.rs NOWHERE",
            "monitor/host.rs PAGE",
            "monitor/hot.rs FATES",
            "monitor/idle.rs WORDS",
            "monitor/joined.rs TABLES",
            "monitor/layout.rs LARGE",
            "monitor/layout.rs PAGE",
            "monitor/path.rs PAGE",
            "monitor/path.rs PAGE_WORDS",
            "monitor/start.rs STACK_SIZE",
            "monitor/walk.rs ALL",
            "monitor/walk.rs PAGE_WORDS",
            "monitor/way.rs ALWAYS",
            "monitor/way.rs LOOK_UP_LEN",
            "monitor/way.rs SHUT_LEN",
            "runtime/host.rs PAGE_WORDS",
        ],
    ),
    (
        "So much is done in one go, or so often is it tried",
        &[
            "cache/lib.rs COMPARED_AT_ONCE",
            "cache/lib.rs LOOKED_AT",
            "cache/lib.rs TIRED",
            "cache/lock.rs LEFT",
            "cache/pages/starts.rs OTHERS",
            "cache/runs.rs FEW",
            "cache/runs.rs LOOKED_AT",
            "cache/runs.rs PIECE",
            "cache/runs.rs TOGETHER",
            "image/side.rs MOST",
            "image/side.rs MOST",
            "cache/store.rs MOST",
            "cache/store.rs MOST_ROWS",
            "image/join.rs MOST",
            "cache/store/ring.rs HEADS",
            "cache/store/table.rs STEP",
            "cache/store/table.rs TOGETHER",
            "monitor/store.rs LONGEST",
            "cache/store/table.rs TRIES",
            "cache/store/kept.rs TABLE",
            "cache/store/kept.rs BYTES",
            "cache/store/kept.rs UNITS",
            "mmu/shadow.rs LOOKS",
            "mmu/shadow.rs MANY",
            "mmu/shadow/origins.rs PARTS",
            "mmu/shadow/places.rs MOST_UPPER",
            "mmu/shadow/watch.rs IN_PASS",
            "mmu/shadow/watch.rs MOST",
            "monitor/better.rs TIMES",
            "monitor/budget.rs SAVED",
            "monitor/codes.rs NAMED",
            "monitor/copies.rs LONG",
            "monitor/copies.rs SHORT",
            "monitor/copies.rs TURN",
            "monitor/follow.rs AT_HAND",
            "monitor/follow.rs DOORS",
            "monitor/host.rs TRIES",
            "monitor/hot.rs MOST",
            "monitor/lock.rs MOST",
            "monitor/noted.rs FIRST",
            "monitor/noted.rs MOST",
            "monitor/path.rs JOINED",
            "monitor/path.rs LONGEST",
            "monitor/path.rs TIMES",
            "monitor/patience.rs TURNS",
            "monitor/percpu.rs CALLERS",
            "monitor/system.rs MOST",
            "monitor/tables.rs SLICE",
            "monitor/waits.rs TRIES",
            "monitor/walk.rs DEEPEST",
            "monitor/walk.rs GOES",
            "monitor/walk.rs LONGEST",
            "monitor/walk.rs PAGES",
        ],
    ),
    (
        "How things are spread over places that hold any number, or a number of them alone",
        &[
            "cache/frames.rs PLACES",
            "image/maps.rs RUN",
            "cache/pages/index.rs WORDS",
            "cache/parts.rs PAGES",
            "cache/parts.rs PLACES",
            "cache/store.rs USED",
            "cache/store/table.rs LINES",
            "mmu/shadow.rs GROUPS",
            "mmu/shadow.rs PIECES",
        ],
    ),
    (
        "The kinds of block of the monitor's heap, and its slots in the address space",
        &[
            "monitor/code.rs RANGE_MAX",
            "monitor/frames.rs ORDERS",
            "monitor/layout.rs SLOTS",
            "monitor/sizes.rs CLASSES",
            "monitor/sizes.rs MOST",
            "monitor/slabs.rs LARGE",
        ],
    ),
    (
        "A branch keeps the guesses that it has, and goes by the lookup for every other address. The cache's tally says how many have all",
        &["cache/guesses.rs BLOCKS"],
    ),
    (
        "The machine does not start with more",
        &["monitor/store.rs STORE_MAX"],
    ),
    (
        "Whoever makes a region ends it there, and goes on from it by a jump",
        &["image/lib.rs REGION_PAGES"],
    ),
    (
        "A table that is longer is read each time, and the guest is told that there are none",
        &["cache/runs.rs PARTS_OF_TABLE"],
    ),
    (
        "Of the feature `checks` alone, which counts what it can't tell for want of it",
        &["cache/runs.rs MOST"],
    ),
    (
        "After so many TLBIs a table counts as settled",
        &["monitor/tables.rs SETTLED"],
    ),
];

/// Whether a list or a table is as long as a constant, by what stands in front of its name and behind it.
fn is_length(before: &str, after: &str) -> bool {
    // `Self::MOST` is `MOST`.
    let is_path = |c: char| c.is_alphanumeric() || c == '_' || c == ':';
    let path = before.trim_end_matches(is_path);
    let before = if before.ends_with("::") { path } else { before };
    let (words, is_end) = (before.trim_end(), |end: &str| before.ends_with(end));
    let is_array = words.ends_with(';') && {
        let end = after.find([']', ';', '{', ')']);
        end.is_some_and(|end| after[end..].starts_with(']'))
    };
    let is_compared = [" >= ", " > ", " == ", " < ", " <= "].iter().any(|than| {
        let what = before.strip_suffix(than);
        let what = what.map(|what| what.trim_end_matches(" as u64").trim_end_matches("()"));
        what.is_some_and(|what| {
            ["len", "count", "size", "bytes"]
                .iter()
                .any(|word| what.ends_with(word))
        })
    });
    // `Shape { log: LOG, .. }`
    let is_given = before.strip_suffix(": ").is_some_and(|name| {
        let name = &name[name.trim_end_matches(is_path).len()..];
        !name.is_empty() && !name.contains(':')
    }) && after.starts_with(',');
    let calls = [
        "% ",
        "% (",
        "0..",
        "new(",
        "with_capacity(",
        ".min(",
        ".take(",
    ];
    is_array
        || is_compared
        || is_given
        || calls.iter().any(|call| is_end(call))
        || [".min(", ".ilog2("]
            .iter()
            .any(|call| after.starts_with(call))
}

/// The places in `text` where a word stands by itself.
fn uses<'a>(text: &'a str, word: &str) -> Vec<(&'a str, &'a str)> {
    let is_part = |c: char| c.is_alphanumeric() || c == '_';
    let all = text
        .match_indices(word)
        .map(|(at, _)| (&text[..at], &text[at + word.len()..]));
    all.filter(|(before, after)| !before.ends_with(is_part) && !after.starts_with(is_part))
        .collect()
}

/// The constants that something is as long as, by file and name, and how many of that name.
fn found(sources: &BTreeMap<String, String>) -> BTreeMap<String, usize> {
    let mut all = BTreeMap::new();
    for (file, text) in sources {
        for (before, rest) in uses(text, "const") {
            let Some((name, rest)) = rest.trim_start().split_once(": ") else {
                continue;
            };
            let is_name = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
            let number = ["usize = ", "u8 = ", "u16 = ", "u32 = ", "u64 = "];
            let value = number.iter().find_map(|kind| rest.strip_prefix(kind));
            let value = value.and_then(|value| value.split(';').next());
            let is_none = |value: &str| value.ends_with("MAX") || value == "0";
            if !name.chars().all(is_name) || value.is_none_or(is_none) {
                continue;
            }
            let line = before.lines().next_back().unwrap_or_default();
            let krate = file.split('/').next().unwrap_or_default();
            // Only what is not private is used in other files.
            let places = sources.iter().filter(|(other, _)| {
                *other == file || line.contains("pub") && other.starts_with(&format!("{krate}/"))
            });
            let mut places = places.flat_map(|(_, text)| uses(text, name));
            if places.any(|(before, after)| is_length(before, after)) {
                *all.entry(format!("{file} {name}")).or_default() += 1;
            }
        }
    }
    all
}

/// The code of a crate without its tests, by file.
fn read(krate: &str, from: &Path, to: &mut BTreeMap<String, String>) {
    for file in fs::read_dir(from).unwrap() {
        let path = file.unwrap().path();
        if path.is_dir() {
            read(krate, &path, to);
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let code = text
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .unwrap_or_default();
        let shown = path.to_string_lossy().replace('\\', "/");
        let shown = shown.rsplit_once(&format!("/{krate}/src/")).unwrap().1;
        let shown = format!("{krate}/{shown}");
        if !LOOK.iter().any(|look| shown.starts_with(look)) && !shown.contains("/tests") {
            to.insert(shown, code.to_string());
        }
    }
}

/// A new one belongs in `bounds!`, or in [`OTHERS`] with a reason. One that is gone is taken off.
#[test]
fn every_bound_says_what_it_throws_away() {
    let mut sources = BTreeMap::new();
    for krate in CRATES {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(krate);
        read(krate, &from.join("src"), &mut sources);
    }
    let mut left = found(&sources);
    let others = OTHERS.iter().flat_map(|(_, names)| *names);
    let mut gone = Vec::new();
    for name in CONSTANTS
        .iter()
        .copied()
        .flatten()
        .chain(NOT_YET)
        .chain(others)
    {
        match left.get_mut(*name) {
            Some(times) if *times > 0 => *times -= 1,
            _ => gone.push(name),
        }
    }
    left.retain(|_, times| *times > 0);
    left.keys().for_each(|name| println!("in no list: {name}"));
    gone.iter()
        .for_each(|name| println!("no such bound: {name}"));
    assert!(left.is_empty() && gone.is_empty());
}

#[test]
fn a_bound_is_known_by_how_it_is_used() {
    let text = "
        const RING: usize = 8;
        const PLACES: usize = 1 << 4;
        const MOST: usize = 5;
        const LOG: usize = 6;
        const SHIFT: u32 = 3;
        const NONE: u32 = u32::MAX;
        struct A { ring: [u8; RING] }
        fn a() { self.places[hash % PLACES]; if all.len() >= Self::MOST {} Shape { log: LOG, none: NONE, }; 1 << SHIFT; }";
    let sources = [("cache/a.rs".to_string(), text.to_string())].into();
    let names: Vec<String> = found(&sources).into_keys().collect();
    assert_eq!(
        names,
        ["LOG", "MOST", "PLACES", "RING"].map(|name| format!("cache/a.rs {name}"))
    );
}
