# speed

How fast translated code is beside this CPU's own: small programs, compiled from one Rust source for x86-64 and for
ARM, run both ways.

`cargo xtask speed` builds both and compares them. It needs Linux on x86-64.

| Command | What it says |
|---|---|
| `cargo xtask speed` | For each program the best time of either side, the share of native speed by time and by cycles, how many instructions the CPU does for each native one, and what translating cost |
| `cargo xtask speed NAME...` | The same for these programs |
| `cargo xtask speed --hot NAME` | Where the time of the translated program goes: ARM beside x86-64, with the share of the cycles at each ARM instruction. It needs `objdump` |

Cycles and instructions are the CPU's own counts of this process outside the kernel, by `perf_event_open`. On a machine
that does other work too, trust them more than the times.

## The programs

Each has the shape of some common kind of code. They have copies and random numbers of their own, so that no library made
for one CPU helps it.

| Program | What it is |
|---|---|
| `deep` | 32 calls deep and back |
| `hash` | A hash table |
| `interp` | An interpreter: a branch through a table for each instruction |
| `json` | A parser |
| `lz` | A compressor of bytes |
| `msort` | A merge sort with a comparison called through a pointer |
| `nbody` | Bodies that attract each other, in `f64` |
| `objc` | Methods found by name, and counts of references |
| `sha256` | SHA-256 in plain arithmetic: more values at once than x86-64 has registers |
| `simd` | Loops that a compiler makes vectors of |
| `sort` | A quicksort |
| `strmem` | Loops over text, byte by byte |
| `tree` | Recursion, over numbers and over a tree |

## Where things are

- `src/programs/`: a file for each; `src/room.rs`: what they have in place of a C library.
- `src/host.rs`: runs and compares; `src/count.rs`: the CPU's counters; `src/hot.rs`: where time goes.
- `src/arm.rs`: the ARM side's start and end.
