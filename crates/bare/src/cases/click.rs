//! What four vCPUs of a desktop do during a click on a menu, and while a large program opens. One long chain of work is on
//! the first, and pieces of lighter work beside it that it hands to the others.
//!
//! The chain is steps. In each a program calls through its libraries and then the kernel, which runs through its own
//! code. Between them come what kernels do meanwhile, each so often as the desktop's: a page of the program goes and is
//! mapped again when the program misses it, the timer is put off, another program has the vCPU, work goes to a vCPU that
//! sleeps. Now and then the vCPU goes to a program that has other libraries at the same addresses, and soon back. The
//! kernel has its own vCPU forget them all by one `TLBI` for a range each time, and several hundred pieces of code are
//! run again behind it, unchanged.
//!
//! What the CPU meets there is as in a desktop's menus, by its counters on a Zen 4, for 1,000 of x86's instructions. In programs 67 lines of
//! code aren't in L1 (the desktop has 71), 26 aren't in L2 (22), and 6 guesses are wrong (5); in 42 to 54 % of the cycles the oldest
//! instruction waits for a load (52), and 53 to 63 % of the places for new ones are empty (58). In the kernel and the monitor it is 60 lines
//! (54 to 65), 11 to 22 (12 to 21), and 44 to 64 % (54). The numbers below that say how much code and data there is were chosen by that.
//!
//! While a window is dragged ([`drag`]) the chain goes from thread to thread: an interrupt of the pointer's wakes one, which works for a
//! moment and wakes the next, on another vCPU and in another program. What counts there is the time from the interrupt to the end of the
//! last one's work, and `--counts` says which parts of the monitor's are in it.
//!
//! The other two time all of that, and then with one thing left out at a time. So the difference between two monitors has its
//! cause where it goes away.
use core::arch::asm;
use core::array::from_fn;
use core::cell::UnsafeCell;
use core::hint::{black_box, spin_loop};
use core::ops::Range;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};

use crate::cases::{Samples, now};
use crate::cpu::{Frame, SVC, enter, user};
use crate::gic::{self, NONE, VIRTUAL, acknowledge, end, send};
use crate::mmu::{
    Granule, MEMORY, NOT_GLOBAL, READ_ONLY, SHARED, TABLE, Tables, USER, VALID, climb, fresh,
    reach, use_low,
};

const CPUS: usize = 4;
/// The steps of the first vCPU's chain, and of a piece of work beside it.
const STEPS: u64 = 1_400;
const PIECE: u64 = 9;
/// How many steps lie between two times that the first vCPU waits for all others.
const ANSWER: u64 = 100;
/// The steps in a program that the vCPU comes back from.
const THERE: u64 = 3;

/// How many steps lie between two of each, or 0 for never.
#[derive(Clone, Copy)]
struct Way {
    /// To the program with other libraries and back: of the first vCPU, and of each other.
    libraries: u64,
    libraries_beside: u64,
    /// To one of the other programs.
    programs: u64,
    /// And back to the first one a few steps later, whose threads are on all vCPUs then. Else round all of them.
    back: bool,
    /// All of a program's own code goes, by its addresses, and is mapped as before.
    range: u64,
    /// One page of that goes.
    code: u64,
    /// One of its data.
    data: u64,
    timer: u64,
    /// A piece of work is given to one of the others, which sleep without any.
    beside: u64,
    /// The kernel's functions that a step calls.
    kernel: u64,
    /// Nothing of what it needs is in the CPU's caches as it begins, as after some seconds of rest.
    cold: bool,
}
/// As in a desktop's click.
const CLICK: Way = Way {
    libraries: STEPS / 2,
    libraries_beside: 0,
    programs: 40,
    back: false,
    range: 0,
    code: 40,
    data: 8,
    timer: 2,
    beside: 12,
    kernel: KERNEL_CALLS,
    cold: true,
};
/// As a large program starts: its threads are on all vCPUs, and its own code comes page by page.
const OPENING: Way = Way {
    libraries: 0,
    libraries_beside: 0,
    programs: 40,
    back: true,
    range: 240,
    code: 4,
    data: 36,
    timer: 4,
    beside: 3,
    kernel: KERNEL_CALLS,
    cold: false,
};
const NOTHING: Way = Way {
    libraries: 0,
    libraries_beside: 0,
    programs: 0,
    back: false,
    range: 0,
    code: 0,
    data: 0,
    timer: 0,
    beside: 0,
    kernel: KERNEL_CALLS,
    cold: true,
};

