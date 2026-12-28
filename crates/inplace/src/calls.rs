//! A system call without the exception that `SVC` raises, for a host that is in the program's own process.

use a64::{BranchOp, Mask};

use crate::asm;
use crate::stub::{At, Builder, Stub, save};

/// In place of `SVC`: goes to the address at [`save::CALL`], with the address where the stub goes on in the first of
/// the two registers it borrowed. Whoever is there does the call, and comes back with both borrowed.
///
/// The CPU is never seen between the two states that the guest may see: up to the branch the call isn't begun, and
/// where it goes on it is done.
#[must_use]
pub fn call() -> Stub {
    let mut b = Builder::new(Mask::default(), 2, 0);
    let (back, to) = (b.x(0), b.x(1));
    b.push(At::Before, asm::x_at(true, to, back, save::CALL as u32));
    b.push(At::Before, asm::adr(back, 2));
    b.push(At::Before, asm::branch_register(BranchOp::Br, to));
    b.go(1);
    b.done()
}
