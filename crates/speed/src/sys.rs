//! Linux's calls, without a library, on both CPUs.

use core::arch::{asm, naked_asm};
use core::ffi::CStr;

macro_rules! numbers {
    ($($name:ident $arm:literal $x86:literal)*) => {
        $(pub const $name: u64 = if cfg!(target_arch = "aarch64") { $arm } else { $x86 };)*
    };
}
// The number of each on arm64, and on x86-64.
numbers! {
    OPENAT 56 257
    NEWFSTATAT 79 262
    CLOSE 57 3
    CHDIR 49 80
    DUP3 24 292
    FCHMOD 52 91
    MOUNT 40 165
    SETUID 146 105
    READ 63 0
    WRITE 64 1
    PIPE2 59 293
    PREAD64 67 17
    PWRITE64 68 18
    MMAP 222 9
    MUNMAP 215 11
    RT_SIGACTION 134 13
    RT_SIGRETURN 139 15
    GETPID 172 39
    GETTID 178 186
    TGKILL 131 234
    CLONE 220 56
    EXECVE 221 59
    EXIT 93 60
    EXIT_GROUP 94 231
    WAIT4 260 61
    REBOOT 142 169
    FUTEX 98 202
    NANOSLEEP 101 35
    SETITIMER 103 38
    PRCTL 167 157
    MEMBARRIER 283 324
    SCHED_SETAFFINITY 122 203
    SCHED_GETAFFINITY 123 204
    CLOCK_GETTIME 113 228
    MEMFD_CREATE 279 319
}

/// Makes a call.
///
/// # Safety
/// The caller answers for what the call does to this process's memory.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub unsafe fn call(number: u64, arguments: [u64; 6]) -> i64 {
    let [a, b, c, d, e, f] = arguments;
    let result;
    // SAFETY: the caller's word.
    unsafe {
        asm!("svc #0", in("x8") number, inlateout("x0") a => result, in("x1") b, in("x2") c, in("x3") d,
            in("x4") e, in("x5") f, options(nostack));
    }
    result
}

/// Makes a call.
///
/// # Safety
/// The caller answers for what the call does to this process's memory.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub unsafe fn call(number: u64, arguments: [u64; 6]) -> i64 {
    let [a, b, c, d, e, f] = arguments;
    let result;
    // SAFETY: the caller's word.
    unsafe {
        asm!("syscall", inlateout("rax") number => result, in("rdi") a, in("rsi") b, in("rdx") c, in("r10") d,
            in("r8") e, in("r9") f, out("rcx") _, out("r11") _, options(nostack));
    }
    result
}

/// The process ends.
pub fn exit(status: u64) -> ! {
    loop {
        // SAFETY: it does not come back.
        unsafe { call(EXIT_GROUP, [status, 0, 0, 0, 0, 0]) };
    }
}

/// A call that was to work. If it does not, the process says so by its end.
///
/// # Safety
/// As [`call`].
#[inline(always)]
pub unsafe fn done(number: u64, arguments: [u64; 6]) -> u64 {
    // SAFETY: the caller's word.
    let result = unsafe { call(number, arguments) };
    u64::try_from(result).unwrap_or_else(|_| exit(4))
}

/// Nanoseconds of the system's steady clock.
pub fn now() -> u64 {
    const MONOTONIC: u64 = 1;
    let mut time = [0_u64; 2];
    // SAFETY: it writes the two numbers.
    unsafe {
        done(
            CLOCK_GETTIME,
            [MONOTONIC, (&raw mut time) as u64, 0, 0, 0, 0],
        )
    };
    time[0] * 1_000_000_000 + time[1]
}

/// Another process, a copy of this one: 0 in it, and its number here.
pub fn fork() -> u64 {
    const SIGCHLD: u64 = 17;
    // SAFETY: it has a copy of all memory, this stack included.
    unsafe { done(CLONE, [SIGCHLD, 0, 0, 0, 0, 0]) }
}

