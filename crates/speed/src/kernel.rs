//! Programs whose time is the kernel's: what a translated process alone does not show. They run as one
//! small static program, on this machine and in virtual ones.

mod calls;
mod memory;
mod talk;
mod time;

/// A program that does one thing many times.
#[derive(Clone, Copy, Debug)]
pub struct Kernel {
    pub name: &'static str,
    /// What it does each time.
    pub each: &'static str,
    /// CPUs it needs.
    pub cpus: u32,
    /// How often it does it, and the work. `path` is this program's own file, with a zero byte.
    pub times: u64,
    pub run: fn(times: u64, path: *const u8),
}

/// All of them.
pub const KERNEL: &[Kernel] = &[
    program("getpid", "a system call", 1, 200_000, calls::getpid),
    program("wake", "a wake of nobody", 1, 200_000, calls::wake),
    program(
        "stat",
        "what a file is, by its name",
        1,
        100_000,
        calls::stat,
    ),
    program(
        "open",
        "a file opened by its name, and closed",
        1,
        50_000,
        calls::open,
    ),
    program(
        "signal",
        "a signal to itself, handled",
        1,
        20_000,
        calls::signal,
    ),
    program("fork", "fork, exit, wait", 1, 300, calls::fork),
    program(
        "exec",
        "fork, exec of this small program, wait",
        1,
        200,
        calls::exec,
    ),
    program(
        "pipe",
        "a byte there and back, two processes on one CPU",
        1,
        5_000,
        talk::pipe,
    ),
    program(
        "pipe-2",
        "the same, two threads on two CPUs",
        2,
        5_000,
        talk::pipe_threads,
    ),
    program(
        "futex-2",
        "a wake there and back, two threads on two CPUs",
        2,
        5_000,
        talk::futex,
    ),
    program(
        "barrier-2",
        "an interrupt sent to another CPU, and answered",
        2,
        20_000,
        talk::barrier,
    ),
    program(
        "timer",
        "a timer set and taken back",
        1,
        50_000,
        time::timer,
    ),
    program("sleep-2", "a sleep of 50 us", 2, 2_000, time::sleep),
    program(
        "fault",
        "a page of zeros that is read for the first time",
        1,
        64_000,
        memory::fault,
    ),
    program(
        "map",
        "a page mapped, written and unmapped",
        1,
        20_000,
        memory::map,
    ),
    program(
        "map-2",
        "the same while a thread runs on another CPU",
        2,
        20_000,
        memory::map_beside,
    ),
    program(
        "churn",
        "1 MiB mapped, touched every 4 KiB, unmapped",
        1,
        200,
        memory::churn,
    ),
    program(
        "churn-4",
        "the same by each of 4 threads on 4 CPUs",
        4,
        200,
        memory::churn_threads,
    ),
    program(
        "write-1",
        "a byte written to a file in memory",
        1,
        100_000,
        memory::write_byte,
    ),
    program(
        "read-1",
        "a byte read from it",
        1,
        100_000,
        memory::read_byte,
    ),
    program(
        "write-4k",
        "4 KiB written to it",
        1,
        20_000,
        memory::write_small,
    ),
    program(
        "read-4k",
        "4 KiB read from it",
        1,
        20_000,
        memory::read_small,
    ),
    program(
        "write-1m",
        "1 MiB written to it",
        1,
        200,
        memory::write_large,
    ),
    program("read-1m", "1 MiB read from it", 1, 200, memory::read_large),
];

const fn program(
    name: &'static str,
    each: &'static str,
    cpus: u32,
    times: u64,
    run: fn(u64, *const u8),
) -> Kernel {
    Kernel {
        name,
        each,
        cpus,
        times,
        run,
    }
}
