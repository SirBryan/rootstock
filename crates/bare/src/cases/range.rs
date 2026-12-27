//! A kernel has its programs' libraries mapped for all of them, and some programs have others at the same addresses. As it goes
//! from one kind to the other it does a TLBI for all these addresses, on its own vCPU alone. Then the program runs what it ran
//! before, in some 400 last-level tables, and nothing there has changed. Often it also does one for the ASID of a new program.
use crate::cases::visits::{FUNCTIONS, PAGE, PART, Program};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach};

const PARTS: u64 = 400;
const PAGES: u64 = 10;
const ROUNDS: usize = 60;
/// More than the second level of any CPU's caches has.
const OTHER_DATA: u64 = 8 << 20;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// So many times 1 GiB from the first function on, for every ASID.
fn forget() {
    let count = (PARTS * PART).div_ceil(1 << 30);
    let range = 2 << 46 | 3 << 44 | (count - 1) << 39 | FUNCTIONS >> 14;
    maintain!(".arch_extension tlb-rmi\ntlbi rvaae1", range);
}

/// `before` is in no sample.
fn part(name: &'static str, times: u64, mut before: impl FnMut(), mut what: impl FnMut()) {
    for _ in 0..4 {
        before();
        what();
    }
    let mut samples = Samples::begin(name);
    for _ in 0..ROUNDS {
        before();
        let since = now();
        what();
        samples.add(now() - since, times);
    }
    samples.tell();
}

/// Reads what is nobody's code, so that it is in the caches instead of what the monitor and the program need next.
fn read(data: u64) {
    for at in (data..data + OTHER_DATA).step_by(64) {
        // SAFETY: memory of ours.
        unsafe { reach::<u64>(at).read_volatile() };
    }
}

extern "C" fn main() {
    let [one, other] = [1, 2].map(|asid| Program::new(asid, PARTS, PAGES, true));
    let nothing = fresh(1);
    let data = fresh(OTHER_DATA / PAGE);
    let nothing_before = || ();
    one.switch_to();
    let run = || one.run(1);
    part("a run that the vCPU may enter", PARTS, nothing_before, run);
    part("a TLBI for the range", 1, nothing_before, forget);
    part("a run after such a TLBI", PARTS, forget, run);
    let forget_both = || {
        // The first program's ASID: its number is given to another one, and nothing of the libraries is its own.
        maintain!("tlbi aside1", 1u64 << 48);
        forget();
    };
    let name = "a run after a TLBI for the ASID and one for the range";
    part(name, PARTS, forget_both, run);
    let forget_and_read = || {
        forget();
        read(data);
    };
    let name = "a run after such a TLBI and 8 MiB of other data";
    part(name, PARTS, forget_and_read, run);
    // All runs together, as above: what the first call has to do for all, and what is left for each.
    let name = "of it the first call, by the number of runs";
    part(name, PARTS, forget_and_read, || one.run_first());
    let to = |program: &Program| {
        set!("ttbr0_el1", nothing);
        forget();
        program.switch_to();
        program.run(1);
    };
    let name = "a run after a program with others at these addresses";
    part(name, 2 * PARTS, nothing_before, || {
        to(&other);
        to(&one);
    });
}
