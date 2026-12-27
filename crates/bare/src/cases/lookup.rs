//! Calls through a register, as a program makes them to its libraries and methods: to a few places again and again and to
//! many now and then, all over the code. Where they lie decides how many share an entry of the monitor's table, and how
//! much of that table is in the CPU's caches.
use crate::cases::common::{DATA, END, PAGE, Program, RET, RUN, TEXT, frame_of, run_el0, write};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};

/// Pages with places to call: 1024 are 16 MiB.
const PAGES: u64 = 4096;
/// Calls in a sample, and in the list.
const CALLS: u64 = 1 << 16;

/// Calls the `x0` places in the list at `x1`.
const LOOP: [u32; 9] = [
    0xaa1e_03e9, // mov x9, x30
    0xf840_8422, // ldr x2, [x1], #8
    0xd63f_0040, // blr x2
    0xf100_0400, // subs x0, x0, #1
    0x54ff_ffa1, // b.ne, the load
    0xaa09_03fe, // mov x30, x9
    END,
    0,
    0,
];

/// Numbers that look like chance, the same ones each time.
struct Chance(u64);
impl Chance {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32
    }

    /// One of so many. Most are among the first, as with calls: half of all calls go to an eighth of the places.
    fn of(&mut self, count: u64) -> u64 {
        const ONE: u64 = 1 << 16;
        let part = self.next() % ONE;
        part * part / ONE * part / ONE * count / ONE
    }
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let program = Program::new(1);
    let calls = TEXT - RUN;
    program.code(calls, frame_of(0, &LOOP));
    let text = fresh(PAGES);
    // Every 4 words a place that returns at once.
    let page: [u32; 4096] = [RET; 4096];
    for n in 0..PAGES {
        write(text + n * PAGE, &page);
        program.code(TEXT + n * PAGE, text + n * PAGE);
    }
    maintain!("ic ialluis");
    let list = fresh(CALLS * 8 / PAGE);
    for n in 0..CALLS * 8 / PAGE {
        program.data(DATA + n * PAGE, list + n * PAGE);
    }
    program.go_first();
    let mut chance = Chance(0x9e37_79b9_7f4a_7c15);
    let mut part = |name, place: &mut dyn FnMut(&mut Chance) -> u64| {
        for n in 0..CALLS {
            let to = TEXT + place(&mut chance);
            write(list + 8 * n, &[to as u32, (to >> 32) as u32]);
        }
        let round = || {
            let since = now();
            run_el0(calls, CALLS, DATA);
            now() - since
        };
        round();
        round();
        let mut samples = Samples::begin(name);
        for _ in 0..40 {
            samples.add(round(), CALLS);
        }
        samples.tell();
    };
    // A place's number becomes its address by a multiplication that no two share within the text.
    let scattered = |n: u64| n.wrapping_mul(0x9e37_79b1) % (PAGES * PAGE / 16) * 16;
    for (name, count) in [
        ("64 places all over the code", 64),
        ("1,000 places all over the code", 1000),
        ("8,000 places all over the code", 8000),
        ("32,000 places all over the code", 32_000),
    ] {
        part(name, &mut |chance| scattered(chance.of(count)));
    }
    // As the first functions of so many libraries, each of which begins at a like address.
    for (name, count) in [
        ("4 libraries at like addresses, 500 places in each", 4),
        ("16 libraries at like addresses, 500 places in each", 16),
    ] {
        part(name, &mut |chance| {
            chance.next() % count * (1 << 20) + chance.of(500) * 64
        });
    }
}
