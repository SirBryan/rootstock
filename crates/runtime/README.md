# runtime

The loop around translated code. For an ARM address it finds the unit or has it made, links it, enters it, and does what
the code asks for when it comes back out: system calls, system registers, faults, interrupts, code that changed.

Whenever it asks for anything, the whole ARM state is exact and in `Vcpu`, wherever the registers were a moment before.
Two traits are what it needs from others:

| Trait | Who has it | What it is for |
|---|---|---|
| `Host` | [`monitor`](../monitor), [`run-user`](../run-user) | Entering code, reading code pages, and everything an ARM machine does: exceptions, faults, registers, waiting |
| `Translate` | [`xlate`](../xlate) | Making units, and doing rare instructions in Rust |

Where a host keeps a translation file (`cache::store::Kept`), the loop places a page's units from it when the page is
first met, and hands over what it has translated.

So the monitor and the test hosts run the same loop. Section 6 of [docs/interfaces.md](../../docs/interfaces.md) says
what each call may do and what holds while it is made.

## Where things are

- `src/lib.rs`: `Runtime`. `src/host.rs`: the traits and their types.
- `src/exchange.rs`: a compare-and-exchange for hosts, of 1 to 16 bytes.
- `src/registers.rs`: ARM registers between their place in memory and the host's registers.
- `src/tests.rs`: units written by hand and interrupted at every host instruction, among others.
