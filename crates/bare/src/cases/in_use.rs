//! What is in use all the time, while a browser goes on through code that nobody has run before: more than a machine that translates has
//! room for, in long pieces. 64 pages of a library run after every few pages of that, with 256 small functions each, and each of these has
//! its own way in, which are used one after the other as time goes on. So they have no reason to go but that others want the place where they lie.
//!
//! That is asked of the machine where its memory is full of shorter pieces, of which every second one, by chance, runs again now and then:
//! what goes first leaves places all over it that are too short for one of the browser's.
//!
//! What it takes to bring back what went is in the time of a round through the library. How often that was, only a machine that counts can
//! say: `cargo xtask case --counts in-use`.
//!
//! On a real chip it makes no difference. Each function changes the sum by a number of its own, so code that is not the right one shows too.
use crate::cases::Samples;
use crate::cases::common::{PAGE, Program, RUN, TEXT, frame_of, run_el0};
use crate::cases::full::calls;
use crate::cases::large::{EACH, LEN, function};
use crate::cases::now;
use crate::cases::turned::{self, Library, check, sum_of};
use crate::mmu::{Granule, climb};

/// Those that ran before the browser. Beside it every second one runs again, by chance. Of each a quarter never runs.
const BEFORE: usize = 5_400;
const SHORT: usize = EACH / 4 * 3;
/// The browser's.
const PAGES: usize = 4_800;
/// So many run between two rounds through the library.
const STEP: usize = 6;
/// The library's functions that are in use, which are all of 64 pages.
const USED: usize = 64 * turned::EACH;

const CODE: u64 = TEXT + RUN;

/// Runs so many functions of a page.
fn page(number: usize, functions: usize) {
    let at = CODE + number as u64 * PAGE;
    let sum = run_el0(TEXT, at, at + (functions * LEN * 4) as u64);
    let first = number * EACH;
    check(sum, sum_of(first..first + functions), "a page");
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let library = Library::new();
    let browser = Program::new(202);
    browser.code(TEXT, frame_of(0, &calls(LEN)));
    for number in 0..BEFORE + PAGES {
        let mut words = [0; EACH * LEN];
        for (n, place) in words.as_chunks_mut::<LEN>().0.iter_mut().enumerate() {
            *place = function(number * EACH + n);
        }
        browser.code(CODE + number as u64 * PAGE, frame_of(0, &words));
    }
    browser.go_first();
    (0..BEFORE).for_each(|number| page(number, SHORT));
    let chance = |n: usize| n.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40;
    let mut others = (0..)
        .map(|n| chance(n) % BEFORE)
        .filter(|&number| chance(number) % 2 == 0);
    let mut samples = Samples::begin("what is in use, while others come");
    for first in (BEFORE..BEFORE + PAGES).step_by(STEP) {
        browser.go();
        // Its kernel forgets who ran what, as kernels do all the time, so what runs again is seen to.
        maintain!("tlbi aside1", 202u64 << 48);
        others
            .by_ref()
            .take(STEP)
            .for_each(|number| page(number, SHORT));
        (first..first + STEP).for_each(|number| page(number, EACH));
        library.mover.go();
        let since = now();
        let round = (first - BEFORE) / STEP;
        let used = (0..USED).filter(|function| function * 167 % turned::EACH <= round / 2);
        library.call(used);
        if round / 2 >= turned::EACH {
            samples.add(now() - since, USED as u64);
        }
    }
    samples.tell();
}
const _: () = assert!(PAGES.is_multiple_of(STEP));
