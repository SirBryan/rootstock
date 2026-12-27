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

Whether a vCPU can ever run code that an ARM CPU could not run there any more is asked by [`orders`](src/orders.rs): the
real runtime, code cache, regions and spaces, with a small guest, one step at a time in an order that the test decides.
It is part of the crate's tests and runs on any host; its documentation says how long to run it for which change, and what
it can't show.

To see where the time goes, `cargo xtask vm --counts --no-capture linux_runs` starts Linux on a monitor with the
feature `counts`. It names everything that translated code is left for, how often that was and how long it took. A
program can ask for the same between two of its own instructions: see [`counts.rs`](src/counts.rs). Lines with
`counts: late:` tell what halted vCPUs saw over a millisecond late, and for how much of that the host had no CPU: see
[`late.rs`](src/late.rs). Lines with `counts: exits:` tell what the monitor leaves the machine for by itself, how
often and how long: see [`exits.rs`](src/exits.rs). `cargo xtask budget LOG` makes of the log a table of the shares of
the time awake, and says what of it is counting. Two turns of the same differ by up to 2 points in the monitor's
share, and by up to 5 on 4 vCPUs, on a machine with other work: a smaller difference between two monitors takes
several turns of both, side by side.

## Where things are

The [crate's documentation](src/main.rs) lists the modules. Start with `start.rs` (from the first instruction to every
vCPU on its own page tables), `way.rs` (into translated code and out of it), `host.rs` (what the runtime asks for),
`system.rs` (what an ARM kernel sees of its CPU, by [`el1`](../el1) and [`gic`](../gic)) and
`tables.rs` (the x86 page tables that ARM code runs on, filled by [`mmu`](../mmu)). `spaces.rs` and `regions.rs` say whose
code a program may run. `store.rs` is the translation file, if the VMM keeps one.

When the monitor finds its own state wrong it writes why to the log, tells the VMM, and stops the machine.
