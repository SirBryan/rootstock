//! All programs as one small static Linux program, `FILE NAME`.
//!
//! For ARM it has the programs of [`PROGRAMS`], and prints the result of one. It has those of [`KERNEL`] for
//! both CPUs: `NAME TIMES NANOSECONDS` is what it prints of them. `FILE --list` prints a line for each:
//! `NAME CPUS WHAT IT DOES`.
//!
//! `FILE --whole LINES DATA PROGRAMS OUT` runs whole programs as [`whole`] says, and prints a line
//! `time NAME NANOSECONDS STATUS CHECKSUM` for each, the last of its output.
//!
//! As the first process of a machine it runs each program it is given the name of in a process of its own,
//! prints `NAME RESULT NANOSECONDS` for the first kind too, and switches the machine off. `--whole` alone is
//! for those in the machine's own files.

#[cfg(target_arch = "aarch64")]
use core::arch::asm;
use core::arch::naked_asm;
use core::ffi::{CStr, c_char};
use core::fmt::{self, Write};

use speed::kernel::{KERNEL, Kernel};
use speed::sys::{self, exit};
use speed::whole::{self, Places};
#[cfg(target_arch = "aarch64")]
use speed::{PROGRAMS, ROOM, Room};

/// A line, written at once.
struct Line {
    text: [u8; 128],
    len: usize,
}

impl Write for Line {
    fn write_str(&mut self, more: &str) -> fmt::Result {
        let to = self.text.get_mut(self.len..self.len + more.len());
        to.ok_or(fmt::Error)?.copy_from_slice(more.as_bytes());
        self.len += more.len();
        Ok(())
    }
}

fn print(arguments: fmt::Arguments<'_>) {
    let mut line = Line {
        text: [0; 128],
        len: 0,
    };
    if line.write_fmt(arguments).is_err() {
        exit(3);
    }
    let (text, len) = (line.text.as_ptr() as u64, line.len as u64);
    // SAFETY: it reads the line.
    unsafe { sys::done(sys::WRITE, [1, text, len, 0, 0, 0]) };
}

/// Where Linux starts a program: `sp` points at the number of arguments.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn _start() -> ! {
    naked_asm!("mov x29, xzr", "mov x30, xzr", "mov x0, sp", "b {start}", start = sym start)
}

/// The same with `rsp`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn _start() -> ! {
    naked_asm!("xor ebp, ebp", "mov rdi, rsp", "and rsp, -16", "call {start}", "ud2", start = sym start)
}

/// An argument of this program: `n` from 0, its own path.
///
/// # Safety
/// `stack` is as Linux made it, and those before `n` are not null.
unsafe fn argument(stack: *const u64, n: usize) -> Option<&'static CStr> {
    // Linux's layout: the count, then a pointer for each argument, then a null one.
    // SAFETY: the caller's word.
    let at = unsafe { stack.wrapping_add(1 + n).cast::<*const c_char>().read() };
    // SAFETY: it ends in a zero byte, and stays.
    (!at.is_null()).then(|| unsafe { CStr::from_ptr(at) })
}

unsafe extern "C" fn start(stack: *const u64) -> ! {
    // SAFETY: as Linux made it.
    let path = unsafe { argument(stack, 0) }.unwrap_or_default();
    // SAFETY: up to the null one.
    let mut names = (1..).map_while(|n| unsafe { argument(stack, n) });
    // SAFETY: it touches no memory.
    if unsafe { sys::done(sys::GETPID, [0; 6]) } == 1 {
        first_process(path, names);
    }
    let Some(name) = names.next() else { exit(2) };
    match name.to_bytes() {
        b"--list" => KERNEL
            .iter()
            .for_each(|k| print(format_args!("{} {} {}\n", k.name, k.cpus, k.each))),
        b"--whole" => {
            let mut next = || names.next().unwrap_or_else(|| exit(2));
            all_whole(
                false,
                Places {
                    lines: next(),
                    data: next(),
                    programs: next(),
                    out: next(),
                },
            );
        }
        // What `exec` starts.
        b"nothing" => {}
        _ if kernel(path, name) => {}
        _ => one(name),
    }
    exit(0)
}

/// `counted`: a monitor counts what each of them does, from its start to its end.
fn all_whole(counted: bool, places: Places<'_>) {
    let around = |begins| match (counted, begins) {
        (true, true) => mark::<0x7a11>(),
        (true, false) => mark::<0x7a12>(),
        (false, _) => {}
    };
    whole::run(places, around, |name, nanoseconds, status, sum| {
        print(format_args!("time {name} {nanoseconds} {status} {sum:x}\n"));
    });
}