/// A way to time, with the names of how long the chain takes, how much of that its vCPU runs, and how much the others
/// do, all three together.
macro_rules! way {
    ($name:literal, $way:expr) => {
        (
            [
                $name,
                concat!($name, ", the first vCPU ran"),
                concat!($name, ", the others ran"),
            ],
            $way,
        )
    };
}
type Named = ([&'static str; 3], Way);
const CLICKS: &[Named] = &[
    way!("twice to other libraries", CLICK),
    way!(
        "never",
        Way {
            libraries: 0,
            ..CLICK
        }
    ),
    way!(
        "once",
        Way {
            libraries: STEPS,
            ..CLICK
        }
    ),
    way!(
        "4 times",
        Way {
            libraries: STEPS / 4,
            ..CLICK
        }
    ),
    way!(
        "8 times",
        Way {
            libraries: STEPS / 8,
            ..CLICK
        }
    ),
    way!(
        "never, but 4 times beside the chain",
        Way {
            libraries: 0,
            libraries_beside: 262,
            ..CLICK
        }
    ),
    way!(
        "never, warm",
        Way {
            libraries: 0,
            cold: false,
            ..CLICK
        }
    ),
    way!(
        "never, no page of code goes",
        Way {
            libraries: 0,
            code: 0,
            ..CLICK
        }
    ),
    way!(
        "never, no page of data goes",
        Way {
            libraries: 0,
            data: 0,
            ..CLICK
        }
    ),
    way!(
        "never, one program",
        Way {
            libraries: 0,
            programs: 0,
            ..CLICK
        }
    ),
    way!(
        "never, nothing beside",
        Way {
            beside: 0,
            libraries: 0,
            ..CLICK
        }
    ),
    way!("calls alone", NOTHING),
];
const OPENINGS: &[Named] = &[
    way!("all", OPENING),
    way!("no page of code goes", Way { code: 0, ..OPENING }),
    way!(
        "no range goes",
        Way {
            range: 0,
            ..OPENING
        }
    ),
    way!(
        "one program",
        Way {
            programs: 0,
            ..OPENING
        }
    ),
    way!(
        "nothing beside",
        Way {
            beside: 0,
            ..OPENING
        }
    ),
    way!("calls alone", NOTHING),
];
/// All ways, of which the three cases are parts.
fn named(way: usize) -> &'static Named {
    if way == HANDS_AT {
        return &HANDED_ON;
    }
    CLICKS
        .get(way)
        .unwrap_or_else(|| &OPENINGS[way - CLICKS.len()])
}
const WARM: usize = 2;
const ROUNDS: usize = 9;

const PAGE: u64 = 1 << 14;
/// What a table of the last level is for.
const PART: u64 = 1 << 25;
/// Each program's own code, data, and what all have of the list of calls.
const OWN: u64 = 0x1_0000_0000;
const HEAP: u64 = OWN + 8 * PART;
/// The rings of the vCPUs, all in the first table of the data.
const RINGS: u64 = HEAP + 64 * PAGE;
const LIST: u64 = OWN + 16 * PART;
/// The libraries: so many tables, each with so many groups of two pages, one with code that calls and one that is called.
/// The pages of a group came at the same time, and those of two groups did not.
const LIBRARIES: u64 = 0x10_0000_0000;
const TABLES: u64 = 192;
const GROUPS: u64 = 4;
const ALL: u64 = TABLES * GROUPS;
const LISTED: u64 = ALL * (CALLERS + 1);
/// The other program has so many tables with the first group.
const OTHERS: u64 = 64;
/// Programs that run, the one among them that has other libraries, and those that ran once and sleep.
const RUNNING: usize = 6;
const OTHER: usize = 1;
const ASLEEP: usize = 150;
const CALLS: u64 = 4;
/// So many of them are others than in the step before.
const NEW: u64 = 2;

/// The kernel's functions, the bytes from one to the next, and how many a step calls.
const FUNCTIONS: u64 = 1280;
const APART: u64 = 256;
const KERNEL_CALLS: u64 = 200;
/// The memory that it reads, a word for each call: more than any CPU has caches for. Most words are of its first part, and one of
/// so many calls is anywhere.
const DATA: u64 = 64 << 20;
const NEAR: u64 = 256 << 10;
const FAR_CALLS: u64 = 64;

/// `add x1, x1, x2`; `eor x2, x2, x1, lsl #3`; `ldr x3, [x21, #...]`; `str x3, [x21, #...]`.
const WORK: [u32; 4] = [0x8b02_0021, 0xca01_0c42, 0xf940_02a3, 0xf900_02a3];
const RET: u32 = 0xd65f_03c0;
const RET_X23: u32 = 0xd65f_02e0;
const X23_IS_X30: u32 = 0xaa1e_03f7;
/// `subs w10, w10, #1`
const COUNT: u32 = 0x7100_054a;
/// `ldr x9, [x19], #8`; `blr x9`; `subs x20, x20, #1`; `b.ne` to the first; `ldr x9, [x22]`
const DRIVER: [u32; 5] = [
    0xf840_8669,
    0xd63f_0120,
    0xf100_0694,
    0x54ff_ffa1,
    0xf940_02c9,
];
const SVC_0: u32 = 0xd400_0001;
/// The instructions of a function, which one in so many goes through so often: the CPU can't know which.
const BODY: usize = 28;
const LOOPS: u64 = 4;
const TURNS: u32 = 10;
/// `ldr x24, [x24]`: from one line to the next of a long ring that has no order to see. Each function has so many of them.
const FOLLOW: u32 = 0xf940_0318;
const FOLLOWS: usize = 1;
/// The lines of each vCPU's ring.
const RING: u64 = 1 << 10;
/// So many functions are on a page that calls, each with the calls of so many others; and on one that is called.
const CALLERS: u64 = 14;
const INNER: u64 = 24;
const CALLED: u64 = 90;
/// The words from one function to the next, of those that call and of the others.
const LONG: [u64; 2] = [64, 40];

#[derive(Clone, Copy)]
struct Program {
    /// TTBR0_EL1, with the ASID.
    root: u64,
    /// For each vCPU, the entries of the page of data and of the page of code that go.
    heap: [(u64, u64); CPUS],
    code: [(u64, u64); CPUS],
}
struct World {
    programs: [Program; RUNNING + ASLEEP],
    empty: u64,
    functions: u64,
    /// The memory that the kernel reads.
    data: u64,
}
struct Shared(UnsafeCell<World>);
// SAFETY: the first vCPU writes it before it starts the others, and nobody after that.
unsafe impl Sync for Shared {}
static WORLD: Shared = Shared(UnsafeCell::new(World {
    programs: [Program {
        root: 0,
        heap: [(0, 0); CPUS],
        code: [(0, 0); CPUS],
    }; RUNNING + ASLEEP],
    empty: 0,
    functions: 0,
    data: 0,
}));

#[repr(align(128))]
struct Line(AtomicU64);
/// The pieces of work that each vCPU was given and has done, and the time that it slept: twice that, and one more while it
/// sleeps, without the time at which that began. So one store changes both.
static GIVEN: [Line; CPUS] = [const { Line(AtomicU64::new(0)) }; CPUS];
static DONE: [Line; CPUS] = [const { Line(AtomicU64::new(0)) }; CPUS];
static SLEPT: [Line; CPUS] = [const { Line(AtomicU64::new(0)) }; CPUS];
/// Where one of the kernel's functions is. No two are a multiple of 256 KiB apart: those would have one place in a table of
/// 65,536 entries that goes by the address, which is the subject of another case.
fn function(n: u64) -> u64 {
    n * APART + n / 1024 * 32
}
/// Which way it goes now.
static WAY: AtomicUsize = AtomicUsize::new(0);

const WORKS: u64 = 8;
const IS_DONE: u64 = 9;
const FAR: u64 = 1 << 30;

/// How long a vCPU has slept by `now`, in all.
fn slept(cpu: usize, now: u64) -> u64 {
    let slept = SLEPT[cpu].0.load(SeqCst);
    let now = if slept & 1 == 0 { 0 } else { now };
    (slept >> 1).wrapping_add(now) << 1 >> 1
}

fn world() -> &'static World {
    // SAFETY: nobody writes it any more.
    unsafe { &*WORLD.0.get() }
}

