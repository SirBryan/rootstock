//! All programs as one small static Linux program, `FILE NAME`.
//!
//! For ARM it has the programs of [`PROGRAMS`], and prints the result of one. It has those of [`KERNEL`] for
//! both CPUs. `FILE --list` prints a line for each:
//! `NAME CPUS WHAT IT DOES`.
//!
//! `FILE --whole LINES DATA PROGRAMS OUT NAME` runs a whole program as [`whole`] says.
//!
//! Of those two kinds it prints a line `begin NAME` before the program and `end NAME` behind it, for whoever has a
//! better clock, and then `time NAME NANOSECONDS OF_THEM_ON_A_CPU STATUS OUTPUT`. The last is how often it did what
//! it does, or the checksum of what it wrote.
//!
//! As the first process of a machine it runs each program it is given the name of in a process of its own,
//! prints `NAME RESULT NANOSECONDS` for the first kind too, and switches the machine off. `--whole NAME`
//! is for those in the machine's own files, and `--rounds NUMBER NAME` runs one of them so many times.

#[cfg(target_arch = "aarch64")]
use core::arch::asm;
use core::arch::naked_asm;
use core::ffi::{CStr, c_char};
use core::fmt::{self, Write};

use speed::kernel::{KERNEL, Kernel};
use speed::sys::{self, exit};
use speed::whole::{self, Places, Went};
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
            let places = Places {
                lines: next(),
                data: next(),
                programs: next(),
                out: next(),
            };
            one_whole(false, places, next());
        }
        // What `exec` starts.
        b"nothing" => {}
        _ if kernel(path, name) => {}
        _ => one(name),
    }
    exit(0)
}

/// Before a program begins, and when it has ended. `counted`: a monitor counts what it does between the two.
fn around(counted: bool, name: &str, begins: bool) {
    if begins {
        print(format_args!("begin {name}\n"));
    }
    match (counted, begins) {
        (true, true) => mark::<0x7a11>(),
        (true, false) => mark::<0x7a12>(),
        (false, _) => {}
    }
    if !begins {
        print(format_args!("end {name}\n"));
    }
}

fn one_whole(counted: bool, places: Places<'_>, name: &CStr) {
    let around = |name: &str, begins| around(counted, name, begins);
    whole::run(places, name, around, |went| {
        let Went {
            name,
            nanoseconds,
            on_cpu,
            status,
            checksum,
        } = went;
        print(format_args!(
            "time {name} {nanoseconds} {on_cpu} {status} {checksum:x}\n"
        ));
    });
}

/// Runs one of [`KERNEL`] in a process of its own, if it has this name. A `+` before it has the monitor count from
/// its start to its end.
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
    around(counted, name, true);
    let start = sys::now();
    let child = sys::fork();
    if child == 0 {
        run(*times, path.as_ptr().cast());
        exit(0);
    }
    let (status, on_cpu) = sys::wait_and_time(child);
    let nanoseconds = sys::now() - start;
    around(counted, name, false);
    print(format_args!(
        "time {name} {nanoseconds} {on_cpu} {status} {times}\n"
    ));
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

fn first_process(path: &CStr, mut names: impl Iterator<Item = &'static CStr>) -> ! {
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
    while let Some(name) = names.next() {
        if name == c"--rounds" {
            let rounds = names.next().map_or(0, number);
            let name = names.next().unwrap_or_else(|| exit(2));
            for _ in 0..rounds {
                in_a_child(|| whole_here(false, path, name));
            }
            continue;
        }
        let counted = name == c"+--whole";
        let whole = if counted || name == c"--whole" {
            names.next()
        } else {
            None
        };
        in_a_child(|| {
            if let Some(name) = whole {
                whole_here(counted, path, name);
            } else if !kernel(path, name) {
                timed(name);
            }
        });
    }
    // SAFETY: nothing is left to lose.
    unsafe { sys::call(sys::REBOOT, OFF) };
    exit(1)
}

fn in_a_child(run: impl FnOnce()) {
    let child = sys::fork();
    if child == 0 {
        run();
        exit(0);
    }
    sys::wait(child);
}

/// A whole program of the machine's own files.
fn whole_here(counted: bool, path: &CStr, name: &CStr) {
    whole::warm_up(path);
    // One of them opens its standard output by name, through this.
    const PROC: &CStr = c"proc";
    let what = PROC.as_ptr() as u64;
    // It fails if a round before did it.
    // SAFETY: it reads the names.
    unsafe { sys::call(sys::MOUNT, [what, c"/proc".as_ptr() as u64, what, 0, 0, 0]) };
    let places = Places {
        lines: c"/loads",
        data: c"/data",
        programs: c"programs/",
        out: c"/out",
    };
    one_whole(counted, places, name);
}

/// A decimal number.
fn number(text: &CStr) -> u32 {
    let digits = text.to_bytes().iter();
    digits.fold(0, |all, digit| {
        all * 10 + u32::from(digit.wrapping_sub(b'0'))
    })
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
