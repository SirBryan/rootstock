//! Eight vCPUs, as a desktop has while its user opens things: three go among thirty apps, each by chances of its own, and five rest, a
//! millisecond at a time. There is more code than a machine that translates has room for with this case's memory.
//!
//! Half of the apps have functions of 64 instructions, and the others of 1,024, so whoever keeps translated code needs room in long pieces
//! where there were short ones. All of them call the small functions of a library that every app has at the same address, a few of those most
//! of the time: what goes to make room has many jumps that lead to it, and leads to others.
//!
//! `rush` is the same with all eight at it and nobody at rest: several want room at once, and whoever does asks all others to let go.
//!
//! On a real chip it makes no difference. Those that rest may help to make room, and are not to be in the way of the three. Each function
//! changes the sum by a number of its own, so code that is not the right one shows too.
use crate::cases::apps::{A_DAY, Spread, VISITS, by_chance, can_sleep};
use crate::cases::common::{
    DATA, END, Line, PAGE, Program, RET, RUN, TEXT, frame_of, run_el0, together,
};
use crate::cases::slept::sleep;
use crate::cases::{Samples, now};
use crate::gic;
use crate::mmu::{Granule, climb, fresh};

/// The vCPUs.
const ALL: u64 = 8;

struct How {
    name: &'static str,
    /// So many vCPUs go from app to app, and each so often.
    go: usize,
    visits: usize,
}
const FULL: How = How {
    name: "thirty apps, three at once",
    go: 3,
    visits: VISITS,
};
const RUSH: How = How {
    name: "thirty apps, eight at once",
    go: ALL as usize,
    visits: VISITS / 3,
};
/// Where the apps are, once they are there, and how many vCPUs have done all their visits.
static APPS: Line = Line::new();
static DONE: Line = Line::new();

const WORDS: usize = PAGE as usize / 4;
/// Of an app.
const PAGES: u64 = 200;
/// Where every app has its code, and the library.
const CODE: u64 = TEXT + RUN;
const LIBRARY: u64 = TEXT + 2 * RUN;
/// The library's, of so many words each.
const SMALL: usize = 512;
const SMALL_LEN: usize = 32;

/// Of a function, never taken.
const BRANCHES: usize = 5;

/// What an app's functions are like.
struct Kind {
    /// Words of one.
    len: usize,
    /// How many of the library it calls.
    calls: usize,
    /// The loop that calls all of them, from the start of the text.
    from: u64,
}

const KINDS: [Kind; 2] = [
    Kind {
        len: 64,
        calls: 3,
        from: 0,
    },
    Kind {
        len: 1024,
        calls: 24,
        from: 64,
    },
];

/// Calls all functions from `x0` to `x1`, which are `len` words long. The sum comes back in `x0`.
pub(crate) const fn calls(len: usize) -> [u32; 8] {
    let bytes = len as u32 * 4;
    let step = if bytes < 4096 {
        0x9100_0042 | bytes << 10
    } else {
        0x9140_0042 | bytes >> 12 << 10
    };
    [
        0xaa00_03e2, // mov x2, x0
        0xd280_0000, // mov x0, #0
        0xd2c0_0403, // mov x3, #0x2000000000, which is DATA
        0xd63f_0040, // blr x2
        step,        // add x2, x2, #bytes
        0xeb01_005f, // cmp x2, x1
        0x54ff_ffa3, // b.lo, to the blr
        END,
    ]
}

/// One of the library's functions, by a number: the first ones most of the time.
fn called(number: u64) -> u64 {
    let mixed = number.wrapping_mul(0x5851_f42d_4c95_7f2d);
    let [a, b, c] = [16, 28, 40].map(|bits| mixed >> bits & 0xfff);
    LIBRARY + ((a * b * c) >> 24) * SMALL as u64 / 4096 * 4 * SMALL_LEN as u64
}

/// Writes function `number` of all, which is at `at`: its calls, then branches to its end that are not taken, and arithmetic.
fn function(words: &mut [u32], number: u32, at: u64, calls: usize) {
    let last = words.len() - 1;
    words.fill(0x9100_056b); // add x11, x11, #1
    words[0] = 0x5280_0009 | (number & 0xffff) << 5; // mov w9, #number
    words[1] = 0x72a0_0009 | (number >> 16) << 5; // movk w9, #number >> 16, lsl #16
    words[2] = 0xcac0_1d20; // eor x0, x9, x0, ror #7
    words[3] = 0xaa1e_03ec; // mov x12, x30
    let mut next = 4;
    for call in 0..calls {
        let to = called(u64::from(number) << 8 | call as u64);
        let away = to.wrapping_sub(at + 4 * next as u64) >> 2;
        words[next] = 0x9400_0000 | away as u32 & 0x3ff_ffff; // bl
        next += 1;
    }
    words[next] = 0xaa0c_03fe; // mov x30, x12
    next += 1;
    for (n, branch) in words[next..last]
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .enumerate()
    {
        let away = (last - (next + 3 * n + 1)) as u32;
        if n >= BRANCHES {
            // More code than notes about it.
            *branch = [10, 13, 14].map(|to| 0xf940_0060 | to | (n as u32 % 13) << 10); // ldr x10, x13 or x14, the same
            continue;
        }
        *branch = [
            0xf940_006a | (n as u32 % 13) << 10, // ldr x10, [x3, #8 * (n % 13)], which is 0
            0xb500_000a | away << 5,             // cbnz x10, the ret
            0x8b0a_0000,                         // add x0, x0, x10
        ];
    }
    words[last] = RET;
}

