//! Timers.

use crate::sys::{self, done};

pub(super) fn timer(times: u64, _: *const u8) {
    const REAL: u64 = 0;
    const SIGALRM: u64 = 14;
    /// Before the kernel's own next one, so that the CPU's timer is set to it; and too late to come.
    const MICROSECONDS: u64 = 900;
    // How often it comes again, and when it first comes, each in seconds and microseconds.
    let [set, none] = [[0, 0, 0, MICROSECONDS], [0; 4]];
    // One comes after all when the CPU went to somebody else in between, and it would end the process.
    sys::on_signal(SIGALRM, late);
    for _ in 0..times {
        for new in [&set, &none] {
            // SAFETY: it reads the four numbers.
            unsafe { done(sys::SETITIMER, [REAL, new.as_ptr() as u64, 0, 0, 0, 0]) };
        }
    }
}

extern "C" fn late(_: i32) {}

/// The time beyond the 50 us is what it takes to set the timer, to have nothing to do, and to be back.
pub(super) fn sleep(times: u64, _: *const u8) {
    const SET_TIMER_SLACK: u64 = 29;
    let time = [0_u64, 50_000];
    // Else the kernel lets it come 50 us late.
    // SAFETY: it touches no memory.
    unsafe { done(sys::PRCTL, [SET_TIMER_SLACK, 1, 0, 0, 0, 0]) };
    for _ in 0..times {
        // SAFETY: it reads the two numbers.
        unsafe { done(sys::NANOSLEEP, [time.as_ptr() as u64, 0, 0, 0, 0, 0]) };
    }
}
