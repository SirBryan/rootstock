//! A kernel takes the access flag off a few of the pages of a library that all programs share, now and then, to see which are
//! still in use: other pages each time. They stay as they are, and a program that comes to one of them has it again behind a fault.
//!
//! A machine that joins its translations has joined these to others in both directions, and may have a name for all pages of a table
//! together. Then it matters what it undoes for a page that nobody runs meanwhile, and what the others pay that never left.
//! And once all pages have been away, some at a time, a program goes on as fast as before only if they are joined again.
//!
//! At last half of a library loses the flag, while the others write code of their own, each to its page, and run it: they have nothing to
//! do with the library, but may have to wait for whoever parts its pages. One of these is what thousands of places in the others go
//! through, as a program's do through the function that sends messages.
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
/// Behind them those of which half loses the flag, each once.
const HALVED: usize = 8;
/// The last one, which two programs have by tables of their own.
const TWICE: usize = LIBRARIES + HALVED;
/// Which pages one of the two lacks: those that would lose the flag this time. The one that all others go through is not among them.
const LACKS: usize = 3;

const DRIVER: u64 = DATA + RUN;
/// For each time the first piece of each page that keeps its flag, then the very first alone, and then those of the pages that never
/// lose it, and every second page.
const LISTS: u64 = DATA;
const KINDS: usize = TIMES + 3;
const FIRST: usize = TIMES;
const NEVER: usize = TIMES + 1;
const ODD: usize = TIMES + 2;
/// A page that a vCPU writes code to, and a list with that alone.
const OWN: u64 = DATA + 2 * RUN;
const OWN_LIST: u64 = OWN + RUN;

/// Calls what is on the list at `x0`, up to a zero.
const CALLS: [u32; 5] = [
    0xf840_8402, // ldr x2, [x0], #8
    0xb400_0062, // cbz x2, over the next two
    0xd63f_0040, // blr x2
    branch(false, -12),
    END,
];

/// One for each vCPU, and one that takes turns with the first one's.
static PROGRAMS: [Line; CPUS + 1] = [const { Line::new() }; CPUS + 1];
/// Where each has the memory of its [`OWN`] page.
static OWNS: [Line; CPUS + 1] = [const { Line::new() }; CPUS + 1];
static READY: Line = Line::new();
static STOP: Line = Line::new();
static DONE: Line = Line::new();
/// The others have written a page and run it so many times, which took so many ticks in all, and one of them at most.
static WRITTEN: Line = Line::new();
static TOOK: Line = Line::new();
static LONGEST: Line = Line::new();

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

/// Where the pieces of a halved library go through on their way to the next: it is in the first page, which loses the flag.
const THROUGH: u64 = 0x100;

