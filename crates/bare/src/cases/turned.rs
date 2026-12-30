//! A window server moves a window, somebody starts a browser meanwhile, and the window moves again. The browser brings more code than a
//! machine that translates has room for, so what moves windows goes and comes back. Is it as fast then as it was?
//!
//! The code of the loop lies in a library's pages: in each, one of eight functions is the loop's, and other programs call the rest, once.
//! The functions are as short as those of real libraries, 16 instructions, and each goes on to the next of the loop by a branch, by
//! chance in another page. A page that comes back with everything that anybody ever ran of it takes eight times as much memory as the
//! loop needs, over as many more pages of the CPU.
//!
//! In between, twice as many functions run as there is room for with this case's memory: those of [`apps`](super::apps). At first the loop rests
//! meanwhile, and then it has a turn after each of them, as a clock or a video would go on: its code is in use all the time, so it may as
//! well stay.
//!
//! On a real chip it makes no difference. Each function changes the sum by a number of its own, so code that is not the right one shows too.
use crate::cases::apps::{MOST, call_all, install};
use crate::cases::common::{DATA, END, PAGE, Program, RET, RUN, TEXT, branch, frame_of, run_el0};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};

/// Of the library.
const PAGES: usize = 256;
/// Words of a function, and functions of a page.
const LEN: usize = 16;
pub(crate) const EACH: usize = PAGE as usize / 4 / LEN;
/// One of so many is the loop's.
const ONE_OF: usize = 8;
const ALL: usize = PAGES * EACH;
const LOOP: usize = ALL / ONE_OF;
/// Before it is timed, and while it is.
const WARM: usize = 50;
const ROUNDS: usize = 200;

const LIBRARY: u64 = TEXT + RUN;
const LIST: u64 = DATA + PAGE;
/// Where the two that call are in the first page of the text.
const BY_LIST: usize = 16;

/// Goes through a chain that begins at `x0`. The sum comes back in `x0`.
const CHAIN: [u32; 5] = [
    0xaa00_03e2, // mov x2, x0
    0xd280_0000, // mov x0, #0
    0xd280_0024, // mov x4, #1
    0xd63f_0040, // blr x2
    END,
];
/// Calls those of a list from `x0` to `x1`, one at a time.
pub(crate) const ONE_BY_ONE: [u32; 8] = [
    0xaa00_03e2, // mov x2, x0
    0xd280_0000, // mov x0, #0
    0xd280_0004, // mov x4, #0
    0xf840_8445, // ldr x5, [x2], #8
    0xd63f_00a0, // blr x5
    0xeb01_005f, // cmp x2, x1
    0x54ff_ffa3, // b.lo, to the ldr
    END,
];

const fn at(function: usize) -> u64 {
    LIBRARY + (function * LEN * 4) as u64
}

/// Function `number`, which goes on to `next` if `x4` isn't 0.
fn function(number: usize, next: Option<usize>) -> [u32; LEN] {
    let mut words = [0x9100_056b; LEN]; // add x11, x11, #1
    words[0] = 0x5280_0009 | (number as u32 & 0xffff) << 5; // mov w9, #number
    words[1] = 0x72a0_0009 | (number as u32 >> 16) << 5; // movk w9, #number >> 16, lsl #16
    words[2] = 0xcac0_1d20; // eor x0, x9, x0, ror #7
    words[4] = 0x8b0b_01ad; // add x13, x13, x11
    words[6] = 0xca09_01ad; // eor x13, x13, x9
    words[8] = 0x8b0d_01ce; // add x14, x14, x13
    words[13] = 0xb400_0044; // cbz x4, the ret
    words[14] = next.map_or(RET, |next| {
        branch(false, at(next) as i64 - at(number) as i64 - 14 * 4)
    });
    words[15] = RET;
    words
}

/// The `n`-th of the loop, in the order of their addresses. Each page has its own at other places than the page before.
const fn of_loop(n: usize) -> usize {
    n * ONE_OF + n / (EACH / ONE_OF) % ONE_OF
}
const fn is_of_loop(function: usize) -> bool {
    of_loop(function / ONE_OF) == function
}
/// Who comes behind the `n`-th of the loop, itself by its number there: by chance, but each once.
const fn behind(n: usize) -> usize {
    // Of a power of two, all numbers come before the first one again.
    (n * 5 + 2731) % LOOP
}
const _: () = assert!(LOOP.is_power_of_two());