/// Runs one of [`KERNEL`], if it has this name. A `+` before it has the monitor count from its start to its end.
fn kernel(path: &CStr, name: &CStr) -> bool {
    let (counted, name) = match name.to_bytes() {
        [b'+', name @ ..] => (true, name),
        name => (false, name),
    };
    let found = |k: &&Kernel| k.name.as_bytes() == name;
    let Some(Kernel {
        name, times, run, ..
    }) = KERNEL.iter().find(found)
    else {
        return false;
    };
    if counted {
        mark::<0x7a11>();
    }
    let start = sys::now();
    run(*times, path.as_ptr().cast());
    let nanoseconds = sys::now() - start;
    if counted {
        mark::<0x7a12>();
    }
    print(format_args!("{name} {times} {nanoseconds}\n"));
    true
}

/// Tells a monitor with its feature `counts` to begin again, or to write what it has to its log. Anywhere else
/// it is an undefined instruction.
fn mark<const NUMBER: u16>() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the monitor goes on behind it, with all as it was.
    unsafe {
        asm!("hlt #{}", const NUMBER, options(nostack));
    }
}

fn first_process(path: &CStr, names: impl Iterator<Item = &'static CStr>) -> ! {
    /// `LINUX_REBOOT_MAGIC1`, `LINUX_REBOOT_MAGIC2`; to switch off, or to start again, at which QEMU ends
    /// where it is told to: there switching off takes ACPI.
    const OFF: [u64; 6] = [
        0xfee1_dead,
        672_274_793,
        if cfg!(target_arch = "aarch64") {
            0x4321_fedc
        } else {
            0x0123_4567
        },
        0,
        0,
        0,
    ];
    for name in names {
        let child = sys::fork();
        if child == 0 {
            let counted = name == c"+--whole";
            if counted || name == c"--whole" {
                // One of them opens its standard output by name, through this.
                const PROC: &CStr = c"proc";
                let what = PROC.as_ptr() as u64;
                // SAFETY: it reads the names.
                unsafe { sys::done(sys::MOUNT, [what, c"/proc".as_ptr() as u64, what, 0, 0, 0]) };
                all_whole(
                    counted,
                    Places {
                        lines: c"/loads",
                        data: c"/data",
                        programs: c"programs/",
                        out: c"/out",
                    },
                );
            } else if !kernel(path, name) {
                timed(name);
            }
            exit(0);
        }
        sys::wait(child);
    }
    // SAFETY: nothing is left to lose.
    unsafe { sys::call(sys::REBOOT, OFF) };
    exit(1)
}

// ---------------------------------------------------------------------- those of the first kind

/// This target has no floating point on x86-64, where `speed` itself runs them.
#[cfg(not(target_arch = "aarch64"))]
fn one(_: &CStr) -> ! {
    exit(2)
}

#[cfg(not(target_arch = "aarch64"))]
fn timed(_: &CStr) -> ! {
    exit(2)
}

#[cfg(target_arch = "aarch64")]
fn one(name: &CStr) {
    let (_, result, _) = run(name);
    print(format_args!("{result:016x}\n"));
}

#[cfg(target_arch = "aarch64")]
fn timed(name: &CStr) {
    let (name, result, ticks) = run(name);
    let nanoseconds = u128::from(ticks) * 1_000_000_000 / u128::from(frequency());
    print(format_args!("{name} {result:016x} {nanoseconds}\n"));
}

/// Runs the program of this name, once in a process: its name, its result, and what the counter counted.
#[cfg(target_arch = "aarch64")]
fn run(name: &CStr) -> (&'static str, u64, u64) {
    static mut ZEROS: [u64; ROOM / 8] = [0; ROOM / 8];
    let found = PROGRAMS
        .iter()
        .find(|program| program.name.as_bytes() == name.to_bytes());
    let Some(program) = found else { exit(2) };
    let zeros = &raw mut ZEROS;
    // SAFETY: the only use, as this runs once.
    let zeros = unsafe { &mut *zeros };
    let start = counter();
    let result = (program.run)(&mut Room::new(zeros));
    (program.name, result, counter() - start)
}

/// The virtual counter, once all before it is done.
#[cfg(target_arch = "aarch64")]
fn counter() -> u64 {
    let ticks;
    // SAFETY: Linux lets programs read it.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) ticks, options(nomem, nostack)) };
    ticks
}

#[cfg(target_arch = "aarch64")]
fn frequency() -> u64 {
    let hertz;
    // SAFETY: as above.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hertz, options(nomem, nostack)) };
    hertz
}
