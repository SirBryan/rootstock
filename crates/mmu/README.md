# mmu

Reads ARM page tables, and keeps the x86 tables that stand for them.

**`walk`** goes from an ARM virtual address to the page behind it, with its size, rights and memory type, or to the
fault an ARM CPU would raise.

```rust
let regime = Regime::new(&registers)?;       // from TCR_EL1, TTBR0_EL1, TTBR1_EL1, MAIR_EL1 and SCTLR_EL1
let leaf = walk(&tables, &regime, address, user)?;
```

It handles pages of 4 KiB and of 16 KiB, blocks and contiguous runs. A set-up it can't serve, such as more than 47 bits
of address, is `Refused` when the registers are read, and not at the first access.

**`Shadow`** is one vCPU's x86 page tables. They are filled page by page as code touches memory, and emptied as the ARM
system's `TLBI`s say. A `dsb` waits only for the vCPUs that hold what was dropped. The
[module's documentation](src/shadow.rs) gives the six rules that keep a mapping from being used after it is gone.

There is no entry to the hardware and no unsafe code: page tables, the TLB and other vCPUs are reached through the
traits `Tables` and `Hardware`, so the tests run in an ordinary process on any host.

## Where things are

- `src/regime.rs`: the registers that say how addresses are translated.
- `src/walk.rs`: the walk. `tests/walk.rs` compares it with a second one, written from the Arm manual's tables.
- `src/shadow.rs`: the x86 tables. `tests/race/` runs them on a simulated machine with store buffers, a TLB that fills
  by itself and late interrupts, below an ARM system that changes its mappings, and checks every access.

`RACE_SEEDS` sets how many random runs `tests/race` makes, as more find more.
