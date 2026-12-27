# disk

One read of a virtual machine's disk, taken apart by time: a small driver for virtio's disk on PCI, and what it measures. The
driver keeps to what macOS's does with this disk: one queue of 256, one interrupt by a message, each request in one
descriptor that points to a table of others, and the two indices by which the sides spare each other doorbells and
interrupts.

The same code runs in two machines without a system: on ARM as the case `disk` of [`bare`](../bare), under the monitor, and
on x86-64 as this crate's own program, the first one of an ordinary PC under KVM. Both in the same QEMU, so what differs is
the monitor's.

```sh
export ROOTSTOCK_QEMU=PROGRAM         # a qemu-system-aarch64 with the Rootstock accelerator
export ROOTSTOCK_QEMU_PC=PROGRAM      # a qemu-system-x86_64, if it is to stand beside
cargo xtask disk                      # the disk in the host's memory, below an empty qcow2 overlay
cargo xtask disk threads loop+uring cold     # several ways for QEMU to read, one after the other
```

A line has, in microseconds since the driver began to write the request, how long the store to the doorbell took (`doorbell`, by
itself), when QEMU had taken the request (`taken`), when it was done as the queue says (`done`), when the CPU had taken the
interrupt (`told`), each the middle of 1000 reads, and the `mean` of the last one. A CPU that looks at the queue asks for no
interrupt. One that is awake looks and gets the interrupt too. One that sleeps knows only the end. The disk's name is a
request for which QEMU reads nothing. What was read is compared.

| Way | |
|---|---|
| `threads`, `uring` | QEMU has a thread of a pool read, or io_uring |
| `loop` | the disk has a thread of its own in QEMU, not the main loop |
| `raw` | no overlay |
| `cold` | the host's memory loses the file every 2 ms, so that reads go to its disk |

- `src/virtio.rs`: the driver. `src/pci.rs`: finds the disk and sets it up. `src/measure.rs`: what is read, and the times.
- `src/pc.rs`: the x86-64 program, from a PC's first instruction on.
- What starts QEMU is `examples/disk.rs` in [`run-vm`](../run-vm).
