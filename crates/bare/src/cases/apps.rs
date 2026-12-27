//! A user goes from app to app, and each has its own code: 12,800 functions of 64 instructions in 200 pages. Two apps in
//! turn are what a machine that translates has room for with this case's memory. Fourteen are a quarter more than one has room
//! for, and twenty-four twice as many.
//!
//! Whoever translates keeps the code and notes about it, and has memory for both. The functions have as many branches as it takes for as
//! much of one as of the other, which is what macOS's code needs: 1.02 bytes of notes for one of code after its login.
//!
//! On a real chip it makes no difference. A machine that keeps translated code makes room once there is too much, and what went is
//! made again at the next visit. Each function changes the sum by a number of its own, so code that is not the right one shows too.
use crate::cases::common::{DATA, END, PAGE, Program, RET, RUN, TEXT, frame_of, run_el0};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};

const MOST: usize = 24;
/// Of an app.
const PAGES: u64 = 200;
/// Words of a function, and functions of a page.
const LEN: usize = 64;
/// Of a function, never taken.
const BRANCHES: usize = 13;
const EACH: usize = PAGE as usize / 4 / LEN;
const FUNCTIONS: u64 = PAGES * EACH as u64;
const ROUNDS: usize = 2;
/// Where the pages of an app's functions are.
const fn code_at(app: usize) -> u64 {
    TEXT + (app as u64 + 1) * RUN
}

/// Calls all functions from `x0` to `x1`. The sum comes back in `x0`.
const CALLS: [u32; 8] = [
    0xaa00_03e2, // mov x2, x0
    0xd280_0000, // mov x0, #0
    0xd2c0_0403, // mov x3, #0x2000000000, which is DATA
    0xd63f_0040, // blr x2
    0x9104_0042, // add x2, x2, #256
    0xeb01_005f, // cmp x2, x1
    0x54ff_ffa3, // b.lo, to the blr
    END,
];

/// Function `number` of all: branches to its end that are not taken, a store, and arithmetic.
fn function(number: u32) -> [u32; LEN] {
    let mut words = [RET; LEN];
    words[0] = 0x5280_0009 | (number & 0xffff) << 5; // mov w9, #number
    words[1] = 0x72a0_0009 | (number >> 16) << 5; // movk w9, #number >> 16, lsl #16
    words[2] = 0xcac0_1d20; // eor x0, x9, x0, ror #7
    for branch in 0..BRANCHES {
        let at = 3 + 3 * branch;
        let away = (LEN - 1 - (at + 1)) as u32;
        words[at] = 0xf940_006a | (branch as u32) << 10; // ldr x10, [x3, #8 * branch], which is 0
        words[at + 1] = 0xb500_000a | away << 5; // cbnz x10, the ret
        words[at + 2] = 0x8b0a_0000; // add x0, x0, x10
    }
    let rest = &mut words[3 + 3 * BRANCHES..LEN - 1];
    rest[0] = 0xf900_8060; // str x0, [x3, #256]
    rest[1] = 0x9100_052b; // add x11, x9, #1
    rest[2] = 0xca09_016d; // eor x13, x11, x9
    for (n, word) in rest[3..].iter_mut().enumerate() {
        *word = if n.is_multiple_of(2) {
            0x8b0b_01ad // add x13, x13, x11
        } else {
            0xca09_01ad // eor x13, x13, x9
        };
    }
    words
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let calls = frame_of(0, &CALLS);
    let data = fresh(1);
    let app = |number: usize| {
        let program = Program::new(number as u64 + 1);
        program.code(TEXT, calls);
        program.data(DATA, data);
        for page in 0..PAGES {
            let first = (number as u64 * PAGES + page) as usize * EACH;
            let mut words = [0; EACH * LEN];
            for (n, place) in words.as_chunks_mut::<LEN>().0.iter_mut().enumerate() {
                place.copy_from_slice(&function((first + n) as u32));
            }
            program.code(code_at(number) + page * PAGE, frame_of(0, &words));
        }
        program
    };
    let apps: [Program; MOST] = core::array::from_fn(app);
    apps[0].go_first();
    for (name, few) in [
        ("two apps in turn", 2),
        ("fourteen apps in turn", 14),
        ("twenty-four apps in turn", MOST),
    ] {
        apps[..few].iter().enumerate().for_each(visit);
        let mut samples = Samples::begin(name);
        for _ in 0..ROUNDS {
            for one in apps[..few].iter().enumerate() {
                let since = now();
                visit(one);
                samples.add(now() - since, FUNCTIONS);
            }
        }
        samples.tell();
    }
    // And now one of them for good.
    for name in [
        "one again",
        "one again, twice",
        "one again, three times",
        "one again, four times",
    ] {
        let mut samples = Samples::begin(name);
        let since = now();
        visit((MOST / 2, &apps[MOST / 2]));
        samples.add(now() - since, FUNCTIONS);
        samples.tell();
    }
}

/// Calls each function of an app once.
fn visit((number, app): (usize, &Program)) {
    app.go();
    let sum = run_el0(TEXT, code_at(number), code_at(number) + PAGES * PAGE);
    let first = number as u64 * FUNCTIONS;
    let right = (first..first + FUNCTIONS).fold(0u64, |sum, number| number ^ sum.rotate_right(7));
    if sum != right {
        say!("app {number} came to {sum:#x} and not to {right:#x}");
        crate::psci::off();
    }
}
