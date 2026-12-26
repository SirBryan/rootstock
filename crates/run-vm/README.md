# run-vm

A small virtual machine that starts the [monitor](../monitor), without QEMU: memory, vCPUs, a serial port and interrupt
lines. The monitor's tests run in it.

```rust
let mut machine = Machine::new(flat(&elf)?);
machine.cpus = 4;
let outcome = machine.run()?;       // how it ended, its log, and how long it took
```

Every run ends: the machine is stopped once `limit` has passed. It keeps to [`abi`](../abi) and offers nothing beyond
it, so what works here is what QEMU has to provide as well.

## Tests

They need Linux on x86-64 with `/dev/kvm`, and a monitor built with its self-tests, so `cargo xtask check` skips them:

```sh
cargo xtask vm                  # all of them
cargo xtask vm code_of_both     # those with this in their names
```

## Where things are

- `src/machine.rs`: the machine, its calls and its serial port. `src/kvm.rs`: KVM's interface.
- `src/image.rs`: `flat`, which makes the monitor's flat file from the linker's ELF file.
- `tests/machinery.rs`: the tests.
