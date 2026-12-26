//! Waiting for another vCPU, as the other monitor's `lock` asks for it. Nothing here tells which vCPUs the host runs, so
//! waiters spin.

/// What a vCPU leaves in a lock it holds: not 0, and nobody asks which one it is.
pub(crate) fn name() -> u32 {
    1
}

/// One turn of a loop that waits for a lock.
pub(crate) fn pause_for_holder(_: u32) {
    core::hint::spin_loop();
}