/// Puts everything else out of the CPU's caches.
fn empty_caches() {
    for at in (0..DATA).step_by(64) {
        // SAFETY: memory of ours.
        black_box(unsafe { ((world().data + at) as *const u64).read_volatile() });
    }
}

fn write(at: u64, value: u64) {
    // SAFETY: memory of ours by its address in the high half.
    unsafe { (at as *mut u64).write_volatile(value) };
}

fn put(physical: u64, words: impl Iterator<Item = u32>) {
    for (at, word) in (physical..).step_by(4).zip(words) {
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(at).write_volatile(word) };
    }
}

fn branch_and_link(from: u64, to: u64) -> u32 {
    0x9400_0000 | (to.wrapping_sub(from) / 4) as u32 & 0x3ff_ffff
}

/// What each function of a library does, by its number.
fn body(seed: u64, number: u64) -> impl Iterator<Item = u32> {
    let work = (0..BODY as u32).map(move |n| {
        let kind = WORK[n as usize % 4];
        let slot = (n * 13 + seed as u32 * 7) % 512;
        if n % 4 == 2 && n as usize / 4 < FOLLOWS {
            FOLLOW
        } else if n % 4 < 2 {
            kind
        } else {
            kind | slot << 10
        }
    });
    let back = 0x5400_0001 | ((-(BODY as i32 + 1)) as u32 & 0x7_ffff) << 5;
    let turns = if number.is_multiple_of(LOOPS) {
        TURNS
    } else {
        1
    };
    [0x5280_000a | turns << 5]
        .into_iter()
        .chain(work)
        .chain([COUNT, back])
}

