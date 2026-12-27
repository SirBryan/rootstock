# el1

What an ARM CPU does between programs and a kernel: system registers, exceptions into EL1 and the return from them,
interrupts, the two timers, and PSCI.

It is pure logic. The monitor passes in the vCPU, the time and the interrupt controller, and carries out what comes back:
an address to go on at, or an `Effect`. All state is in `state::Vcpu`, so translated code that uses a register by itself
and this crate always agree.

What the guest's CPU has and has not is said in one place, with what each claim asks of the translator and the monitor:
[src/identity.rs](src/identity.rs). A register that is not in the table is refused by its name, never read as zero.

## Where things are

- `src/lib.rs`: what the monitor does around the crate, and what is not done.
- `src/registers.rs`: the table of system registers, `read` and `write`. `src/place.rs`: where the vCPU keeps them.
- `src/exception.rs`: exceptions with their syndromes, `ERET`, `AT`'s answer, the reset.
- `src/access.rs`: what an access to memory may end in, as [`mmu`](../mmu) finds out.
- `src/interrupt.rs`: whether an interrupt is taken now. `src/timer.rs`: the timers and the counter.
- `src/psci.rs`: the calls by `hvc`.
