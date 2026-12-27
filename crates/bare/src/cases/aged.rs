//! A kernel takes the access flag off a few of the pages of a library that all programs share, now and then, to see which are
//! still in use: other pages each time. They stay as they are, and a program that comes to one of them has it again behind a fault.
//!
//! A machine that joins its translations has joined these to others in both directions, and may have a name for all pages of a table
//! together. Then it matters what it undoes for a page that nobody runs meanwhile, and what the others pay that never left.
use crate::cases::common::{
    DATA, END, Line, PAGE, Program, RET, RUN, TEXT, branch, together, write,
};
use crate::cases::{Samples, now};
use crate::cpu::{DONE as ENDS, SVC, enter, user};
use crate::mmu::{
    ACCESSED, Granule, MEMORY, READ_ONLY, TABLE, USER, climb, fresh, reach, settle, use_low,
};
use crate::psci::cpu_off;

const CPUS: usize = 4;
/// Of a library, in one table of the last level, and how many of them lose the flag at a time. macOS's were 337 and 8.3.
const PAGES: usize = 336;
const AGED: usize = 8;
/// So many times, and then each page of a library has lost it once. The last ones never do.
const TIMES: usize = PAGES / AGED - 1;
/// Those that are in no sample.
const WARM: usize = 3;
/// Pieces of code in a page. Each goes on to one in another page, and one comes to it.
const PIECES: usize = 32;
const COUNT: usize = PAGES * PIECES;
/// One for each way to go through one, as a page that has left the others doesn't come back to them.
const LIBRARIES: usize = 6;

const DRIVER: u64 = DATA + RUN;
/// For each time the first piece of each page that keeps its flag, then the very first alone, and then those of the pages that never
/// lose it.
const LISTS: u64 = DATA;
const KINDS: usize = TIMES + 2;
const FIRST: usize = TIMES;
const NEVER: usize = TIMES + 1;

/// Calls what is on the list at `x0`, up to a zero.
const CALLS: [u32; 5] = [
    0xf840_8402, // ldr x2, [x0], #8
    0xb400_0062, // cbz x2, over the next two
    0xd63f_0040, // blr x2
    branch(false, -12),
    END,
];

static PROGRAMS: [Line; CPUS] = [const { Line::new() }; CPUS];
static READY: Line = Line::new();
static STOP: Line = Line::new();
static DONE: Line = Line::new();

const fn library(which: usize) -> u64 {
    TEXT + which as u64 * RUN
}

const fn piece(which: usize, n: usize) -> u64 {
    library(which) + n as u64 * (PAGE / PIECES as u64)
}

const fn list(which: usize, time: usize) -> u64 {
    LISTS + (which * KINDS + time) as u64 * PAGE
}

/// All pieces come, one after the other, in no order that a CPU foretells.
const fn next(n: usize) -> usize {
    (n * 85 + 205) % COUNT
}

/// A piece returns, or goes on if `x1` isn't zero. The last one has nowhere to go.
const fn words(n: usize) -> [u32; 6] {
    let goes = if next(n) == 0 {
        RET
    } else {
        let by = piece(0, next(n)).wrapping_sub(piece(0, n) + 4 * 4);
        branch(false, by.cast_signed())
    };
    [
        0x9100_0463, // add x3, x3, #1
        0x8b03_0084, // add x4, x4, x3
        0xca04_0063, // eor x3, x3, x4
        0xb400_0041, // cbz x1, over the next
        goes,
        RET,
    ]
}

/// Calls what is on a list, and gives each page back that it misses. The number of those.
fn go(program: &Program, list: u64, on: bool) -> usize {
    let mut frame = user(DRIVER, list, on.into());
    let mut missed = 0;
    loop {
        enter(&mut frame);
        if frame.class() == SVC && frame.esr & 0xffff == ENDS {
            return missed;
        }
        let entry = program.entry(frame.far);
        // SAFETY: the entry of a page of the case's own.
        let value = unsafe { entry.read_volatile() };
        assert!(
            value & ACCESSED == 0,
            "the program stopped at {:x}",
            frame.elr
        );
        // SAFETY: as above.
        unsafe { entry.write_volatile(value | ACCESSED) };
        settle();
        missed += 1;
    }
}

/// Goes through all pieces of a library.
fn whole(program: &Program, which: usize, missed: usize) {
    let came = go(program, list(which, FIRST), true);
    assert!(came == missed, "{came} pages were missed");
}

/// Goes to each page that keeps its flag the `time`th time.
fn kept(program: &Program, which: usize, time: usize) {
    let came = go(program, list(which, time), false);
    assert!(came == 0, "a page went that was to stay");
}

/// The pages that lose their flag the `time`th time.
fn those(which: usize, time: usize) -> impl Iterator<Item = u64> {
    let pages = (time..PAGES).step_by(TIMES + 1);
    pages.map(move |page| piece(which, page * PIECES))
}

fn age(program: &Program, which: usize, time: usize) {
    for page in those(which, time) {
        let entry = program.entry(page);
        // SAFETY: the entry of a page of the case's own.
        let value = unsafe { entry.read_volatile() };
        // SAFETY: as above.
        unsafe { entry.write_volatile(value & !ACCESSED) };
    }
    settle();
    for page in those(which, time) {
        let named = page >> 12 & ((1 << 44) - 1);
        // SAFETY: drops what the CPUs remember of tables, which changes no contents.
        unsafe { core::arch::asm!("tlbi vaale1is, {}", in(reg) named) };
    }
    settle();
}