/// The pages of a group: the one that calls and the one that is called. The groups are numbered through all tables first.
fn pages(group: u64) -> [u64; 2] {
    let table = group % TABLES;
    let first = (table * 37 + group / TABLES * 211) % 1000;
    [first, first + 1000].map(|page| LIBRARIES + table * PART + page * PAGE)
}
/// Where in its page a function is. The pages begin with theirs at different places, so that few share one in a table that
/// goes by the address.
fn inside(group: u64, long: u64, function: u64) -> u64 {
    (group * 7 % 61 + function * long) * 4
}

pub(crate) fn click() -> ! {
    climb(Granule::K16, {
        extern "C" fn main() {
            time(0..CLICKS.len());
        }
        main
    })
}

pub(crate) fn opening() -> ! {
    climb(Granule::K16, {
        extern "C" fn main() {
            time(CLICKS.len()..CLICKS.len() + OPENINGS.len());
        }
        main
    })
}

fn now_and_then(steps: u64, each: u64) -> bool {
    steps.checked_rem(each) == Some(0)
}

const LIBRARY: u64 = MEMORY | USER | READ_ONLY | SHARED;

/// The tables of one set of libraries, for all programs that have it: its first so many groups.
fn libraries(count: u64) -> Tables {
    let tables = Tables::new(Granule::K16);
    for group in 0..count {
        let [caller, called] = pages(group);
        // In the next table, if that has any.
        let next = if (group + 1) % TABLES == 0 || group + 1 == count {
            group
        } else {
            group + 1
        };
        let frame = fresh(1);
        for function in 0..CALLERS {
            let at = inside(group, LONG[0], function);
            // Behind the first word and the loop.
            let calls = caller + at + 4 * (1 + BODY as u64 + 3);
            let inner = (0..INNER).map(|n| {
                let to = if n < INNER - 4 { group } else { next };
                let to = pages(to)[1] + inside(to, LONG[1], (function * INNER + n) % CALLED);
                branch_and_link(calls + 4 * n, to)
            });
            let words = [X23_IS_X30].into_iter().chain(body(at, group + function));
            put(frame + at, words.chain(inner).chain([RET_X23]));
        }
        tables.map(caller, 3, frame, LIBRARY);
        let frame = fresh(1);
        for function in 0..CALLED {
            let at = inside(group, LONG[1], function);
            put(frame + at, body(at, group * 5 + function).chain([RET]));
        }
        tables.map(called, 3, frame, LIBRARY);
    }
    tables
}

/// Has the groups come one after the other, so that no vCPU ever finds two of them together for the first time.
fn come_apart(libraries: &Tables, own: &mut Vcpu) {
    for shown in 0..=GROUPS {
        for group in 0..ALL {
            for page in pages(group) {
                let place = libraries.place(page, 3);
                let is_shown = shown == GROUPS || group / TABLES == shown;
                // SAFETY: an entry of a table of ours.
                let entry = unsafe { place.read_volatile() } & !VALID;
                write(place as u64, entry | u64::from(is_shown));
            }
        }
        maintain!("tlbi vmalle1is");
        if shown < GROUPS {
            own.call(shown * TABLES, TABLES);
        }
    }
}

/// Each line of a ring has the address of the next one.
fn rings() -> u64 {
    let frames = fresh(CPUS as u64 * RING * 64 / PAGE);
    for n in 0..CPUS as u64 * RING {
        let (cpu, line) = (n / RING, n % RING);
        // Through all of them, as RING is a power of two.
        let next = (line * 1_664_525 + 1_013_904_223) % RING;
        let to = RINGS + (cpu * RING + next) * 64;
        write(reach::<u64>(frames + n * 64) as u64, to);
    }
    frames
}

fn program(number: usize, libraries: &Tables, [list, rings]: [u64; 2]) -> Program {
    let tables = Tables::new(Granule::K16);
    let own = MEMORY | USER | NOT_GLOBAL;
    let driver = fresh(1);
    tables.map(OWN, 3, driver, own | READ_ONLY);
    let mut its = Program {
        root: tables.root | (1 + number as u64) << 48,
        heap: [(0, 0); CPUS],
        code: [(0, 0); CPUS],
    };
    let running = number < RUNNING;
    for cpu in 0..if running { CPUS as u64 } else { 1 } {
        // Each vCPU has a driver of its own, for the page of code that goes.
        let hot = OWN + PAGE * (1 + cpu);
        let at = OWN + 64 * cpu;
        let call = at + 4 * DRIVER.len() as u64;
        let words = DRIVER.into_iter();
        put(
            driver + 64 * cpu,
            words.chain([branch_and_link(call, hot), SVC_0]),
        );
        let frame = fresh(1);
        put(frame, [WORK[0], WORK[1], RET].into_iter());
        tables.map(hot, 3, frame, own | READ_ONLY);
        its.code[cpu as usize] = (tables.place(hot, 3) as u64, frame | own | READ_ONLY | TABLE);
        let frame = fresh(1);
        let (goes, stays) = (HEAP + PAGE * cpu, HEAP + PAGE * (8 + cpu));
        tables.map(goes, 3, frame, own);
        its.heap[cpu as usize] = (tables.place(goes, 3) as u64, frame | own | TABLE);
        tables.map(stays, 3, fresh(1), own);
    }
    if running {
        for at in (0..CPUS as u64 * RING * 64).step_by(PAGE as usize) {
            tables.map(RINGS + at, 3, rings + at, own | READ_ONLY);
        }
        for n in 0..(LISTED * 8).div_ceil(PAGE) {
            let at = PAGE * n;
            tables.map(LIST + at, 3, list + at, MEMORY | USER | READ_ONLY);
        }
        for table in 0..TABLES {
            let va = LIBRARIES + table * PART;
            // SAFETY: an entry of a table of ours.
            let entry = unsafe { libraries.place(va, 2).read_volatile() };
            write(tables.place(va, 2) as u64, entry);
        }
    } else {
        // It calls nothing but its own page.
        put(driver, [0xd503_201f; 4].into_iter());
    }
    its
}

