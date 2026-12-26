//! Calls, signals and processes.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::sys::{self, done};

pub(super) fn getpid(times: u64, _: *const u8) {
    for _ in 0..times {
        // SAFETY: it touches no memory.
        unsafe { done(sys::GETPID, [0; 6]) };
    }
}

static HANDLED: AtomicU64 = AtomicU64::new(0);

extern "C" fn handler(_: i32) {
    HANDLED.fetch_add(1, Relaxed);
}

pub(super) fn signal(times: u64, _: *const u8) {
    const SIGUSR1: u64 = 10;
    sys::on_signal(SIGUSR1, handler);
    // SAFETY: it touches no memory.
    let process = unsafe { done(sys::GETPID, [0; 6]) };
    // SAFETY: as above.
    let thread = unsafe { done(sys::GETTID, [0; 6]) };
    for _ in 0..times {
        // SAFETY: the handler only counts.
        unsafe { done(sys::TGKILL, [process, thread, SIGUSR1, 0, 0, 0]) };
    }
    if HANDLED.load(Relaxed) != times {
        sys::exit(7);
    }
}

pub(super) fn fork(times: u64, _: *const u8) {
    for _ in 0..times {
        match sys::fork() {
            0 => sys::exit(0),
            child => sys::wait(child),
        };
    }
}

pub(super) fn exec(times: u64, path: *const u8) {
    let arguments = [path, c"nothing".as_ptr().cast(), core::ptr::null()];
    let environment: [*const u8; 1] = [core::ptr::null()];
    for _ in 0..times {
        let child = sys::fork();
        if child == 0 {
            let arguments = (&raw const arguments) as u64;
            // SAFETY: it reads the arguments, and comes back only if it fails.
            unsafe {
                done(
                    sys::EXECVE,
                    [
                        path as u64,
                        arguments,
                        (&raw const environment) as u64,
                        0,
                        0,
                        0,
                    ],
                )
            };
        }
        if sys::wait(child) != 0 {
            sys::exit(8);
        }
    }
}
