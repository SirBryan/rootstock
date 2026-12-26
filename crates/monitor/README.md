# monitor

The one program in the virtual machine that an ARM system runs in. It runs in ring 0, holds the translator and the x86
page tables, enters translated code, and answers what that code cannot do for itself. QEMU, or
[`run-vm`](../run-vm) in tests, starts it and provides the devices.

ARM programs (EL0) run in ring 3 and the ARM kernel (EL1) in ring 0, beside the monitor. The monitor keeps to one slot
of 512 GiB of addresses, at a place chosen anew at each start.

## Building and testing

```sh
cargo build --profile dist -p monitor --target x86_64-unknown-none
cargo xtask vm      # builds it with its self-tests and runs them in virtual machines
```

`cargo xtask vm` needs Linux on x86-64 with `/dev/kvm`. What `cargo build` makes is an ELF file; `run_vm::flat` turns it
into the flat file a VMM loads.

The self-tests are in the monitor itself, behind the feature `selftest`: [`run-vm`'s tests](../run-vm/tests/machinery.rs)
start it with a test's number and read its log. Built for any other target the crate is an empty program, so that the
checks of the workspace run on every host.

## Where things are

The [crate's documentation](src/main.rs) lists the modules. Start with `start.rs` (from the first instruction to every
vCPU on its own page tables), `way.rs` (into translated code and out of it), `host.rs` (what the runtime asks for),
`system.rs` (what an ARM kernel sees of its CPU, by [`el1`](../el1) and [`gic`](../gic)) and
`tables.rs` (the x86 page tables that ARM code runs on, filled by [`mmu`](../mmu)).

When the monitor finds its own state wrong it writes why to the log, tells the VMM, and stops the machine.