/// Waits for the end of a process: 0 if it was a good one, or its status as `wait4` has it.
pub fn wait(process: u64) -> u32 {
    wait_and_time(process).0
}

/// The same, with the nanoseconds that it ran on a CPU.
pub fn wait_and_time(process: u64) -> (u32, u64) {
    let mut status = 0_u32;
    // `struct rusage` begins with the seconds and microseconds of a program, and those of the kernel for it.
    let mut usage = [0_u64; 18];
    let to = [(&raw mut status) as u64, (&raw mut usage) as u64];
    // SAFETY: it writes the status and the usage, which has 144 bytes.
    unsafe { done(WAIT4, [process, to[0], 0, to[1], 0, 0]) };
    let nanoseconds = (usage[0] + usage[2]) * 1_000_000_000 + (usage[1] + usage[3]) * 1000;
    (status, nanoseconds)
}

/// Opens a file by its path, relative to where this process is.
///
/// # Errors
/// Linux's number.
pub fn open(path: &CStr, flags: u64) -> Result<u64, i64> {
    const HERE: u64 = -100_i64 as u64;
    const FOR_ALL: u64 = 0o666;
    // SAFETY: it reads the path.
    let file = unsafe { call(OPENAT, [HERE, path.as_ptr() as u64, flags, FOR_ALL, 0, 0]) };
    u64::try_from(file).map_err(|_| file)
}

/// Fresh zeroed memory of this process.
pub fn map(bytes: usize) -> *mut u8 {
    const READ_WRITE: u64 = 3;
    const PRIVATE_ANONYMOUS: u64 = 0x22;
    // SAFETY: at an address of the system's choice, so nothing else is there.
    let at = unsafe {
        done(
            MMAP,
            [0, bytes as u64, READ_WRITE, PRIVATE_ANONYMOUS, u64::MAX, 0],
        )
    };
    at as *mut u8
}

/// # Safety
/// [`map`] gave it with this size, and nobody uses it again.
pub unsafe fn unmap(at: *mut u8, bytes: usize) {
    // SAFETY: the caller's word.
    unsafe { done(MUNMAP, [at as u64, bytes as u64, 0, 0, 0, 0]) };
}

/// This thread runs on one CPU alone: the `n`th of those it may run on, from 0, and round again if there
/// are fewer.
pub fn stay_on(n: u32) {
    let mut allowed = [0_u64; 16];
    let bytes = size_of_val(&allowed) as u64;
    // SAFETY: it writes the set.
    unsafe {
        done(
            SCHED_GETAFFINITY,
            [0, bytes, (&raw mut allowed) as u64, 0, 0, 0],
        )
    };
    let count: u32 = allowed.iter().map(|word| word.count_ones()).sum();
    let mut cpus = (0..1024).filter(|cpu| allowed[cpu / 64] >> (cpu % 64) & 1 != 0);
    let Some(cpu) = cpus.nth((n % count.max(1)) as usize) else {
        exit(5);
    };
    let mut one = [0_u64; 16];
    one[cpu / 64] = 1 << (cpu % 64);
    // SAFETY: it reads the set.
    unsafe {
        done(
            SCHED_SETAFFINITY,
            [0, bytes, (&raw const one) as u64, 0, 0, 0],
        )
    };
}

/// A thread that has started.
#[derive(Debug)]
pub struct Thread {
    stack: *mut u8,
}
const STACK: usize = 64 << 10;

