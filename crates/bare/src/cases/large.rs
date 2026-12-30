//! What a window server runs for each picture is a small part of large libraries, after other programs have filled the memory for
//! translated code: some thousand instructions here, some there, all over that memory. How fast that goes depends on the pages that the
//! host has for it, as the CPU knows the addresses of only so many at once: `cargo xtask case large --small-code`.
//!
//! Sixteen apps, those of [`apps`](super::apps), run first and leave no room. Then a library of 8,192 functions of 256 instructions runs
//! whole, and from then on one in eight of its functions, or fewer, by chance in another page each time.
//!
//! On a real chip it makes no difference. Each function changes the sum by a number of its own, so code that is not the right one shows too.
use crate::cases::apps::{call_all, install};
use crate::cases::common::{DATA, PAGE, Program, RET, RUN, TEXT, frame_of, run_el0};
use crate::cases::turned::{ONE_BY_ONE, check, sum_of};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach};

const APPS: usize = 16;
/// Of the library.
const PAGES: usize = 512;
/// Words of a function, and functions of a page.
pub(crate) const LEN: usize = 256;
pub(crate) const EACH: usize = PAGE as usize / 4 / LEN;
const ALL: usize = PAGES * EACH;
/// One of so many is in the loop at most.
const ONE_OF: usize = 8;
/// Before it is timed, and while it is.
const WARM: usize = 30;
const ROUNDS: usize = 100;

const LIBRARY: u64 = TEXT + RUN;
const LIST: u64 = DATA + PAGE;

pub(crate) fn function(number: usize) -> [u32; LEN] {
    let mut words = [0; LEN];
    let does = [
        0x9100_056b, // add x11, x11, #1
        0x8b0b_01ad, // add x13, x13, x11
        0xca0d_01ce, // eor x14, x14, x13
        0xd344_fdcf, // lsr x15, x14, #4
        0x9100_0c6c, // add x12, x3, #3
        0x8b0f_0190, // add x16, x12, x15
    ];
    for (n, word) in words.iter_mut().enumerate() {
        *word = does[n % does.len()];
    }
    words[0] = 0x5280_0009 | (number as u32 & 0xffff) << 5; // mov w9, #number
    words[1] = 0x72a0_0009 | (number as u32 >> 16) << 5; // movk w9, #number >> 16, lsl #16
    words[2] = 0xcac0_1d20; // eor x0, x9, x0, ror #7
    words[LEN - 1] = RET;
    words
}

/// The `n`-th of a loop of `count`, a power of two: by chance, but each once.
const fn of_loop(n: usize, count: usize) -> usize {
    let n = (n * 1_237 + 77) % count;
    n * ONE_OF + n / (EACH / ONE_OF) % ONE_OF
}

/// Calls these functions, one by one, `rounds` times, and tells `each` how long a round took.
fn call(
    list: u64,
    functions: impl Iterator<Item = usize> + Clone,
    rounds: usize,
    mut each: impl FnMut(u64),
) {
    let mut count = 0;
    for function in functions.clone() {
        // SAFETY: the case's own frames, which have room for all functions.
        let place = unsafe { reach::<u64>(list).add(count) };
        // SAFETY: as above.
        unsafe { place.write_volatile(LIBRARY + (function * LEN * 4) as u64) };
        count += 1;
    }
    let right = sum_of(functions);
    for _ in 0..rounds {
        let since = now();
        let sum = run_el0(TEXT, LIST, LIST + 8 * count as u64);
        each(now() - since);
        check(sum, right, "a list");
    }
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let apps = install::<APPS>();
    let program = Program::new(200);
    program.code(TEXT, frame_of(0, &ONE_BY_ONE));
    let pages = (ALL * 8) as u64 / PAGE;
    let list = fresh(pages);
    for page in 0..pages {
        program.data(LIST + page * PAGE, list + page * PAGE);
    }
    for page in 0..PAGES {
        let mut words = [0; EACH * LEN];
        for (n, place) in words.as_chunks_mut::<LEN>().0.iter_mut().enumerate() {
            *place = function(page * EACH + n);
        }
        program.code(LIBRARY + page as u64 * PAGE, frame_of(0, &words));
    }
    apps.iter().enumerate().for_each(call_all);
    program.go();
    call(list, 0..ALL, 2, |_| ());
    for (name, count) in [
        ("256 functions all over it", 256),
        ("512 functions", 512),
        ("1,024 functions", 1_024),
    ] {
        let functions = (0..count).map(|n| of_loop(n, count));
        call(list, functions.clone(), WARM, |_| ());
        let mut samples = Samples::begin(name);
        call(list, functions, ROUNDS, |took| {
            samples.add(took, count as u64)
        });
        samples.tell();
    }
}
const _: () = assert!(ALL / ONE_OF == 1_024);