/// One of the steps that belong together is measured: the pages lose their flags, a program goes to the others, and then through all.
fn part(name: &'static str, times: usize, step: usize, program: &Program, which: usize) {
    whole(program, which, 0);
    whole(program, which, 0);
    let mut samples = None;
    for time in 0..TIMES {
        if time == WARM {
            samples = Some(Samples::begin(name));
        }
        let mut at = [0; 4];
        at[0] = now();
        age(program, which, time);
        at[1] = now();
        kept(program, which, time);
        at[2] = now();
        whole(program, which, AGED);
        at[3] = now();
        // The links that are left out as a page is there for the first time.
        whole(program, which, 0);
        if let Some(samples) = &mut samples {
            samples.add(at[step + 1] - at[step], times as u64);
        }
    }
    if let Some(samples) = samples {
        samples.tell();
    }
}

fn all(program: &Program, first: usize, names: [&'static str; 5]) {
    let [still, ran, lose, stay, come] = names;
    whole(program, first, 0);
    for (name, on) in [(still, false), (ran, true)] {
        let once = || {
            let since = now();
            if on {
                whole(program, first, 0);
            } else {
                kept(program, first, 0);
            }
            now() - since
        };
        once();
        once();
        let mut samples = Samples::begin(name);
        for _ in 0..TIMES {
            samples.add(once(), 1);
        }
        samples.tell();
    }
    part(lose, AGED, 0, program, first);
    part(stay, 1, 1, program, first + 1);
    part(come, 1, 2, program, first + 2);
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// By the first vCPU, as it alone takes memory.
fn get_ready() -> Program {
    let first = Program::new(1);
    let driver = fresh(1);
    write(driver, &CALLS);
    let mut lists = [[0; KINDS]; LIBRARIES];
    for (which, lists) in lists.iter_mut().enumerate() {
        for page in 0..PAGES {
            let frame = fresh(1);
            for n in 0..PIECES {
                let at = frame + n as u64 * (PAGE / PIECES as u64);
                write(at, &words(page * PIECES + n));
            }
            // For every ASID, so not of this program alone.
            let value = frame | MEMORY | USER | READ_ONLY | TABLE;
            let entry = first.entry(piece(which, page * PIECES));
            // SAFETY: an entry of a table of the case's own.
            unsafe { entry.write_volatile(value) };
        }
        for (time, frame) in lists.iter_mut().enumerate() {
            *frame = fresh(1);
            let is_in = |page: &usize| match time {
                FIRST => *page == 0,
                NEVER => page % (TIMES + 1) == TIMES,
                _ => page % (TIMES + 1) != time,
            };
            for (n, page) in (0..PAGES).filter(is_in).enumerate() {
                // SAFETY: a frame of the case's own. The word behind the last one stays zero.
                unsafe {
                    reach::<u64>(*frame + n as u64 * 8).write_volatile(piece(which, page * PIECES))
                };
            }
        }
    }
    settle();
    for (cpu, line) in PROGRAMS.iter().enumerate() {
        let program = Program::new(cpu as u64 + 1);
        program.code(DRIVER, driver);
        for (which, lists) in lists.iter().enumerate() {
            program.share(library(which), &first);
            for (time, &frame) in lists.iter().enumerate() {
                program.data(list(which, time), frame);
            }
        }
        line.set(program.root());
    }
    maintain!("ic ialluis");
    first
}

extern "C" fn main() {
    // The entries of the libraries are the same for all.
    let program = get_ready();
    use_low(PROGRAMS[0].get());
    all(
        &program,
        0,
        [
            "a program calls into 328 pages",
            "it goes through all of 336 pages, 32 times each",
            "8 of these lose their access flag, for each",
            "then it calls into the 328 others",
            "then it goes through all, and misses 8",
        ],
    );
    together(CPUS as u64);
    READY.wait_for(|ready| ready == CPUS as u64 - 1);
    all(
        &program,
        LIBRARIES / 2,
        [
            "beside 3 others: a program calls into 328 pages",
            "beside 3 others: it goes through all of 336 pages, 32 times each",
            "beside 3 others: 8 of these lose their access flag, for each",
            "beside 3 others: then it calls into the 328 others",
            "beside 3 others: then it goes through all, and misses 8",
        ],
    );
    STOP.set(1);
    DONE.wait_for(|done| done == CPUS as u64 - 1);
}

/// Calls into pages of the libraries that never lose the flag, all the time.
pub(crate) fn other(cpu: usize) -> ! {
    use_low(PROGRAMS[cpu].get());
    let run = || {
        for which in LIBRARIES / 2..LIBRARIES {
            let mut frame = user(DRIVER, list(which, NEVER), 0);
            enter(&mut frame);
            assert!(
                frame.class() == SVC && frame.esr & 0xffff == ENDS,
                "a page went that was to stay"
            );
        }
    };
    run();
    READY.add(1);
    while STOP.get() == 0 {
        run();
    }
    DONE.add(1);
    cpu_off()
}
