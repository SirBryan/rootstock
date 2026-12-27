# run-hv

Runs the ARM programs of [`bare`](../bare) on an ARM Mac's own CPU, under Apple's Hypervisor framework, and compares
what they write with the recordings, or records it. It has to be signed for the hypervisor, which `cargo xtask referee`
does:

```sh
cargo xtask referee [--record] [PROGRAM...]
```

A case of `bare` that is named runs as well, and its times are those of the chip without us: `cargo xtask referee begin`.

The framework gives memory, the interrupt controller and the timers. The serial port and PSCI are this program's own. A
register or instruction that the framework hands over instead of running it is answered as undefined.

It is an empty program on every other host.

## Where things are

- `src/machine.rs`: one run of one program. `src/hv.rs`: the framework's interface.
- `hypervisor.plist`: the entitlement that the program is signed with.