impl Thread {
    /// Runs `work(argument)` in this process, beside what is running.
    pub fn new(work: extern "C" fn(u64), argument: u64) -> Thread {
        // VM, FS, FILES, SIGHAND, THREAD, SYSVSEM; and its number is at an address until it has ended.
        const FLAGS: u64 =
            0x100 | 0x200 | 0x400 | 0x800 | 0x1_0000 | 0x4_0000 | 0x10_0000 | 0x20_0000;
        let stack = map(STACK);
        let number = stack.cast::<u32>();
        let top = stack.wrapping_add(STACK).cast::<u64>().wrapping_sub(2);
        // SAFETY: the new stack's last words.
        unsafe { top.write(work as usize as u64) };
        // SAFETY: as above.
        unsafe { top.wrapping_add(1).write(argument) };
        // SAFETY: the stack is the thread's alone, and has what `clone` takes from it.
        if unsafe { clone(FLAGS, top, number) } < 0 {
            exit(6);
        }
        Thread { stack }
    }

    /// Waits for its end.
    pub fn join(self) {
        let number = self.stack.cast::<u32>();
        loop {
            // SAFETY: Linux writes it, and wakes who waits there, when the thread has ended.
            let now = unsafe { core::sync::atomic::AtomicU32::from_ptr(number) }
                .load(core::sync::atomic::Ordering::SeqCst);
            if now == 0 {
                break;
            }
            sleep(number, now, false);
        }
        // SAFETY: the thread was the only user of its stack.
        unsafe { unmap(self.stack, STACK) };
    }
}

/// Sleeps until somebody calls [`wake`] for the place, unless it has another value than `value` by now.
/// `private`: only this process uses it.
pub fn sleep(at: *const u32, value: u32, private: bool) {
    let what = if private { 128 } else { 0 };
    // SAFETY: it reads the place. An error says that the value was another one.
    unsafe { call(FUTEX, [at as u64, what, value.into(), 0, 0, 0]) };
}

/// Wakes one that sleeps there.
pub fn wake(at: *const u32) {
    // SAFETY: it only uses the address.
    unsafe { call(FUTEX, [at as u64, 1 | 128, 1, 0, 0, 0]) };
}

/// `clone` onto a stack that has a function and its argument on top. The new thread calls it, and ends.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn clone(flags: u64, stack: *mut u64, number: *mut u32) -> i64 {
    naked_asm!(
        "mov x4, x2",
        "mov x3, xzr",
        "mov x8, #220",
        "svc #0",
        "cbz x0, 2f",
        "ret",
        "2:",
        "ldp x1, x0, [sp]",
        "mov x29, xzr",
        "mov x30, xzr",
        "blr x1",
        "mov x0, xzr",
        "mov x8, #93",
        "svc #0",
        "brk #1"
    )
}

/// `clone` onto a stack that has a function and its argument on top. The new thread calls it, and ends.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn clone(flags: u64, stack: *mut u64, number: *mut u32) -> i64 {
    naked_asm!(
        "mov r10, rdx",
        "xor r8d, r8d",
        "mov eax, 56",
        "syscall",
        "test rax, rax",
        "jz 2f",
        "ret",
        "2:",
        "pop rax",
        "pop rdi",
        "xor ebp, ebp",
        "call rax",
        "xor edi, edi",
        "mov eax, 60",
        "syscall",
        "ud2"
    )
}

/// How Linux has `struct sigaction`.
#[repr(C)]
struct Action {
    handler: extern "C" fn(i32),
    flags: u64,
    restorer: unsafe extern "C" fn(),
    mask: u64,
}

/// Has `handler` called for a signal.
pub fn on_signal(signal: u64, handler: extern "C" fn(i32)) {
    const RESTORER: u64 = 0x0400_0000;
    let action = Action {
        handler,
        flags: RESTORER,
        restorer: signal_return,
        mask: 0,
    };
    // SAFETY: it reads the structure. The handler is a function for good.
    unsafe {
        done(
            RT_SIGACTION,
            [signal, (&raw const action) as u64, 0, 8, 0, 0],
        )
    };
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn signal_return() {
    naked_asm!("mov x8, #139", "svc #0", "brk #1")
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn signal_return() {
    naked_asm!("mov eax, 15", "syscall", "ud2")
}
