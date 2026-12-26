# gic

The guest's interrupt controller: an ARM GICv3 in software, with its distributor, redistributors and each vCPU's CPU
interface.

It is pure logic. The monitor hands it every access of the guest to the controller's registers and every change of a
device's line, and it answers with the vCPUs that have to look (`Kicks`) and what a vCPU would take now (`Gic::signal`).
It has no LPIs, no ITS and no virtual interrupts.

Nothing in it is locked: an interrupt is one 64-bit word that changes by compare and exchange. The
[crate's documentation](src/lib.rs) says what the monitor has to do around it, and what was chosen where Arm's
specification leaves a choice.

## Where things are

- `src/lib.rs`: `Gic` and its calls. `src/state.rs`: the word of one interrupt.
- `src/registers.rs`: the distributor's and redistributors' registers. `src/interface.rs`: the CPU interface's.
- `src/model.rs`: a slow and simple controller, which the tests compare with.
- `src/races.rs`: several vCPUs at once, with their steps in random orders.