pub(crate) fn sum_of(functions: impl Iterator<Item = usize>) -> u64 {
    functions.fold(0u64, |sum, number| number as u64 ^ sum.rotate_right(7))
}

pub(crate) fn check(sum: u64, right: u64, what: &str) {
    if sum != right {
        say!("{what} came to {sum:#x} and not to {right:#x}");
        crate::psci::off();
    }
}

pub(crate) struct Library {
    /// Whose loop it is, and somebody else.
    pub(crate) mover: Program,
    other: Program,
    list: u64,
    right: u64,
}

impl Library {
    pub(crate) fn new() -> Library {
        let mut text = [END; PAGE as usize / 4];
        text[..CHAIN.len()].copy_from_slice(&CHAIN);
        text[BY_LIST..][..ONE_BY_ONE.len()].copy_from_slice(&ONE_BY_ONE);
        let (text, list) = (frame_of(0, &text), fresh((ALL * 8) as u64 / PAGE));
        let programs = [200, 201].map(Program::new);
        for program in &programs {
            program.code(TEXT, text);
            for page in 0..(ALL * 8) as u64 / PAGE {
                program.data(LIST + page * PAGE, list + page * PAGE);
            }
        }
        for page in 0..PAGES {
            let mut words = [0; EACH * LEN];
            for (n, place) in words.as_chunks_mut::<LEN>().0.iter_mut().enumerate() {
                let number = page * EACH + n;
                let next = is_of_loop(number)
                    .then(|| behind(number / ONE_OF))
                    .filter(|&next| next != 0);
                *place = function(number, next.map(of_loop));
            }
            let frame = frame_of(0, &words);
            for program in &programs {
                program.code(at(page * EACH), frame);
            }
        }
        let mut one = 0;
        let order = core::iter::from_fn(|| {
            let now = one;
            one = behind(one);
            Some(of_loop(now))
        });
        let [mover, other] = programs;
        Library {
            mover,
            other,
            list,
            right: sum_of(order.take(LOOP)),
        }
    }

    /// Calls these functions, one by one.
    pub(crate) fn call(&self, functions: impl Iterator<Item = usize> + Clone) {
        let list = crate::mmu::reach::<u64>(self.list);
        let mut count = 0;
        for function in functions.clone() {
            // SAFETY: the case's own frames, which have room for all functions.
            let place = unsafe { list.add(count) };
            // SAFETY: as above.
            unsafe { place.write_volatile(at(function)) };
            count += 1;
        }
        let sum = run_el0(TEXT + 4 * BY_LIST as u64, LIST, LIST + 8 * count as u64);
        check(sum, sum_of(functions), "a list");
    }

    /// Goes once through the loop, and says how long that took.
    fn turn(&self) -> u64 {
        let since = now();
        let sum = run_el0(TEXT, at(of_loop(0)), 0);
        let took = now() - since;
        check(sum, self.right, "the loop");
        took
    }

    fn time(&self, name: &'static str) {
        (0..WARM).for_each(|_| _ = self.turn());
        let mut samples = Samples::begin(name);
        (0..ROUNDS).for_each(|_| samples.add(self.turn(), LOOP as u64));
        samples.tell();
    }
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let library = Library::new();
    let apps = install::<MOST>();
    // In the order of their addresses, not in that of the loop.
    library.mover.go_first();
    library.call((0..LOOP).map(of_loop));
    library.other.go();
    library.call((0..ALL).filter(|&function| !is_of_loop(function)));
    library.mover.go();
    library.time("a loop before others come");

    let others = |go_on: bool| {
        for one in apps.iter().enumerate() {
            call_all(one);
            if go_on {
                library.mover.go();
                library.turn();
            }
        }
        library.mover.go();
    };
    others(false);
    let mut samples = Samples::begin("its first turn behind them");
    samples.add(library.turn(), LOOP as u64);
    samples.tell();
    library.time("the loop behind them");
    others(true);
    library.time("the loop if it had turns beside them");
}
