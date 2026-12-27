# aes

The AES engine of QEMU's `vmapple` board, as macOS uses it. macOS gives it over 3000 small commands while it starts, each with 40
accesses to its registers. An access that leaves the virtual machine takes microseconds, so the monitor is the engine itself,
and does the work with the CPU's own instructions.

The crate is pure logic but for the cipher: the monitor (`src/aes.rs` there) brings it every access, does what a command
leaves to do, and moves the interrupt's line. It knows only what macOS does, in cipher block chaining and up to 16 KiB at a
time: AES-256 by a key of the machine's, and AES-128 by a key that comes with the command. With anything else the engine becomes QEMU's until the next reset, which is first told
what it has to know to go on.

What the registers do was learnt from outside, by an ARM program that uses QEMU's engine: the case `engine` of
[`bare`](../bare). It runs on that board alone, as

```sh
BARE_BOARD=vmapple cargo build --release -p bare --target aarch64-unknown-none-softfloat
qemu-system-aarch64 -M vmapple,uuid=1 -accel rootstock,monitor=MONITOR,x-x0=26 -m 2G -smp 2 -bios STUB -serial stdio \
    -device loader,force-raw=on,file=target/aarch64-unknown-none-softfloat/release/bare,addr=0x100200000 ...
```

where STUB is a file of 64 KiB that begins with a jump to 0x1_0020_0000 with `x0` as it is, and `...` the two flash drives that the board
wants. 26 is the case's place behind the programs. With 16 + N in the upper half of `x0` it says
everything that the engine answers, and then does the N-th thing that is not known here. So a change of this crate, or of QEMU's engine, is
checked by comparing what the case says under a monitor that has the engine and one that leaves it to QEMU.

- `src/lib.rs`: the registers and the queue of commands. `src/cipher.rs`: the cipher. `src/tests.rs`: what macOS does, and what it doesn't.
- `cargo xtask vm engine` runs the case in `run-vm`, with the engine and keys of its own.