/// Makes the world, has the first vCPU run all of its code, and starts the others.
fn ready() -> Vcpu {
    gic::start();
    // Each group once with its first function, then each with its second, and in the end a little of the first again.
    let list = fresh((LISTED * 8).div_ceil(PAGE));
    for n in 0..LISTED {
        let group = n % ALL;
        write(
            reach::<u64>(list + n * 8) as u64,
            pages(group)[0] + inside(group, LONG[0], n / ALL % CALLERS),
        );
    }
    let [most, other] = [ALL, OTHERS].map(libraries);
    let functions = fresh(FUNCTIONS * APART / PAGE + 1);
    for n in 0..FUNCTIONS {
        put(
            functions + function(n),
            WORK.into_iter().take(2).cycle().take(20).chain([RET]),
        );
    }
    // SAFETY: the other vCPUs aren't there yet.
    let world = unsafe { &mut *WORLD.0.get() };
    world.empty = fresh(1);
    world.functions = reach::<u8>(functions) as u64;
    let shared = [list, rings()];
    for (number, its) in world.programs.iter_mut().enumerate() {
        let libraries = if number == OTHER { &other } else { &most };
        *its = program(number, libraries, shared);
    }
    world.data = reach::<u8>(fresh(DATA / PAGE)) as u64;
    maintain!("ic ialluis");
    let mut own = Vcpu::new(0);
    own.call(0, ALL * CALLERS);
    come_apart(&most, &mut own);
    // Until all is translated and linked.
    (0..3).for_each(|_| own.call(0, ALL * CALLERS));
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    own
}

fn time(ways: Range<usize>) {
    let mut own = ready();
    for way in ways {
        (0..WARM).for_each(|_| _ = own.round(way));
        let [round, first, others] = named(way).0;
        let mut samples = [
            Samples::begin(round),
            Samples::beside(first),
            Samples::beside(others),
        ];
        for _ in 0..ROUNDS {
            if named(way).1.cold {
                empty_caches();
                samples[0].leave_out();
            }
            let took = own.round(way);
            for (samples, took) in samples.iter_mut().zip(took) {
                samples.add(took, 1);
            }
        }
        samples.into_iter().for_each(Samples::tell);
        // Each program misses its two pages only when it runs again.
        if own.gone - own.missed > 2 * RUNNING as u64 {
            say!(
                "{} pages went, but programs missed {}",
                own.gone,
                own.missed
            );
            break;
        }
    }
    crate::psci::off()
}

/// What a vCPU does its steps with.
struct Vcpu {
    number: usize,
    steps: u64,
    program: usize,
    /// Its place in the list of calls.
    call: u64,
    /// And in its ring.
    line: u64,
    random: u64,
    /// Steps since it went to the program with other libraries.
    there: u64,
    /// Pages that went, and those of them that a program has missed.
    gone: u64,
    missed: u64,
}

impl Vcpu {
    /// Gets a vCPU ready for work, and runs each program once.
    fn new(number: usize) -> Vcpu {
        gic::join();
        gic::mark(gic::ENABLE, VIRTUAL);
        set!("cntv_tval_el0", FAR);
        set!("cntv_ctl_el0", 1);
        use_low(world().empty);
        let mut own = Vcpu {
            number,
            steps: 0,
            program: 0,
            call: number as u64 * ALL * CALLERS / CPUS as u64,
            line: RINGS + number as u64 * RING * 64,
            random: 0x9e37_79b9_7f4a_7c15 + number as u64,
            there: 0,
            gone: 0,
            missed: 0,
        };
        for program in RUNNING..RUNNING + ASLEEP {
            own.go(program);
            let mut frame = user(OWN, 0, 0);
            frame.x[22] = HEAP;
            own.program(&mut frame, 0);
        }
        own.go(0);
        own
    }

