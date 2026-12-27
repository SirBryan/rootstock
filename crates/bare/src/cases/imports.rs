//! Calls from one library of macOS to others. A call goes by name to a stub of the library's own, which loads where the function
//! is from a table that the loader wrote and jumps there. The stubs that messages are sent by load the message's name before.
//! For comparison, the same functions called by name.
//!
//! Each function has one stub and one caller, and does next to nothing, so what is measured is the way to it.
use crate::cases::common::{END, PAGE, Program, RET, RUN, TEXT, branch, frame_of, run_el0, write};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};

/// The functions, and as many stubs and callers.
const FUNCTIONS: u64 = 1 << 10;
/// The calls of a sample.
const CALLS: u64 = 1 << 14;
/// The bytes from one stub to the next, and from one function to the next.
const APART: u64 = 32;
/// Pages with all stubs, and pages with all functions.
const PAGES: u64 = FUNCTIONS * APART / PAGE;
/// Where the functions are.
const ELSEWHERE: u64 = TEXT + RUN;
/// The loader's table, and behind it the messages' names.
const TABLE: u64 = TEXT + 2 * RUN;
const NAMES: u64 = TABLE + 8 * FUNCTIONS;

/// What a function does: `x0` counts it, and it uses the message's name.
const FUNCTION: [u32; 3] = [
    0x9100_0400, // add x0, x0, #1
    0x8b01_0042, // add x2, x2, x1
    RET,
];

/// How the callers get to the functions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    Name,
    Import,
    Message,
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// `adrp`, at `at`: the 4 KiB page of `to`.
const fn page_of(register: u32, at: u64, to: u64) -> u32 {
    let pages = ((to >> 12) - (at >> 12)) as u32;
    0x9000_0000 | (pages & 3) << 29 | (pages >> 2) << 5 | register
}

/// The stub of a function, which lies at `at`.
fn stub(by: By, at: u64, function: u64) -> [u32; 8] {
    let within = |to: u64| (to % 4096) as u32;
    let (name, place) = (NAMES + 8 * function, TABLE + 8 * function);
    let named = [
        page_of(1, at, name),
        0xf940_0021 | (within(name) / 8) << 10, // ldr x1, [x1, #..]
    ];
    let jumps = |at| {
        [
            page_of(17, at, place),
            0x9100_0231 | within(place) << 10, // add x17, x17, #..
            0xf940_0230,                       // ldr x16, [x17]
            0xd71f_0a11,                       // braa x16, x17
        ]
    };
    let mut words = [0; 8];
    let behind = if by == By::Message {
        words[..2].copy_from_slice(&named);
        2
    } else {
        0
    };
    words[behind..behind + 4].copy_from_slice(&jumps(at + 4 * behind as u64));
    words
}

/// Has the program run so many pages from `va` on, with `words` at each multiple of [`APART`], by its number.
fn code(program: &Program, va: u64, words: impl Fn(u64) -> [u32; 8]) {
    let frames = fresh(PAGES);
    for n in 0..FUNCTIONS {
        write(frames + n * APART, &words(n));
    }
    for page in (0..PAGES * PAGE).step_by(PAGE as usize) {
        program.code(va + page, frames + page);
    }
}

extern "C" fn main() {
    let program = Program::new(1);
    code(&program, ELSEWHERE, |_| {
        let mut words = [0; 8];
        words[..FUNCTION.len()].copy_from_slice(&FUNCTION);
        words
    });
    let table = fresh(1);
    for n in 0..FUNCTIONS {
        let to = ELSEWHERE + n * APART;
        write(table + 8 * n, &[to as u32, (to >> 32) as u32]);
        write(table + NAMES - TABLE + 8 * n, &[n as u32, 1]);
    }
    program.data(TABLE, table);
    program.go_first();

    for (part, name, by) in [
        (0, "1024 functions, by name", By::Name),
        (1, "1024 functions, by stubs of imports", By::Import),
        (2, "1024 functions, by stubs of messages", By::Message),
    ] {
        // Each part has callers and stubs of its own, as the last one's may be remembered.
        let callers = TEXT + part * 8 * PAGE;
        let stubs = callers + PAGE;
        code(&program, stubs, |n| stub(by, stubs + n * APART, n));
        program.code(callers, calls(callers, by, stubs));
        maintain!("ic ialluis");
        measure(name, callers);
    }
}

/// The program at `at`: it calls each function once, `x0` times, and says in `x0` how many ran.
fn calls(at: u64, by: By, stubs: u64) -> u64 {
    const LOOP: usize = 2;
    let mut words = [0; FUNCTIONS as usize + 5];
    words[..LOOP].copy_from_slice(&[
        0xaa00_03ea, // mov x10, x0
        0xd280_0000, // mov x0, #0
    ]);
    let first = if by == By::Name { ELSEWHERE } else { stubs };
    let (calls, end) = words[LOOP..].split_at_mut(FUNCTIONS as usize);
    for (n, word) in (0..).zip(calls) {
        // Far from that of the call before.
        let to = first + n * 389 % FUNCTIONS * APART;
        *word = branch(true, (to - at) as i64 - 4 * (LOOP as i64 + n as i64));
    }
    let back = -(FUNCTIONS as i32 + 1) as u32 & 0x7_ffff;
    end.copy_from_slice(&[
        0xf100_054a,             // subs x10, x10, #1
        0x5400_0001 | back << 5, // b.ne, to the first call
        END,
    ]);
    frame_of(0, &words)
}

fn measure(name: &'static str, callers: u64) {
    let round = || {
        let since = now();
        let ran = run_el0(callers, CALLS / FUNCTIONS, 0);
        let took = now() - since;
        assert!(ran == CALLS, "{ran} functions ran");
        took
    };
    (0..12).for_each(|_| {
        round();
    });
    let mut samples = Samples::begin(name);
    while !samples.is_full() {
        samples.add(round(), CALLS);
    }
    samples.tell();
}
