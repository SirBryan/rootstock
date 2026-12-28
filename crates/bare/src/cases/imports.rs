//! Calls from one library of macOS to others. A call goes by name to a stub of the library's own, which loads where the function
//! is from a table that the loader wrote and jumps there. The stubs that messages are sent by load the message's name before.
//! For comparison, the same functions called by name. And a program calls functions of a library, from which it is as far as the
//! loader put it at this start: with a translation file, a later start finds units that were made for another distance.
//!
//! Each function has one stub and one caller, and does next to nothing, so what is measured is the way to it.
use crate::cases::common::{END, PAGE, Program, RET, RUN, TEXT, branch, run_el0, write};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};

/// The functions, and as many stubs and callers: more than a CPU remembers the targets of.
const FUNCTIONS: u64 = 1 << 13;
/// Those that most parts call, few enough to be remembered.
const FEW: u64 = 1 << 10;
/// The calls of a sample.
const CALLS: u64 = 1 << 14;
/// The bytes from one stub to the next, and from one function to the next.
const APART: u64 = 32;
/// Pages with all stubs, and pages with all functions.
const PAGES: u64 = FUNCTIONS * APART / PAGE;
/// Where the functions are.
const ELSEWHERE: u64 = TEXT + RUN;
/// The same functions once more: macOS's libraries take over 4 GiB, so that many a call goes this far.
const FAR: u64 = ELSEWHERE + (5 << 29);
/// From one part's callers, and the stubs behind them, to the next one's.
const PART: u64 = 32 * PAGE;
/// The loader's table, and behind it the messages' names.
const TABLE: u64 = TEXT + 2 * RUN;
const NAMES: u64 = TABLE + 8 * FUNCTIONS;
/// The table of those far away.
const FAR_TABLE: u64 = NAMES + 8 * FUNCTIONS;
/// The table of a program whose libraries are somewhere else in each start.
const OWN_TABLE: u64 = FAR_TABLE + 8 * FUNCTIONS;
const TABLES_END: u64 = OWN_TABLE + 8 * FUNCTIONS;
/// Where those begin at the earliest, and how many pages further at most.
const MOVED: u64 = FAR + RUN;
const SLIDE: u64 = 1 << 12;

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
    /// The same where the functions are more than 2 GiB away, by libraries that all programs have.
    FarImport,
    /// The same by a program, from another distance in each start.
    Program,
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
    let table = match by {
        By::FarImport => FAR_TABLE,
        By::Program => OWN_TABLE,
        By::Name | By::Import | By::Message => TABLE,
    };
    let (name, place) = (NAMES + 8 * function, table + 8 * function);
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

/// How a program has a page of code: as its own, or as a library that all have.
type Map = fn(&Program, u64, u64);

/// Has the program run [`PAGES`] from `va` on, with `words` at each multiple of [`APART`], by its number.
fn code(program: &Program, map: Map, va: u64, words: impl Fn(u64) -> [u32; 8]) {
    let frames = fresh(PAGES);
    for n in 0..FUNCTIONS {
        write(frames + n * APART, &words(n));
    }
    run_pages(program, map, va, frames, PAGES);
}

/// Has the program run so many pages from `va` on.
fn run_pages(program: &Program, map: Map, va: u64, frames: u64, pages: u64) {
    for page in (0..pages * PAGE).step_by(PAGE as usize) {
        map(program, va + page, frames + page);
    }
}

extern "C" fn main() {
    let program = Program::new(1);
    let tables = (TABLES_END - TABLE).div_ceil(PAGE);
    let table = fresh(tables);
    // The counter runs on while a machine is set up, so no two starts are alike.
    let moved = MOVED + now() % SLIDE * PAGE;
    for (functions, pointers) in [
        (ELSEWHERE, 0),
        (FAR, FAR_TABLE - TABLE),
        (moved, OWN_TABLE - TABLE),
    ] {
        code(&program, Program::library, functions, |_| {
            let mut words = [0; 8];
            words[..FUNCTION.len()].copy_from_slice(&FUNCTION);
            words
        });
        for n in 0..FUNCTIONS {
            let to = functions + n * APART;
            write(table + pointers + 8 * n, &[to as u32, (to >> 32) as u32]);
        }
    }
    (0..FUNCTIONS).for_each(|n| write(table + NAMES - TABLE + 8 * n, &[n as u32, 1]));
    for page in (0..tables * PAGE).step_by(PAGE as usize) {
        program.data(TABLE + page, table + page);
    }
    program.go_first();

    for (part, name, by, functions) in [
        (0, "1024 functions, by name", By::Name, FEW),
        (1, "1024 functions, by stubs of imports", By::Import, FEW),
        (2, "1024 functions, by stubs of messages", By::Message, FEW),
        (
            3,
            "1024 far functions, by stubs of imports",
            By::FarImport,
            FEW,
        ),
        (
            4,
            "8192 functions, by stubs of imports",
            By::Import,
            FUNCTIONS,
        ),
        (
            5,
            "8192 far functions, by stubs of imports",
            By::FarImport,
            FUNCTIONS,
        ),
        (
            6,
            "1024 functions of moved libraries, by stubs of a program",
            By::Program,
            FEW,
        ),
    ] {
        let map = if by == By::FarImport {
            Program::library
        } else {
            Program::code
        };
        // Each part has callers and stubs of its own, as the last one's may be remembered.
        let callers = TEXT + part * PART;
        let stubs = callers + PART / 2;
        code(&program, map, stubs, |n| stub(by, stubs + n * APART, n));
        calls(&program, callers, by, stubs, functions);
        maintain!("ic ialluis");
        measure(name, callers, functions);
    }
}

/// Makes the program at `at`: it calls each of so many functions once, `x0` times, and says in `x0` how many ran.
fn calls(program: &Program, at: u64, by: By, stubs: u64, functions: u64) {
    const LOOP: u64 = 2;
    let pages = (4 * (LOOP + functions + 3)).div_ceil(PAGE);
    let frames = fresh(pages);
    let put = |n: u64, words: &[u32]| write(frames + 4 * n, words);
    put(
        0,
        &[
            0xaa00_03ea, // mov x10, x0
            0xd280_0000, // mov x0, #0
        ],
    );
    let first = if by == By::Name { ELSEWHERE } else { stubs };
    for n in 0..functions {
        // Far from that of the call before.
        let to = first + n * 389 % functions * APART;
        put(
            LOOP + n,
            &[branch(true, (to - at) as i64 - 4 * (LOOP + n) as i64)],
        );
    }
    let back = -(functions as i32 + 1) as u32 & 0x7_ffff;
    put(
        LOOP + functions,
        &[
            0xf100_054a,             // subs x10, x10, #1
            0x5400_0001 | back << 5, // b.ne, to the first call
            END,
        ],
    );
    run_pages(program, Program::code, at, frames, pages);
}

fn measure(name: &'static str, callers: u64, functions: u64) {
    let round = || {
        let since = now();
        let ran = run_el0(callers, CALLS / functions, 0);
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
