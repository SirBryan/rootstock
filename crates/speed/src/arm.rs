//! All programs as one static arm64 Linux program: `ARM_FILE NAME` prints the result of one.

use core::arch::{asm, naked_asm};
use core::ffi::CStr;

use speed::{PROGRAMS, ROOM, Room};

static mut ZEROS: [u64; ROOM / 8] = [0; ROOM / 8];

const WRITE: u64 = 64;
const EXIT: u64 = 93;

fn call(number: u64, a: u64, b: u64, c: u64) {
    // SAFETY: one of the two calls below, which touch no memory of this program but to read it.
    unsafe {
        asm!("svc #0", in("x8") number, inlateout("x0") a => _, in("x1") b, in("x2") c, options(nostack));
    }
}

pub(crate) fn exit(status: u64) -> ! {
    loop {
        call(EXIT, status, 0, 0);
    }
}

/// Where Linux starts a program: `sp` points at the number of arguments.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn _start() -> ! {
    naked_asm!("mov x29, xzr", "mov x30, xzr", "mov x0, sp", "b {start}", start = sym start)
}

unsafe extern "C" fn start(stack: *const u64) -> ! {
    // SAFETY: Linux's layout: the count, then a pointer for each argument, then a null one.
    let name = unsafe {
        stack
            .wrapping_add(2)
            .cast::<*const core::ffi::c_char>()
            .read()
    };
    if name.is_null() {
        exit(2);
    }
    // SAFETY: an argument, which ends in a zero byte.
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    let Some(program) = PROGRAMS
        .iter()
        .find(|program| program.name.as_bytes() == name)
    else {
        exit(2);
    };
    // SAFETY: the only use, as this runs once.
    let zeros = unsafe { &mut *(&raw mut ZEROS) };
    let result = (program.run)(&mut Room::new(zeros));
    let mut text = *b"0000000000000000\n";
    for (digit, at) in text.iter_mut().zip((0..64).step_by(4).rev()) {
        *digit = b"0123456789abcdef"[(result >> at) as usize & 15];
    }
    call(WRITE, 1, text.as_ptr() as u64, text.len() as u64);
    exit(0)
}
