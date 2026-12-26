# state

The guest's CPU as translated code sees it.

- `Vcpu`: its registers in memory, in three parts. A program's code can write the first, read the second, and has no
  address for the third.
- `Plan`: which x86 register holds which ARM register while code runs. Eleven of the 32 general registers have one, and
  13 of the 32 vector registers, or 29 where the CPU has AVX-512. The others stay in memory.
- `Flags`, `to_arm`, `to_eflags`: the forms ARM's NZCV takes, as x86's flags after a comparison are not ARM's.
- `Features`: what a host's CPU has beyond the least that is asked.

The offsets and the plan are built into every unit, so a change here changes all translated code. Section 3 of
[docs/interfaces.md](../../docs/interfaces.md) gives the reasons for the layout.
