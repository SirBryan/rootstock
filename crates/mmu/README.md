# mmu

Reads ARM page tables, and keeps the x86 tables that stand for them.

**`walk`** goes from an ARM virtual address to the page behind it, with its size, rights and memory type, or to the
fault an ARM CPU would raise.

```rust
let regime = Regime::new(&registers)?;       // from TCR_EL1, TTBR0_EL1, TTBR1_EL1, MAIR_EL1 and SCTLR_EL1
let leaf = walk(&tables, &regime, address, user)?;
```

`Walker` does the same for many addresses in order, with one read each. It handles pages of 4, 16 and 64 KiB, blocks and contiguous runs. A set-up it can't serve, such as more than 47 bits
of address in the high half, is `Refused` when the registers are read, and not at the first access.
`Refused` prints as a sentence for the person who started that system.

**`Shadow`** is one vCPU's x86 page tables. They are filled page by page as code touches memory, and emptied as the ARM
system's `TLBI`s say. A `dsb` waits only for the vCPUs that hold what was dropped. The
[module's documentation](src/shadow.rs) gives the rules that keep a mapping from being used after it is gone.

**`tlbi`** says what a `TLBI` instruction drops, in the form that `Shadow` takes.

There is no entry to the hardware and no unsafe code: page tables, the TLB and other vCPUs are reached through the
traits `Tables` and `Hardware`, so the tests run in an ordinary process on any host.

## Where things are

- `src/regime.rs`: the registers that say how addresses are translated.
- `src/walk.rs`: the walk. `tests/walk.rs` compares it with a second one, written from the Arm manual's tables.
- `src/shadow.rs`: the x86 tables. `tests/race/` runs them on a simulated machine with store buffers, a TLB that fills
  by itself and late interrupts, below an ARM system that changes its mappings, and checks every access.
- `src/shadow/books.rs`: whether each of a vCPU's frames can be found again, for the tests.
- `src/shadow/watch.rs`: which of ARM's tables somebody has written, so that a `TLBI` for one vCPU compares no others.
- `src/shadow/places.rs`: which pieces of them the x86 tables of the kernel and of each set are made from, so that such a `TLBI`
  finds in one list that nothing was written. `cargo bench -p mmu --bench all --profile dist` times it, with tables like macOS's.
- `src/shadow/copies.rs`: what tables of a program's or the kernel's that are written again and again said last, so that they are compared with that and not entry by entry.
- `src/tlbi.rs`: the `TLBI` instructions. `tests/tlbi.rs` puts each together as the manual writes it.

`RACE_SEEDS` sets how many random runs `tests/race` makes, as more find more.
