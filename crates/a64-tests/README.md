# a64-tests

Holds an implementation of A64 instructions to what a real ARM chip did.

`answers/` holds what an Apple chip answered to instructions with chosen and random registers, flags and memory: about
41,900 cases of 1,480 encodings. Anything that implements the trait `Machine` can be compared with them, on any host:

```rust
let scores = compare(&mut machine, recording(Group::Integer), &Table::new(), |_name| true)?;
```

Each `Score` says how many cases of an encoding ended as on the chip, how many the machine calls undefined, and the
first that differs, in words. [`xlate`'s test](../xlate/tests/chip.rs) does this with the translator.

## Tools

| Command | What it does |
|---|---|
| `cargo run --release -p a64-tests --bin record NUMBERS [GROUP...]` | Records the answers again. Needs an ARM Mac |
| `cargo run --release -p a64-tests --bin against-llvm` | Compares the decoder with LLVM's on every word outside SVE and SME. Needs LLVM's headers and a C++ compiler |
| `cargo run --release -p a64-tests --bin arm-table DIRECTORY` | Makes `spec/a64.tsv` and `a64`'s names from Arm's machine-readable architecture |
| `cargo run --profile dist -p a64-tests --bin decode-speed [FILE]` | Measures the decoder |

Each tool's source begins with what it needs and what it checks.

A change to the cases makes the old recordings useless, and the reader refuses them. Record again in the same commit.

## Where things are

- `src/case.rs`, `src/values.rs`, `src/random.rs`: the cases, made from a seed and never stored.
- `src/answers.rs`: the recordings' form. `src/compare.rs`: the comparison.
- `src/chip.rs`: running a case on the chip. `src/table.rs`: the encodings in `spec/a64.tsv`.
