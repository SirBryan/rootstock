//! Calls, signals and processes.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::sys::{self, done};

pub(super) fn getpid(times: u64, _: *const u8) {
    for _ in 0..times {
        // SAFETY: it touches no memory.
        unsafe { done(sys::GETPID, [0; 6]) };
    }
}

pub(super) fn wake(times: u64, _: *const u8) {
    let nobody = 0;
    for _ in 0..times {
        sys::wake(&raw const nobody);
    }
}

/// The name of the file `path`, with the process in its directory: so there is one name to look up, however long the path is.
fn name(path: *const u8) -> *const u8 {
    let mut directory = [0; 1024];
    let mut name = path;
    for n in 0.. {
        // SAFETY: up to the zero at its end.
        let byte = unsafe { path.wrapping_add(n).read() };
        let Some(to) = directory.get_mut(n).filter(|_| byte != 0) else {
            break;
        };
        *to = byte;
        if byte == b'/' {
            name = path.wrapping_add(n + 1);
        }
    }
    // Without a slash it is here.
    let length = name.addr() - path.addr();
    if length != 0 {
        directory[length] = 0;
        // SAFETY: it reads the path.
        unsafe { done(sys::CHDIR, [directory.as_ptr() as u64, 0, 0, 0, 0, 0]) };
    }
    name
}

/// Paths begin where the process is.
const HERE: u64 = -100_i64 as u64;

pub(super) fn stat(times: u64, path: *const u8) {
    let name = name(path) as u64;
    // It has 144 bytes on x86-64, and 128 on ARM.
    let mut answer = [0_u64; 18];
    for _ in 0..times {
        let to = (&raw mut answer) as u64;
        // SAFETY: it reads the name and writes the answer.
        unsafe { done(sys::NEWFSTATAT, [HERE, name, to, 0, 0, 0]) };
    }
}

pub(super) fn open(times: u64, path: *const u8) {
    let name = name(path) as u64;
    for _ in 0..times {
        // SAFETY: it reads the name.
        let file = unsafe { done(sys::OPENAT, [HERE, name, 0, 0, 0, 0]) };
        // SAFETY: nobody else has it.
        unsafe { done(sys::CLOSE, [file, 0, 0, 0, 0, 0]) };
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
