//! All programs as one static arm64 Linux program: `ARM_FILE NAME` prints the result of one.
//!
//! As the first process of a machine it runs each program it is given the name of in a process of its own,
//! says `NAME RESULT NANOSECONDS` for each, and switches the machine off.

use core::arch::{asm, naked_asm};
use core::ffi::{CStr, c_char};
use core::fmt::{self, Write};

use speed::{PROGRAMS, ROOM, Room};

static mut ZEROS: [u64; ROOM / 8] = [0; ROOM / 8];

const WRITE: u64 = 64;
const EXIT: u64 = 93;
const REBOOT: u64 = 142;
const GETPID: u64 = 172;
const CLONE: u64 = 220;
const WAIT4: u64 = 260;

fn call(number: u64, arguments: [u64; 4]) -> i64 {
    let [a, b, c, d] = arguments;
    let result;
    // SAFETY: one of the calls above, which touch no memory of this process but to read it. A clone gets a
    // copy of all of it.
    unsafe {
        asm!("svc #0", in("x8") number, inlateout("x0") a => result, in("x1") b, in("x2") c, in("x3") d,
            in("x4") 0, options(nostack));
    }
    result
}

pub(crate) fn exit(status: u64) -> ! {
    loop {
        call(EXIT, [status, 0, 0, 0]);
    }
}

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
    call(WRITE, [1, line.text.as_ptr() as u64, line.len as u64, 0]);
}

/// Where Linux starts a program: `sp` points at the number of arguments.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn _start() -> ! {
    naked_asm!("mov x29, xzr", "mov x30, xzr", "mov x0, sp", "b {start}", start = sym start)
}

unsafe extern "C" fn start(stack: *const u64) -> ! {
    // Linux's layout: the count, then a pointer for each argument, then a null one.
    let names = (2..).map_while(|n| {
        // SAFETY: up to the null one.
        let name = unsafe { stack.wrapping_add(n).cast::<*const c_char>().read() };
        // SAFETY: an argument, which ends in a zero byte.
        (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_bytes())
    });
    if call(GETPID, [0; 4]) == 1 {
        first_process(names);
    }
    let Some((_, result, _)) = { names }.next().and_then(run) else {
        exit(2);
    };
    print(format_args!("{result:016x}\n"));
    exit(0)
}

/// Runs the program of this name, once in a process: its name, its result, and what the counter counted.
fn run(name: &[u8]) -> Option<(&'static str, u64, u64)> {
    let program = PROGRAMS
        .iter()
        .find(|program| program.name.as_bytes() == name)?;
    let zeros = &raw mut ZEROS;
    // SAFETY: the only use, as this runs once.
    let zeros = unsafe { &mut *zeros };
    let start = counter();
    let result = (program.run)(&mut Room::new(zeros));
    Some((program.name, result, counter() - start))
}

fn first_process<'a>(names: impl Iterator<Item = &'a [u8]>) -> ! {
    const SIGCHLD: u64 = 17;
    /// `LINUX_REBOOT_MAGIC1`, `LINUX_REBOOT_MAGIC2` and `LINUX_REBOOT_CMD_POWER_OFF`.
    const OFF: [u64; 4] = [0xfee1_dead, 672_274_793, 0x4321_fedc, 0];
    for name in names {
        match call(CLONE, [SIGCHLD, 0, 0, 0]) {
            0 => {
                let Some((name, result, ticks)) = run(name) else {
                    exit(2);
                };
                let nanoseconds = u128::from(ticks) * 1_000_000_000 / u128::from(frequency());
                print(format_args!("{name} {result:016x} {nanoseconds}\n"));
                exit(0);
            }
            child => call(WAIT4, [child as u64, 0, 0, 0]),
        };
    }
    call(REBOOT, OFF);
    exit(1)
}

/// The virtual counter, once all before it is done.
fn counter() -> u64 {
    let ticks;
    // SAFETY: Linux lets programs read it.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) ticks, options(nomem, nostack)) };
    ticks
}

fn frequency() -> u64 {
    let hertz;
    // SAFETY: as above.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hertz, options(nomem, nostack)) };
    hertz
}
