//! A kernel writes to page tables through the large blocks that it maps all memory by. A monitor that watches the tables gives such a
//! block an x86 table of its own, so that all but the pages with tables in it can be written without a word. Two ways to come to
//! the last table that there is, while a program is forgotten by its ASID each time and has to find some for its page again:
//!
//! - **`blocks`**: there are more such blocks than tables, and none of them goes. So it is with macOS, where nearly each 2 MiB of memory has a page
//!   table in it sooner or later.
//! - **`one-block`**: it is the same block each time, and a `TLBI` for an address in it is said in between. Nothing here is new after the
//!   first time, so it may take no more tables for being done often.
use crate::cases::common::{PAGE, RUN, TEXT};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, HIGH, MEMORY, NOT_GLOBAL, Tables, climb, fresh, use_low};

/// Where a page of the kernel is, and behind it its windows to the 32 MiB of memory that have the table of that page.
const NEAR: u64 = HIGH + (1 << 36);
const WINDOWS: u64 = NEAR + RUN;
/// A vCPU has some 8,000 x86 tables.
const MANY: u64 = 9000;
/// So many `TLBI`s of all find the table unchanged before it is written, enough for any monitor to have seen that it pays to watch it.
const LOOKS: usize = 300;
const TIMES: u64 = 200;

pub(crate) fn many() -> ! {
    climb(Granule::K16, by_many)
}

pub(crate) fn one() -> ! {
    climb(Granule::K16, by_one)
}

extern "C" fn by_many() {
    let name = "a program is forgotten, a store to a table through another block, and its page";
    measure(name, MANY, |_| ());
}

extern "C" fn by_one() {
    let name =
        "a program is forgotten, a store to a table through a block, a TLBI for that, and its page";
    measure(name, 1, |window| {
        maintain!("tlbi vaae1is", window >> 12 & ((1 << 44) - 1));
    });
}

fn touch(va: u64) {
    // SAFETY: a mapped page that nobody writes.
    unsafe { (va as *const u64).read_volatile() };
}

fn measure(name: &'static str, windows: u64, behind: impl Fn(u64)) {
    let kernel = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_f000,
    };
    let program = Tables::new(Granule::K16);
    program.map(TEXT, 3, fresh(1), MEMORY | NOT_GLOBAL);
    use_low(program.root);
    kernel.map(NEAR, 3, fresh(1), MEMORY);
    // SAFETY: an entry of a table of ours, which has the one of the last level now.
    let table = unsafe { kernel.place(NEAR, 2).read_volatile() } & 0xffff_ffff_c000;
    let window = |n: u64| WINDOWS + n % windows * RUN;
    for n in 0..windows {
        kernel.map(window(n), 2, table & !(RUN - 1), MEMORY);
    }
    for _ in 0..LOOKS {
        touch(NEAR);
        maintain!("tlbi vmalle1");
    }
    let in_window = table % RUN + NEAR / PAGE % (PAGE / 8) * 8;
    let mut samples = Samples::begin(name);
    let mut done = 0;
    while !samples.is_full() {
        let since = now();
        for n in done..done + TIMES {
            // The program's, which is 0.
            maintain!("tlbi aside1is", 0);
            let entry = (window(n) + in_window) as *mut u64;
            // SAFETY: an entry of a table of ours, by its other address.
            let is = unsafe { entry.read_volatile() };
            // SAFETY: as above. It stays what it is.
            unsafe { entry.write_volatile(is) };
            behind(window(n));
            touch(TEXT);
        }
        samples.add(now() - since, TIMES);
        done += TIMES;
    }
    samples.tell();
}