    fn asid(&self) -> u64 {
        world().programs[self.program].root >> 48 << 48
    }

    fn go(&mut self, program: usize) {
        if (self.program == OTHER) != (program == OTHER) {
            set!("ttbr0_el1", world().empty);
            // 6 times 1 << 16 pages of 16 KiB, of all ASIDs.
            let range = 2 << 46 | 3 << 44 | 5 << 39 | LIBRARIES >> 14;
            maintain!(".arch_extension tlb-rmi\ntlbi rvaae1", range);
        }
        self.program = program;
        set!("ttbr0_el1", world().programs[program].root);
    }

    /// Runs a program's code until it calls the kernel. The kernel maps what the program misses.
    fn program(&mut self, frame: &mut Frame, cpu: usize) {
        loop {
            enter(frame);
            if frame.vector == 0x480 {
                take();
                continue;
            }
            if frame.class() == SVC {
                return;
            }
            let its = &world().programs[self.program];
            let (place, entry) = match frame.far & !(PAGE - 1) {
                at if at == HEAP + PAGE * cpu as u64 => its.heap[cpu],
                at if at == OWN + PAGE * (1 + cpu as u64) => its.code[cpu],
                at => {
                    say!("a program missed {at:x} at {:x}", frame.elr);
                    crate::psci::off()
                }
            };
            write(place, entry | VALID);
            crate::mmu::settle();
            self.missed += 1;
        }
    }

    /// Has the program call so many functions of the list.
    fn call(&mut self, first: u64, count: u64) {
        let cpu = self.number as u64;
        let mut frame = user(OWN + 64 * cpu, 0, 0);
        frame.x[19] = LIST + first * 8;
        frame.x[20] = count;
        frame.x[21] = HEAP + PAGE * (8 + cpu);
        frame.x[22] = HEAP + PAGE * cpu;
        frame.x[24] = self.line;
        self.program(&mut frame, self.number);
        self.line = frame.x[24];
    }

    /// Goes all steps of the chain in one way. How long that took, how much of it the vCPU ran, and how much the others did.
    fn round(&mut self, way: usize) -> [u64; 3] {
        WAY.store(way, SeqCst);
        let since = now();
        let before: [u64; CPUS] = from_fn(|cpu| slept(cpu, since));
        for _ in 0..STEPS {
            self.step();
            self.hand_over();
        }
        let at = now();
        let ran = |cpu, at| at - since - (slept(cpu, at) - before[cpu]).min(at - since);
        let (took, chain) = (at - since, ran(0, at));
        self.wait_for_all();
        let at = now();
        [took, chain, (1..CPUS).map(|cpu| ran(cpu, at)).sum()]
    }

    fn step(&mut self) {
        let way = &named(WAY.load(SeqCst)).1;
        let steps = self.steps;
        let is = |each| now_and_then(steps, each);
        let cpu = self.number;
        let is_there = self.program == OTHER;
        let call = if is_there {
            self.steps * CALLS % OTHERS
        } else {
            self.call
        };
        self.call(call, CALLS);
        let its = &world().programs[self.program];
        if is(way.timer) {
            set!("cntv_tval_el0", FAR - self.steps % 64);
        }
        self.gone += u64::from(is(way.data)) + u64::from(is(way.code));
        if is(way.data) {
            write(its.heap[cpu].0, 0);
            maintain!(
                "tlbi vale1is",
                self.asid() | (HEAP + PAGE * cpu as u64) >> 12
            );
        }
        if is(way.code) {
            write(its.code[cpu].0, 0);
            let at = OWN + PAGE * (1 + cpu as u64);
            maintain!("tlbi vale1is", self.asid() | at >> 12);
        }
        if is(way.range) {
            // Two times 1 << 11 pages: the program's own.
            let range = 2 << 46 | 2 << 44 | 1 << 39 | OWN >> 14;
            maintain!(".arch_extension tlb-rmi\ntlbi rvae1is", self.asid() | range);
        }
        let libraries = if cpu == 0 {
            way.libraries
        } else {
            way.libraries_beside
        };
        let goes = now_and_then(self.steps + 1 + THERE, libraries);
        let switches = is(way.programs);
        let comes_back = way.back && self.steps.checked_rem(way.programs) == Some(THERE);
        self.kernel(way.kernel);
        if !is_there {
            self.call = (self.call + NEW) % (ALL * CALLERS);
        }
        self.steps += 1;
        if goes {
            self.go(OTHER);
        } else if is_there {
            self.there += 1;
            if self.there == THERE {
                self.there = 0;
                self.go(0);
            }
        } else if comes_back {
            self.go(0);
        } else if switches {
            // 0, 2, 3 and so on.
            let next = (self.program + 1) % RUNNING;
            self.go(if next == OTHER { OTHER + 1 } else { next });
        }
    }

