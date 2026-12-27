# xlate

The translator: ARM instructions go in, a [`Unit`](../unit) of x86-64 code comes out.

It takes the instructions that the entry reaches inside one page, in one pass, and gives each its x86 code. A unit is entered
and left with the registers in fixed places (the `Plan` of [`state`](../state)); inside, a loop or the whole unit may keep
others in the host's registers. ARM's flags stay in x86's from the instruction that sets them to
the one that reads them, and are saved only where something in between would overwrite them.

Three rules shape everything here; section 9 of [docs/interfaces.md](../../docs/interfaces.md) has the rest:

- At every host instruction that can fault, all ARM registers have their values from before the ARM instruction.
- An instruction that is not covered becomes a call that reports it. It is never guessed and never skipped.
- A unit depends on nothing beyond the bytes it was made from and its `Ctx`.

## Where things are

- `src/region.rs`: which instructions become one unit, which of them stand behind the rest as they were never seen to run, and which
  flags are still read.
- `src/switch.rs`: where a branch through a compiler's table goes, so that the cases of a `switch` are in the unit.
- `src/maps.rs`: which ARM registers the unit and each of its loops have in host registers, and when they come and go.
- `src/emit.rs`: what every emitter works with: registers, flags, the side table, the ways out.
- `src/integer.rs`, `src/branch.rs`, `src/memory.rs`, `src/atomics.rs`, `src/system.rs`, `src/fp.rs`, `src/vector.rs`: one
  kind of instruction each.
- `src/asm.rs`, `src/vop.rs`: x86's encodings.
- `src/soft.rs` and `src/soft/`: instructions done in Rust, where x86 code would be long or give another answer.
- `src/by_hand.rs`, `src/by_hand/`: loads, stores and atomics done in Rust, one call of the host each: for devices, and for pages that units must
  not reach.
- `src/translator.rs`: `Translator`, which is what [`runtime`](../runtime) uses.

## Tests

- `tests/chip.rs` runs every recorded instruction case and compares it with what a real ARM chip did, then again
  with every access done by hand. It names the few accepted differences, and holds how many cases are translated.
- `tests/blocks.rs` runs recorded blocks of instructions, undisturbed and disturbed, some of them told at random which ways their
  branches go.
- `tests/by_hand.rs` says what a device sees of an access done by hand, and what one that fails leaves behind.
- `tests/integer.rs` runs the instructions of `src/integer.rs` against a plain model of them, with every combination of
  registers that have a home, that have none, and that are the same one, and interrupts them at every host instruction.
- `tests/functions.rs` runs functions that a C compiler made against the same ones in Rust.
- `tests/maps.rs` runs random programs of loops, calls and switches against the same ones translated one instruction at a time,
  and interrupts them at every host instruction.
- `tests/found.rs` translates code that was found on a machine from each of its words, and runs it as `tests/frames.rs` runs its
  own. The code stays out of the repository, so both tests are for whoever has some.
- `src/fp/tests.rs` runs short random programs of floating point, scalar and on vectors, in every mode of FPCR, and
  compares them with `src/soft/`, which `src/soft/lanes/tests.rs` compares with an ARM chip.
- `tests/atomics.rs` runs several vCPUs on the same memory, and interrupts one at every host instruction.
- `tests/tags.rs` runs the recorded accesses with a tag in their base register, against the same without, and programs
  that meet tags as they go.
- `src/asm/tests.rs` has a disassembler read back what the assembler wrote. It needs GNU binutils, on Linux.

All but the last and `tests/by_hand.rs` run translated code, so they need an x86-64 host.