/// As [`words`], by [`THROUGH`], where the next one's address is in `x9`.
fn words_through(which: usize, n: usize) -> [u32; 9] {
    let to = piece(which, next(n));
    let half = |at: u32| ((to >> (16 * at)) as u32 & 0xffff) << 5 | at << 21 | 9;
    let on = if next(n) == 0 {
        RET
    } else {
        0xd280_0000 | half(0) // mov x9, #
    };
    let by = (library(which) + THROUGH).wrapping_sub(piece(which, n) + 7 * 4);
    [
        0x9100_0463, // add x3, x3, #1
        0x8b03_0084, // add x4, x4, x3
        0xca04_0063, // eor x3, x3, x4
        0xb400_00a1, // cbz x1, to the last
        on,
        0xf280_0000 | half(1), // movk x9, #, lsl #16
        0xf280_0000 | half(2), // movk x9, #, lsl #32
        branch(false, by.cast_signed()),
        RET,
    ]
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
fn those(which: usize, time: usize) -> impl Iterator<Item = u64> + Clone {
    let pages = (time..PAGES).step_by(TIMES + 1);
    pages.map(move |page| piece(which, page * PIECES))
}

/// As a `TLBI` for a range has it.
const fn page_of(at: u64) -> u64 {
    at >> 14 & ((1 << 37) - 1)
}

fn age(program: &Program, those: impl Iterator<Item = u64> + Clone) {
    for page in those.clone() {
        let entry = program.entry(page);
        // SAFETY: the entry of a page of the case's own.
        let value = unsafe { entry.read_volatile() };
        // SAFETY: as above.
        unsafe { entry.write_volatile(value & !ACCESSED) };
    }
    settle();
    for page in those {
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
        age(program, those(which, time));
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

/// Goes through a library that stays as it is.
fn quiet(program: &Program, which: usize, names: [&'static str; 3]) {
    let goes = [(false, false), (true, false), (false, true)];
    whole(program, which, 0);
    for (name, (on, named)) in names.into_iter().zip(goes) {
        let once = || {
            if named {
                // The kernel comes back from a program that has something else there.
                let range = 2 << 46 | 1 << 44 | (PAGES as u64 / 64) << 39 | page_of(library(which));
                maintain!(".arch_extension tlb-rmi\ntlbi rvaae1", range);
            }
            let since = now();
            if on {
                whole(program, which, 0);
            } else {
                kept(program, which, 0);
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
}

fn all(program: &Program, first: usize, names: [&'static str; 9]) {
    let [still, ran, back, lose, stay, come, worn @ ..] = names;
    quiet(program, first, [still, ran, back]);
    part(lose, AGED, 0, program, first);
    part(stay, 1, 1, program, first + 1);
    part(come, 1, 2, program, first + 2);
    // By now all but a few of its pages have lost the flag once, some at a time.
    quiet(program, first, worn);
}

/// A kernel has taken pages away, and one of two programs gets them back. The other one never does, and they take turns.
fn turns(program: &Program, [has, lacks]: &[Program; 2]) {
    whole(program, TWICE, 0);
    age(program, those(TWICE, LACKS));
    for page in 0..PAGES {
        let at = piece(TWICE, page * PIECES);
        // SAFETY: an entry of a table of the case's own.
        let value = unsafe { program.entry(at).read_volatile() };
        // SAFETY: as above.
        unsafe { lacks.entry(at).write_volatile(value) };
    }
    settle();
    let mut samples = [
        Samples::begin(
            "two programs take turns, and one lacks 8 of 336 pages: it calls into its 328",
        ),
        Samples::beside("- and the other one goes through all, 32 times each"),
    ];
    let mut missed = AGED;
    for time in 0.. {
        let since = now();
        lacks.go();
        kept(lacks, TWICE, LACKS);
        let between = now();
        has.go();
        whole(program, TWICE, missed);
        let end = now();
        missed = 0;
        if time < WARM {
            continue;
        }
        samples[0].add(between - since, 1);
        samples[1].add(end - between, 1);
        if samples[1].is_full() {
            break;
        }
    }
    samples.into_iter().for_each(Samples::tell);
}

/// What the others pay for each page while this goes on, and at most for one, which they were at then or began. And what it takes itself.
fn beside(act: impl FnOnce()) -> [(u64, u64); 3] {
    for line in [&WRITTEN, &TOOK, &LONGEST] {
        line.set(0);
    }
    let since = now();
    act();
    let took = now() - since;
    let written = WRITTEN.get();
    WRITTEN.wait_for(|now| now >= written + 2 * (CPUS as u64 - 1));
    [(took, 1), (TOOK.get(), WRITTEN.get()), (LONGEST.get(), 1)]
}

/// Half of a library loses the flag, and the program goes to the other half.
fn halve(program: &Program) {
    let mut alone = [
        Samples::begin("3 write code, and the program does nothing for 5 ms"),
        Samples::beside("- a page that one of the 3 writes and runs"),
        Samples::beside("- the longest that one of the 3 took for one"),
    ];
    let hz = read!("cntfrq_el0");
    for _ in 0..HALVED {
        let took = beside(|| {
            let since = now();
            while now() - since < hz / 200 {
                core::hint::spin_loop();
            }
        });
        alone
            .iter_mut()
            .zip(took)
            .for_each(|(samples, (took, times))| samples.add(took, times));
    }
    alone.into_iter().for_each(Samples::tell);
    let mut samples = [
        Samples::begin("beside 3 that write code: a program calls into the other 168 of 336 pages"),
        Samples::beside("- a page that one of the 3 writes and runs meanwhile"),
        Samples::beside("- the longest that one of them took for it"),
    ];
    for which in LIBRARIES..LIBRARIES + HALVED {
        whole(program, which, 0);
        whole(program, which, 0);
        whole(program, which, 0);
        let half = (0..PAGES).step_by(2);
        age(program, half.map(|page| piece(which, page * PIECES)));
        let took = beside(|| kept(program, which, ODD));
        samples
            .iter_mut()
            .zip(took)
            .for_each(|(samples, (took, times))| samples.add(took, times));
    }
    samples.into_iter().for_each(Samples::tell);
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// By the first vCPU, as it alone takes memory. What has the tables of the libraries, and the two programs that take turns.
fn get_ready() -> (Program, [Program; 2]) {
    let first = Program::new(1);
    let driver = fresh(1);
    write(driver, &CALLS);
    let mut lists = [[0; KINDS]; TWICE + 1];
    for (which, lists) in lists.iter_mut().enumerate() {
        for page in 0..PAGES {
            let frame = fresh(1);
            for n in 0..PIECES {
                let at = frame + n as u64 * (PAGE / PIECES as u64);
                if which < LIBRARIES {
                    write(at, &words(page * PIECES + n));
                } else {
                    write(at, &words_through(which, page * PIECES + n));
                }
            }
            if which >= LIBRARIES && page == 0 {
                write(frame + THROUGH, &[0xd61f_0120]); // br x9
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
                ODD => page % 2 == 1,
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
    let mut turns = [first; 2];
    for (cpu, line) in PROGRAMS.iter().enumerate() {
        let program = Program::new(cpu as u64 + 1);
        program.code(DRIVER, driver);
        for (which, lists) in lists.iter().enumerate() {
            if (cpu, which) != (CPUS, TWICE) {
                program.share(library(which), &first);
            }
            for (time, &frame) in lists.iter().enumerate() {
                program.data(list(which, time), frame);
            }
        }
        let own = fresh(2);
        program.both(OWN, own);
        program.data(OWN_LIST, own + PAGE);
        // SAFETY: a frame of the case's own. The word behind stays zero.
        unsafe { reach::<u64>(own + PAGE).write_volatile(OWN) };
        OWNS[cpu].set(own);
        line.set(program.root());
        if let Some(turn) = turns.get_mut(cpu / CPUS).filter(|_| cpu % CPUS == 0) {
            *turn = program;
        }
    }
    maintain!("ic ialluis");
    (first, turns)
}

extern "C" fn main() {
    // The entries of the libraries are the same for all.
    let (program, two) = get_ready();
    use_low(PROGRAMS[0].get());
    all(
        &program,
        0,
        [
            "a program calls into 328 pages",
            "it goes through all of 336 pages, 32 times each",
            "a TLBI names all 336, and then it calls into the 328",
            "8 of these lose their access flag, for each",
            "then it calls into the 328 others",
            "then it goes through all, and misses 8",
            "once each has lost it: it calls into 328",
            "once each has lost it: it goes through all of 336, 32 times each",
            "once each has lost it: a TLBI names all 336, and then it calls into the 328",
        ],
    );
    turns(&program, &two);
    together(CPUS as u64);
    READY.wait_for(|ready| ready == CPUS as u64 - 1);
    all(
        &program,
        LIBRARIES / 2,
        [
            "beside 3 others: a program calls into 328 pages",
            "beside 3 others: it goes through all of 336 pages, 32 times each",
            "beside 3 others: a TLBI names all 336, and then it calls into the 328",
            "beside 3 others: 8 of these lose their access flag, for each",
            "beside 3 others: then it calls into the 328 others",
            "beside 3 others: then it goes through all, and misses 8",
            "beside 3 others, once each has lost it: it calls into 328",
            "beside 3 others, once each has lost it: it goes through all of 336, 32 times each",
            "beside 3 others, once each has lost it: a TLBI names all 336, and then it calls into the 328",
        ],
    );
    STOP.set(1);
    READY.wait_for(|ready| ready == 2 * (CPUS as u64 - 1));
    halve(&program);
    STOP.set(2);
    DONE.wait_for(|done| done == CPUS as u64 - 1);
}

/// Calls into pages of the libraries that never lose the flag, all the time, and then writes code.
pub(crate) fn other(cpu: usize) -> ! {
    use_low(PROGRAMS[cpu].get());
    let go = |list| {
        let mut frame = user(DRIVER, list, 0);
        enter(&mut frame);
        assert!(
            frame.class() == SVC && frame.esr & 0xffff == ENDS,
            "a page went that was to stay"
        );
    };
    let run = || (LIBRARIES / 2..LIBRARIES).for_each(|which| go(list(which, NEVER)));
    run();
    READY.add(1);
    while STOP.get() == 0 {
        run();
    }
    let own = OWNS[cpu].get();
    READY.add(1);
    let mut number = 0;
    while STOP.get() == 1 {
        let since = now();
        number = (number + 1) % (1 << 16);
        write(own, &[0xd280_0009 | number << 5, RET]); // mov x9, #number
        maintain!("dc cvau", reach::<u8>(own) as u64);
        maintain!("ic ivau", reach::<u8>(own) as u64);
        settle();
        go(OWN_LIST);
        let took = now() - since;
        TOOK.add(took);
        LONGEST.most(took);
        WRITTEN.add(1);
    }
    DONE.add(1);
    cpu_off()
}
