# a64-tests

Holds an implementation of A64 instructions to what a real ARM chip did.

`answers/` holds what an Apple chip answered to instructions with chosen and random registers, flags and memory: about
41,900 cases of 1,480 encodings. Anything that implements the trait `Machine` can be compared with them, on any host:

```rust
let scores = compare(&mut machine, recording(Group::Integer), &Table::new(), |_name| true)?;
```

Each `Score` says how many cases of an encoding ended as on the chip, how many the machine calls undefined, and the
first that differs, in words. [`xlate`'s test](../xlate/tests/chip.rs) does this with the translator.

The instructions, registers and memory of all recordings are made up from Arm's table of encodings and a seed: no code of Apple's or anybody
else's ran for them, and the files hold what the CPU answered, some with the names of Arm's encodings, and nothing else.

Three more kinds of recording have a hash of each answer, and no more:

- **Forms** (`forms-*.bin`): every immediate and operation of each encoding that can be counted out, 1.63 million
  instructions in all, with a byte for each. For what is wrong for one shift or one bit pattern alone.
- **Blocks** (`blocks.bin`): 36,000 short random programs, for what goes wrong between instructions.
- **Halves** (`halves.bin`): 65,536 instructions that add products of half-precision numbers, FMLA, FMLAL, FMADD and their kin, with
  numbers whose sums lie halfway between two others or next to it, are denormal, too large, or cancel. `src/halves.rs` also has an exact
  model of them, which the recording vouches for; so an implementation can be held to any number of further cases.

`record show` tells what the chip did in one of them.

## Tools

| Command | What it does |
|---|---|
| `cargo run --release -p a64-tests --bin record NUMBERS [GROUP...]` | Records the answers again. Needs an ARM Mac |
| `cargo run --release -p a64-tests --bin record show NAME NUMBER` | Tells what the chip does with a form, such as `ADD_64_addsub_imm 7`, or in a block, such as `Memory 7` |
| `replay [EVERY [FIRST]]` | Holds the ARM CPU it runs on to all recordings: a guest's, under Linux or macOS. Its source says how to build it |
| `replay code EVERY FIRST PER_LINE FILE...` | Runs the code found in files, page by page with made-up registers, and writes hashes of what came out, to be compared between two machines: a guest's and a real one, or QEMU's translator |
| `cargo run --release -p a64-tests --bin against-llvm` | Compares the decoder with LLVM's on every word outside SVE and SME. Needs LLVM's headers and a C++ compiler |
| `cargo run --release -p a64-tests --bin arm-table DIRECTORY` | Makes `spec/a64.tsv` and `a64`'s names from Arm's machine-readable architecture |
| `cargo run --profile dist -p a64-tests --bin decode-speed [FILE]` | Measures the decoder |

Each tool's source begins with what it needs and what it checks.

A change to the cases makes the old recordings useless, and the reader refuses them. Record again in the same commit.

## Where things are

- `src/case.rs`, `src/values.rs`, `src/random.rs`: the cases, made from a seed and never stored.
- `src/answers.rs`: the recordings' form. `src/compare.rs`: the comparison.
- `src/forms.rs`, `src/block.rs`, `src/halves.rs`: the forms, the blocks and the sums of halves, with their recordings' forms.
- `src/places.rs`: whether a translated unit has its registers where its tables say, by its code alone.
- `src/chip.rs`: running a case on the CPU, on macOS and Linux. `src/found.rs`: running code that is there, from files. `src/table.rs`: the encodings in `spec/a64.tsv`.
