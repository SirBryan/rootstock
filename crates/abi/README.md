# abi

What the monitor shares with the program that starts its virtual machine, which is QEMU or [`run-vm`](../run-vm): the
layout of guest-physical memory, the state each vCPU starts in, `Boot` (what the monitor is told at the start), `Shared`
(what both sides change while the machine runs) and the calls from the monitor to the outside.

The same is written twice, in Rust in `src/lib.rs` and in C in `include/monitor_abi.h`. Both check every offset when
they are compiled, and `tests/header.rs` holds the numbers of the two together. So a change goes into both, and
`VERSION` goes up if the other side can notice it.

The crate has no code to speak of and no dependencies. Its [documentation](src/lib.rs) is the reference.
