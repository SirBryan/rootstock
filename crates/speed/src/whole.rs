//! Whole programs, made elsewhere, and what they are to do: a file with a line `NAME PROGRAM ARGUMENT...` for
//! each, split at spaces. Each runs in the directory of its data, with these variables alone.

use core::ffi::CStr;

use crate::sum::Sum;
use crate::sys::{self, done, exit};

const VARIABLES: [&CStr; 6] = [
    c"HOME=/",
    c"LC_ALL=C",
    c"PYTHONHOME=python",
    c"PYTHONDONTWRITEBYTECODE=1",
    c"PYTHONHASHSEED=1",
    c"TZ=UTC0",
];
/// Words of a line at most.
const WORDS: usize = 32;
/// Bytes of the file at most.
const FILE: usize = 16 << 10;
/// Whoever runs them where this process is root: one of them removes `/dev/stdout` if it may.
const USER: u64 = 1000;

/// Where everything is.
#[derive(Clone, Copy, Debug)]
pub struct Places<'a> {
    pub lines: &'a CStr,
    /// The directory they run in.
    pub data: &'a CStr,
    /// That of the programs, with a slash at the end.
    pub programs: &'a CStr,
    /// What they write goes there.
    pub out: &'a CStr,
}

/// Runs each load, and calls `each` with its name, the nanoseconds from just before the fork to the end of
/// the wait, its status, and the checksum of its output.
/// `around` is called with true before that time begins, and with false when it is over.
pub fn run(places: Places<'_>, around: impl Fn(bool), mut each: impl FnMut(&str, u64, u32, u64)) {
    static mut TEXT: [u8; FILE] = [0; FILE];
    let text = &raw mut TEXT;
    // SAFETY: the only use, as this runs once.
    let text = unsafe { &mut *text };
    let file = sys::open(places.lines, 0).unwrap_or_else(|_| exit(10));
    // SAFETY: it writes the text, but for the last byte, which stays zero.
    let len = unsafe {
        done(
            sys::READ,
            [file, text.as_mut_ptr() as u64, FILE as u64 - 1, 0, 0, 0],
        )
    };
    // SAFETY: it reads the path.
    unsafe { done(sys::CHDIR, [places.data.as_ptr() as u64, 0, 0, 0, 0, 0]) };
    // With the byte behind the last word, which becomes its zero.
    let text = &mut text[..=len as usize];
    for line in text.split_inclusive_mut(|byte| *byte == b'\n') {
        let ends = |byte: &&mut u8| matches!(**byte, b' ' | b'\n');
        line.iter_mut().filter(ends).for_each(|byte| *byte = 0);
        let mut words = [c""; WORDS];
        let mut count = 0;
        for word in line.split_inclusive(|byte| *byte == 0) {
            let Ok(word) = CStr::from_bytes_with_nul(word) else {
                exit(11);
            };
            if word.is_empty() {
                continue;
            }
            // The last place stays, for what ends the list.
            if count + 1 == WORDS {
                exit(12);
            }
            words[count] = word;
            count += 1;
        }
        let Some((name, command)) = words[..count].split_first() else {
            continue;
        };
        around(true);
        let start = sys::now();
        let child = sys::fork();
        if child == 0 {
            become_program(places, command);
        }
        let status = sys::wait(child);
        let nanoseconds = sys::now() - start;
        around(false);
        let sum = checksum(places.out);
        each(name.to_str().unwrap_or("?"), nanoseconds, status, sum);
    }
}

fn checksum(path: &CStr) -> u64 {
    let Ok(file) = sys::open(path, 0) else {
        return 0;
    };
    let mut sum = Sum::default();
    let mut bytes = [0_u8; 16 << 10];
    loop {
        let to = bytes.as_mut_ptr() as u64;
        // SAFETY: it writes the bytes.
        let len = unsafe { done(sys::READ, [file, to, bytes.len() as u64, 0, 0, 0]) };
        if len == 0 {
            break;
        }
        sum.add(&bytes[..len as usize]);
    }
    // SAFETY: nobody else has the file.
    unsafe { done(sys::CLOSE, [file, 0, 0, 0, 0, 0]) };
    sum.finish()
}

/// This process goes on as another program: `command`, its name and its arguments.
fn become_program(places: Places<'_>, command: &[&CStr]) -> ! {
    const WRITE_NEW: u64 = 0o1101;
    let output = sys::open(places.out, WRITE_NEW);
    for (file, as_number) in [(sys::open(c"/dev/null", 0), 0), (output, 1)] {
        let Ok(file) = file else { exit(13) };
        // SAFETY: it touches no memory.
        unsafe { done(sys::DUP3, [file, as_number, 0, 0, 0, 0]) };
    }
    // One of them opens it again by a name, as that user. Files get fewer rights than they are made with.
    // SAFETY: as above.
    unsafe { done(sys::FCHMOD, [1, 0o666, 0, 0, 0, 0]) };
    // SAFETY: as above. Where this process is not root it fails, and stays who it is.
    unsafe { sys::call(sys::SETUID, [USER, 0, 0, 0, 0, 0]) };
    let Some(program) = command.first() else {
        exit(14)
    };
    let mut path = [0_u8; 256];
    let mut at = 0;
    for part in [places.programs.to_bytes(), program.to_bytes_with_nul()] {
        let Some(to) = path.get_mut(at..at + part.len()) else {
            exit(15);
        };
        to.copy_from_slice(part);
        at += part.len();
    }
    let mut arguments = [core::ptr::null(); WORDS];
    for (to, word) in arguments.iter_mut().zip(command) {
        *to = word.as_ptr();
    }
    let mut variables = [core::ptr::null(); VARIABLES.len() + 1];
    for (to, variable) in variables.iter_mut().zip(VARIABLES) {
        *to = variable.as_ptr();
    }
    let [path, arguments, variables] = [
        path.as_ptr() as u64,
        arguments.as_ptr() as u64,
        variables.as_ptr() as u64,
    ];
    // SAFETY: it reads the three, and comes back only if it fails.
    unsafe { done(sys::EXECVE, [path, arguments, variables, 0, 0, 0]) };
    exit(16)
}
