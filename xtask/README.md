# xtask

The repository's own commands, run as `cargo xtask COMMAND`:

| Command | What it does |
|---|---|
| `check` | What a commit has to pass: format, lints for every target, tests, documentation, manifests and the form of vector instructions, side by side |
| `frames` | Builds the monitor as users get it, and fails if a function takes more than 8 KiB of a stack, but for those that `src/frames.rs` names. `vm` does it too |
| `programs` | `make DIR` builds real programs for both CPUs, on an ARM host with Docker; `run DIR` compares what they do through [run-user](../crates/run-user) with a real ARM CPU, and `speed DIR` their times with this CPU's own code |
| `referee` | Runs the ARM programs of `bare` on an ARM Mac's own CPU and compares, or records with `--record` |
| `speed` | Runs small programs translated from ARM and as this CPU's own code, and compares them: [crates/speed](../crates/speed). Needs Linux on x86-64 |
| `vm` | Builds the monitor with its self-tests and runs them in virtual machines. Needs Linux on x86-64 with `/dev/kvm` |

`src/check.rs` lists the steps of `check`; each builds in a directory of its own under `target/`, so that none waits for
another. `src/manifests.rs` checks what Cargo lets a manifest, the lock file or a crate's directory get wrong,
`src/vectors.rs` that inline assembly has vector instructions with a VEX prefix only, and `src/vm.rs` that each test of `vm` says
whether it runs in QEMU too.

It has no dependencies, so that it starts fast.
