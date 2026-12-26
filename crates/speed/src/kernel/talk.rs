//! Two that wait for each other.

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

use super::memory::beside;
use crate::sys::{self, Thread, done};

/// The two ends of a pipe: to read, and to write.
type Pipe = [u32; 2];

fn new_pipe() -> Pipe {
    let mut ends = [0; 2];
    // SAFETY: it writes the two.
    unsafe { done(sys::PIPE2, [(&raw mut ends) as u64, 0, 0, 0, 0, 0]) };
    ends
}

fn give(pipe: Pipe) {
    let byte = 1_u8;
    // SAFETY: it reads the byte.
    unsafe {
        done(
            sys::WRITE,
            [pipe[1].into(), (&raw const byte) as u64, 1, 0, 0, 0],
        )
    };
}

fn take(pipe: Pipe) {
    let mut byte = 0_u8;
    // SAFETY: it writes the byte.
    let got = unsafe {
        done(
            sys::READ,
            [pipe[0].into(), (&raw mut byte) as u64, 1, 0, 0, 0],
        )
    };
    if got != 1 {
        sys::exit(9);
    }
}

fn answer(times: u64, there: Pipe, back: Pipe) {
    for _ in 0..times {
        take(there);
        give(back);
    }
}

fn ask(times: u64, there: Pipe, back: Pipe) {
    for _ in 0..times {
        give(there);
        take(back);
    }
}

pub(super) fn pipe(times: u64, _: *const u8) {
    let (there, back) = (new_pipe(), new_pipe());
    sys::stay_on(0);
    let child = sys::fork();
    if child == 0 {
        answer(times, there, back);
        sys::exit(0);
    }
    ask(times, there, back);
    sys::wait(child);
}

struct Pipes {
    times: u64,
    there: Pipe,
    back: Pipe,
}

pub(super) fn pipe_threads(times: u64, _: *const u8) {
    extern "C" fn work(pipes: u64) {
        // SAFETY: the other thread has them until this one has ended.
        let pipes = unsafe { &*(pipes as *const Pipes) };
        sys::stay_on(1);
        answer(pipes.times, pipes.there, pipes.back);
    }
    let pipes = Pipes {
        times,
        there: new_pipe(),
        back: new_pipe(),
    };
    // First, as it starts with the CPUs that this one has.
    let other = Thread::new(work, (&raw const pipes) as u64);
    sys::stay_on(0);
    ask(times, pipes.there, pipes.back);
    other.join();
}

/// The kernel sends an interrupt to each CPU that runs a thread of this process, and waits until it was there.
pub(super) fn barrier(times: u64, _: *const u8) {
    const PRIVATE_EXPEDITED: u64 = 1 << 3;
    const REGISTER: u64 = 1 << 4;
    let ask = |command| {
        // SAFETY: it touches no memory.
        unsafe { done(sys::MEMBARRIER, [command, 0, 0, 0, 0, 0]) };
    };
    ask(REGISTER);
    beside(|| (0..times).for_each(|_| ask(PRIVATE_EXPEDITED)));
}

/// Whose turn it is: even for the one that asks.
static TURN: AtomicU32 = AtomicU32::new(0);

/// Takes `times` turns, the first of them turn `first`.
fn turns(first: u32, times: u64) {
    for n in 0..times as u32 {
        let mine = first + 2 * n;
        loop {
            let now = TURN.load(SeqCst);
            if now == mine {
                break;
            }
            sys::sleep(TURN.as_ptr(), now, true);
        }
        TURN.store(mine + 1, SeqCst);
        sys::wake(TURN.as_ptr());
    }
}

pub(super) fn futex(times: u64, _: *const u8) {
    extern "C" fn work(times: u64) {
        sys::stay_on(1);
        turns(1, times);
    }
    let other = Thread::new(work, times);
    sys::stay_on(0);
    turns(0, times);
    other.join();
}
