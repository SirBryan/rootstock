# Rootstock

Rootstock is to run original, unmodified arm64 macOS on x86-64 PCs. It translates ARM code to x86-64
code inside a KVM virtual machine, using the CPU's own page tables, and leaves the devices to QEMU.

A second goal is to run arm64e code on plain arm64 machines too, whose CPUs lack what Apple's have.

**It is not released, and there is nothing to install.** What works today, all with the QEMU that has our accelerator, which is not in this repository:

- macOS 26.6.2 starts to its desktop on a Zen 4 with AMD's integrated graphics and on a 13th-generation Core with Intel's. On the Zen 4 it ran for 61 minutes in one piece with
  Finder, Safari, QuickTime, Notes, Preview, Settings, Calculator, TextEdit and Terminal, and was shut down from inside (26 December 2026).
- macOS 27.3 starts to its desktop on a Zen 4.
- arm64 Linux starts and passes its tests on both.

Known limits: under load programs wait noticeably for their turn. Programs for Intel Macs, which need Rosetta, don't run. Debuggers in the guest have no breakpoints. What macOS does when the host sleeps has not been tried. On an Intel CPU with the fault called Meltdown a program in the guest may be able to read macOS's kernel: the monitor's log says so if the CPU doesn't say that it is free of it.

[docs/plan.md](docs/plan.md) has the stages and what each must reach,
[docs/interfaces.md](docs/interfaces.md) how the parts meet, and [AGENTS.md](AGENTS.md) the rules for
changing the code. Each crate in [crates/](crates) has a README of its own.

```sh
git config filter.lockfile.clean scripts/clean-lockfile   # once in a clone
cargo xtask check                                         # format, lints, docs and every test
```

It needs [rustup](https://rustup.rs), which installs the toolchain `rust-toolchain.toml` names, and
[cargo-nextest](https://nexte.st).

## Which CPUs it was tested on

| CPU | What has run there |
|---|---|
| AMD Zen 4 | Every test, and macOS 26 and 27 |
| Intel Core, 13th generation | Every test, and macOS 26 |
| Intel Core Ultra 9 | Translated programs in a process, no virtual machine |
| AMD Zen 2 and Zen 3 | **Nothing.** The guest is promised that 8 bytes anywhere inside 16 aligned ones are read and written at once. AMD promises it for 8 aligned bytes only. The litmus test "8 bytes at once" (`cargo xtask vm bare`) and `WHOLE_MS=5000 cargo nextest run -p xlate --test whole` have to pass there before we call them supported |
| Any other | Nothing |

The host's time-stamp counter has to be steady: where Linux keeps time by something else, as on some laptops, the start is refused and says so.

## License

GPL-2.0-or-later OR LGPL-3.0-or-later, at your choice: see [LICENSE](LICENSE).

`spec/a64.tsv` and `crates/a64/src/names.rs` are made from Arm's machine-readable architecture, which
is BSD-3-Clause. Its notice, [spec/LICENSE-ARM](spec/LICENSE-ARM), goes with every copy, compiled
ones included.
