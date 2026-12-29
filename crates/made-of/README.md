# made-of

A number for all that a crate is made of, for its build script: the sources of the crate and of every crate that it depends on, the
features and flags that cargo builds it with, and the compiler's version. The number changes as soon as any of it does.
Tests don't count, nor does a module of a feature that is off, if its `#[cfg(feature = "...")]` stands alone in the line before `mod name;`: the
compiler doesn't read those files.

The translation file goes by it: [`xlate`](../xlate) and [`image`](../image) have one each, and the file keeps what was made with the
same two. Nobody keeps a list of crates, as it comes from their `Cargo.toml`. What those can't tell stops the build.

Cargo runs the build script again when a file is newer than its last run. So don't let several trees that keep their files' times
build into one target directory: a file from another tree may be older, and the number then stays as it was.

- `src/lib.rs`: all of it, with an example of its use.
- Tests: `cargo nextest run -p made-of`. That the crates are those that cargo builds is held by `xlate`'s `tests/made_of.rs`.
