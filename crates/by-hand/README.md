# by-hand

What a unit of translated code leaves to Rust, and [`xlate`](../xlate) together with it as [`runtime`](../runtime) asks for them:
`Translator`. The runtime comes here when a unit calls for it (`Stub::Op`, `Stub::Mem`), after a floating-point exception of the
host's CPU, and for an access that a unit must not do, as to a device. An arm64 host uses it too, for what its CPU lacks.

Nothing here has a say in what a unit is made of, and `xlate` doesn't know this crate: so a change here leaves the translation file
good.

## Where things are

- `src/soft.rs` and `src/soft/`: instructions done in Rust, where x86 code would be long or give another answer.
- `src/memory.rs`, `src/memory/`: loads, stores and atomics done in Rust, one call of the host each: for devices, and for pages that
  units must not reach.
- `src/translator.rs`: `Translator`.

## Tests

`cargo nextest run -p by-hand`

- `tests/memory.rs` says what a device sees of an access done by hand, and what one that fails leaves behind.
- `src/soft/lanes/tests.rs` compares `soft` with an ARM chip.
- [`xlate`](../xlate)'s `tests/chip.rs` runs every recorded instruction case with every access done by hand too.