fn kind_of(app: usize) -> &'static Kind {
    &KINDS[app % KINDS.len()]
}

/// The first of the functions of an app's page, among all.
fn first_of(app: usize, page: u64) -> u64 {
    (app as u64 * PAGES + page) * (WORDS / KINDS[0].len) as u64
}

fn install() -> [Program; A_DAY] {
    let mut words = [END; WORDS];
    for kind in &KINDS {
        words[kind.from as usize / 4..][..8].copy_from_slice(&calls(kind.len));
    }
    let (text, data) = (frame_of(0, &words), fresh(1));
    const LIBRARY_PAGES: usize = SMALL * SMALL_LEN / WORDS;
    let library: [u64; LIBRARY_PAGES] = core::array::from_fn(|page| {
        for (n, word) in words.iter_mut().enumerate() {
            *word = match n % SMALL_LEN {
                31 => RET,
                n if n < 8 => 0xaa0b_03ed + page as u32 % 2, // mov x13, x11, or x14
                _ => 0x9100_05ad,                            // add x13, x13, #1
            };
        }
        frame_of(0, &words)
    });
    let app = |number: usize| {
        let program = Program::new(number as u64 + 1);
        program.code(TEXT, text);
        program.data(DATA, data);
        for (page, &frame) in (0..).zip(&library) {
            program.code(LIBRARY + page * PAGE, frame);
        }
        let kind = kind_of(number);
        for page in 0..PAGES {
            let (first, at) = (first_of(number, page), CODE + page * PAGE);
            for (n, its) in (0..).zip(words.chunks_exact_mut(kind.len)) {
                let at = at + n * 4 * kind.len as u64;
                function(its, (first + n) as u32, at, kind.calls);
            }
            program.code(at, frame_of(0, &words));
        }
        program
    };
    let apps: [Program; A_DAY] = core::array::from_fn(app);
    apps[0].go_first();
    apps
}

/// Calls the functions of a page of the app that the vCPU is in, and says how long that took.
fn call(number: usize, page: u64) -> u64 {
    let (kind, at) = (kind_of(number), CODE + page * PAGE);
    let since = now();
    let sum = run_el0(TEXT + kind.from, at, at + PAGE);
    let took = now() - since;
    let first = first_of(number, page);
    let its = first..first + (WORDS / kind.len) as u64;
    let right = its.fold(0u64, |sum, number| number ^ sum.rotate_right(7));
    if sum != right {
        say!("app {number} came to {sum:#x} and not to {right:#x}");
        crate::psci::off();
    }
    took
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, full)
}

pub(crate) fn rush() -> ! {
    climb(Granule::K16, all_at_once)
}

extern "C" fn full() {
    main(&FULL);
}

extern "C" fn all_at_once() {
    main(&RUSH);
}

fn main(how: &How) {
    gic::start();
    can_sleep();
    let apps = install();
    // Until it is full.
    for (number, app) in apps.iter().enumerate() {
        app.go();
        (0..PAGES).for_each(|page| _ = call(number, page));
    }
    let (mut by_page, mut by_visit) = (Spread::new(), Spread::new());
    let mut samples = Samples::begin(how.name);
    APPS.set(apps.as_ptr() as u64);
    together(ALL);
    go_among(
        (&apps, how.visits),
        1,
        |took| by_page.add(took),
        |took| {
            by_visit.add(took);
            samples.add(took, PAGES);
        },
    );
    DONE.wait_for(|done| done == how.go as u64);
    samples.tell();
    by_page.tell(how.name, "a page");
    by_visit.tell(how.name, "a visit");
}

pub(crate) fn others(number: usize) -> ! {
    others_of(number, &FULL)
}

pub(crate) fn others_in_the_rush(number: usize) -> ! {
    others_of(number, &RUSH)
}

fn others_of(number: usize, how: &How) -> ! {
    can_sleep();
    let apps = APPS.wait_for(|apps| apps != 0) as *const [Program; A_DAY];
    // SAFETY: the first vCPU has made them, changes them no more, and stays where they are until all are done.
    let apps = unsafe { &*apps };
    if number < how.go {
        apps[0].go_first();
        go_among((apps, how.visits), number as u64 + 1, |_| {}, |_| {});
    }
    loop {
        sleep(1);
    }
}

/// Goes to one after the other. Says how long each page and each visit took.
fn go_among(
    (apps, visits): (&[Program; A_DAY], usize),
    chance: u64,
    mut a_page: impl FnMut(u64),
    mut a_visit: impl FnMut(u64),
) {
    let mut next = by_chance(chance);
    for _ in 0..visits {
        let number = next();
        apps[number].go();
        let mut visit = 0;
        for page in 0..PAGES {
            let took = call(number, page);
            a_page(took);
            visit += took;
        }
        a_visit(visit);
    }
    DONE.add(1);
}
