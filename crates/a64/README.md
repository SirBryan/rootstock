# a64

Decodes A64, the instruction set of 64-bit ARM. A 32-bit word goes in, a typed `Inst` comes out.

```rust
use a64::{Inst, Reg, decode};

let add = decode(0x910043e0);
assert_eq!(add, Inst::AddSubImm { sf: true, sub: false, s: false, rd: Reg(0), rn: Reg::SP, imm: 16 });
assert_eq!(add.to_string(), "add x0, sp, #16");
```

An `Inst` also answers what a translator has to know about it:

| Method | Answer |
|---|---|
| `uses`, `defs` | The registers and flags it reads and writes |
| `access` | The memory it reads or writes, and how |
| `flow` | Where control goes next |
| `need` | The architecture extension it belongs to |

A word decodes whether or not a CPU has its extension; whoever runs the code compares `need` with the guest's
identity registers. SVE and SME are left out, as the guest is not offered them.

## Where things are

- `src/inst.rs`: the instructions. `src/decode.rs` and `src/decode/`: words to instructions.
- `src/facts.rs`: the answers in the table. `src/display.rs`: an instruction as text.
- `src/names.rs`: the names of system registers and operations. It is generated, so change
  [`arm-table`](../a64-tests/src/bin/arm-table.rs) and not this file.

## Tests

The tests are in [`a64-tests`](../a64-tests): every encoding against Arm's own table, all words against LLVM's
disassembler, and `uses`, `defs` and `access` against a real chip.

`names.rs` is made from Arm's machine-readable architecture, which is BSD-3-Clause. Its notice,
[`spec/LICENSE-ARM`](../../spec/LICENSE-ARM), goes with every copy, compiled ones included.