    /// The kernel's own part of a step: calls through a register, in an order without a pattern.
    fn kernel(&mut self, calls: u64) {
        let mut random = self.random;
        for n in 0..calls {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let to = world().functions + function(random % FUNCTIONS);
            let from = if n % FAR_CALLS == 0 { DATA } else { NEAR };
            let word = world().data + (random >> 20) % (from / 64) * 64;
            // SAFETY: the function changes these registers and nothing else.
            unsafe {
                asm!("ldr {word}, [{word}]", "blr {to}", to = in(reg) to, word = inout(reg) word => _, inout("x1") random => _, inout("x2") to => _,
                    out("x30") _)
            };
        }
        self.random = random;
    }

    /// Gives work to the others, and waits for some of it.
    fn hand_over(&self) {
        let each = named(WAY.load(SeqCst)).1.beside;
        if each == 0 {
            return;
        }
        if now_and_then(self.steps, each) {
            let to = 1 + (self.steps / each) as usize % (CPUS - 1);
            GIVEN[to].0.fetch_add(1, SeqCst);
            send(WORKS, 1 << to);
        }
        if now_and_then(self.steps, ANSWER) {
            self.wait_for_all();
        }
    }

    fn wait_for_all(&self) {
        let has_all = || (1..CPUS).all(|cpu| DONE[cpu].0.load(SeqCst) == GIVEN[cpu].0.load(SeqCst));
        while !has_all() {
            self.sleep();
        }
    }

    /// Until the next interrupt, which it takes.
    fn sleep(&self) {
        let own = &SLEPT[self.number].0;
        let before = own.load(SeqCst);
        own.store(before.wrapping_sub(now() << 1) | 1, SeqCst);
        // SAFETY: interrupts are masked, so the one that ends it is taken below.
        unsafe { asm!("dsb sy", "wfi", "isb") };
        own.store(slept(self.number, now()) << 1, SeqCst);
        take();
    }
}

/// Takes the interrupt that waits.
fn take() {
    let interrupt = acknowledge();
    if interrupt == VIRTUAL {
        set!("cntv_tval_el0", FAR);
    }
    if interrupt < NONE {
        end(interrupt);
    }
}

pub(crate) fn other(cpu: usize) -> ! {
    let mut own = Vcpu::new(cpu);
    // Nobody else may be in a program that this vCPU changes a page of: each has its own pages.
    loop {
        if DONE[cpu].0.load(SeqCst) == GIVEN[cpu].0.load(SeqCst) {
            own.sleep();
            spin_loop();
            continue;
        }
        for _ in 0..PIECE {
            own.step();
        }
        DONE[cpu].0.fetch_add(1, SeqCst);
        send(IS_DONE, 1);
    }
}

/// A thread's part in the chain: the program that it is of, and its steps.
type Piece = (usize, u64);
/// What comes each time that the pointer moves: a driver, the server of the windows, a program, and the server again.
const MOVE: &[Piece] = &[(0, 6), (2, 12), (3, 20), (2, 10)];
/// And 60 times a second: threads that hand a frame's parts to one another, and the server, which draws it.
const FRAME: &[Piece] = &{
    let mut all = [(0, 0); 25];
    let mut n = 0;
    while n < 24 {
        all[n] = ([0, 2, 3, 4][n % 4], 7 * (1 + n as u64 * 7 % 10));
        n += 1;
    }
    all[24] = (2, 630);
    all
};
const DRAGS: &[(&str, &[Piece], u64)] = &[
    ("a move, 1,000 a second", MOVE, 1_000),
    ("a move, 125 a second", MOVE, 125),
    ("a frame", FRAME, 60),
];
const CHAINS: usize = 240;
const HANDS_AT: usize = usize::MAX;
static HANDED_ON: Named = way!("a chain", HANDS);
/// What a step of the chain does besides its program's calls. In a frame of macOS's desktop the chain has some 28 `TLBI`s and 14 pages that a
/// program misses, and its kernel runs for a sixth of the time that the programs do.
const HANDS: Way = Way {
    libraries: 0,
    programs: 0,
    beside: 0,
    data: 110,
    code: 370,
    timer: 40,
    kernel: 32,
    cold: false,
    ..CLICK
};

/// The chain that is under way: the drag's number and the number of its next piece. By that vCPUs know their own.
static HANDED: [Line; CPUS] = [const { Line(AtomicU64::new(0)) }; CPUS];
/// When the last hand-over began, and when the chain was over, or 0.
static HANDED_AT: Line = Line(AtomicU64::new(0));
static OVER: Line = Line(AtomicU64::new(0));
/// In one chain: from the hand-overs to the first step of who was woken, all and the longest, waits for the lock, and the work.
static HANDING: Line = Line(AtomicU64::new(0));
static LONGEST: Line = Line(AtomicU64::new(0));
static LOCKING: Line = Line(AtomicU64::new(0));
static WORKING: Line = Line(AtomicU64::new(0));
static NEXT: AtomicU32 = AtomicU32::new(0);
static NOW: AtomicU32 = AtomicU32::new(0);

