# Rootstock

The project's goal is not written down yet. This repository holds its Rust workspace and tooling.

```sh
git config filter.lockfile.clean scripts/clean-lockfile   # once in a clone
cargo xtask check                                         # format, lints, docs and every test
```

It needs [rustup](https://rustup.rs), which installs the toolchain `rust-toolchain.toml` names, and
[cargo-nextest](https://nexte.st). [AGENTS.md](AGENTS.md) has the rules for changing the code, and
[docs/plan.md](docs/plan.md) what is done and what is next.
