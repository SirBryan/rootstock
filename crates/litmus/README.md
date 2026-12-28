# litmus

Litmus tests: small ARM programs for two to four vCPUs that share memory, and which outcomes ARM's rules for the order
of memory forbid. They are data alone, so whatever can run ARM code on several vCPUs can run them.

A shape, such as "a store, then a load" on each of two vCPUs, says who does what and what may not come of it
([shapes.rs](src/shapes.rs)). For each part there is a list of ways to do it ([ways.rs](src/ways.rs)), one for every
instruction that keeps the order the shape needs: `dmb`, `dsb`, `stlr` with `ldar`, `ldapr`, the atomics and exclusives
with acquire and release, dependencies. Any way goes with any other, so a shape has up to some thousand variants. More
shapes are about single accesses: that nobody sees a part of one, wherever it lies inside 16 bytes, nor a part of any 8
bytes of a wider one, over the end of a page too, and that no store is lost beside an atomic.

What is forbidden is taken from the architecture. A run on a chip shows only that no rule here is too strict.

| Where they run | How |
|---|---|
| Translated, in one process | `cargo nextest run -p xlate --test litmus` on x86-64; `LITMUS_VARIANTS`, `LITMUS_FIRST` and `LITMUS_ROUNDS` say how many |
| Under the monitor, at both levels, inline and by hand | `cargo xtask vm`, the programs `order` of [`bare`](../bare); `BARE_EFFORT` says how much more than usual, `BARE_CPUS=8` runs each twice at once |
| On an ARM Mac's own CPU | `cargo xtask referee order` |

One shape is allowed, a store that a later load passes. It says whether the vCPUs meet closely enough: an x86 CPU does
it all the time.