/// Does `what` under the kernel's lock.
fn under(what: impl FnOnce()) {
    let asked = now();
    let ticket = NEXT.fetch_add(1, SeqCst);
    loop {
        let is: u32;
        // SAFETY: reads a word of the case's own, and waits for its next store.
        unsafe {
            asm!("ldaxr {is:w}, [{at}]", "cmp {is:w}, {ticket:w}", "b.eq 2f", "wfe", "2:", "clrex",
                is = out(reg) is, at = in(reg) NOW.as_ptr(), ticket = in(reg) ticket, options(nostack))
        };
        if is == ticket {
            break;
        }
    }
    LOCKING.0.fetch_add(now() - asked, SeqCst);
    what();
    NOW.store(ticket.wrapping_add(1), SeqCst);
}

impl Vcpu {
    /// Wakes the vCPU that has piece `piece` of drag `drag`.
    fn hand_on(&self, drag: u64, piece: u64) {
        let to = (self.number + 1) % CPUS;
        HANDED_AT.0.store(now(), SeqCst);
        under(|| HANDED[to].0.store(1 << 32 | drag << 16 | piece, SeqCst));
        send(WORKS, 1 << to);
    }

    /// Does the piece that this vCPU was given, if there is one, and hands on. Else sleeps.
    fn piece(&mut self) {
        let handed = HANDED[self.number].0.swap(0, SeqCst);
        if handed == 0 {
            self.sleep();
            return;
        }
        let (drag, piece) = (handed >> 16 & 0xffff, handed & 0xffff);
        let (_, chain, _) = DRAGS[drag as usize];
        let (program, steps) = chain[piece as usize];
        under(|| self.go(program));
        let begun = now();
        let took = begun - HANDED_AT.0.load(SeqCst);
        HANDING.0.fetch_add(took, SeqCst);
        LONGEST.0.fetch_max(took, SeqCst);
        for _ in 0..steps {
            self.step();
        }
        let done = now();
        WORKING.0.fetch_add(done - begun, SeqCst);
        if piece + 1 == chain.len() as u64 {
            OVER.0.store(done, SeqCst);
            send(IS_DONE, 1);
        } else {
            self.hand_on(drag, piece + 1);
        }
    }
}

pub(crate) fn drag() -> ! {
    climb(Granule::K16, {
        extern "C" fn main() {
            drags();
        }
        main
    })
}

fn drags() {
    WAY.store(HANDS_AT, SeqCst);
    let mut own = ready();
    for (drag, &(name, _, each)) in DRAGS.iter().enumerate() {
        let each = read!("cntfrq_el0") / each;
        let mut chain = |due: u64| {
            for line in [&OVER, &HANDING, &LONGEST, &LOCKING, &WORKING] {
                line.0.store(0, SeqCst);
            }
            // Until the pointer's interrupt, which is the timer's here.
            while now() < due {
                set!("cntv_cval_el0", due);
                own.sleep();
            }
            own.hand_on(drag as u64, 0);
            while OVER.0.load(SeqCst) == 0 {
                own.piece();
            }
            let of = |line: &Line| line.0.load(SeqCst);
            let all = of(&OVER) - due;
            [all, of(&HANDING), of(&LONGEST), of(&LOCKING), of(&WORKING)]
        };
        (0..WARM * 10).for_each(|_| _ = chain(now() + each));
        let mut all = [[0; CHAINS]; 5];
        say!("begin {name}");
        let mut due = now();
        for n in 0..CHAINS {
            // One that is late leaves none out: the next is then due already.
            due = (due + each).max(now());
            let took = chain(due);
            for (all, took) in all.iter_mut().zip(took) {
                all[n] = took;
            }
        }
        say!("end {CHAINS}");
        let whats = [
            "all of it",
            "hand-overs",
            "the longest hand-over",
            "waits for the lock",
            "work",
        ];
        for (what, all) in whats.into_iter().zip(&mut all) {
            all.sort_unstable();
            for (which, at) in [
                ("middle", CHAINS / 2),
                ("1 of 100", CHAINS - 1 - CHAINS / 100),
                ("the worst", CHAINS - 1),
            ] {
                let ns = u128::from(all[at]) * 1_000_000_000 / u128::from(read!("cntfrq_el0"));
                say!("{name}, {what}, {which}: {ns} ns");
            }
        }
    }
    crate::psci::off()
}

/// What the other vCPUs of a drag do.
pub(crate) fn hands(cpu: usize) -> ! {
    let mut own = Vcpu::new(cpu);
    loop {
        own.piece();
    }
}
