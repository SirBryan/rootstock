//! A `TLBI` of everything for one vCPU, as an operating system's kernel does it when it goes to another program that has no
//! ASID of its own yet. The kernel has thousands of pages all over its half, below many tables, and large blocks; each program
//! has a sixth as much. From one `TLBI` to the next someone writes to a few pages of the kernel's tables, other ones
//! each time, and to the same ones of the next program's.
//!
//! It is timed by itself, and once more with nothing of what it looks at in the CPU's caches, as after milliseconds of
//! other work. What was in the TLB has to be found again afterwards, which is in no time here.
use core::hint::black_box;

use crate::cases::common::PAGE;
use crate::cases::{Samples, now};
use crate::mmu::{Granule, HIGH, MEMORY, NOT_GLOBAL, Tables, climb, reach};

/// What an ARM table of the last level is for, an x86 one, and an entry of the first.
const PART: u64 = 1 << 25;
const LARGE: u64 = 1 << 21;
const FIRST: u64 = 1 << 36;
/// The kernel's last tables, behind them its blocks, and the last tables of a program.
const KERNELS: u64 = 76;
const BLOCKS: u64 = 160;
const PROGRAMS: u64 = 13;
/// In each of a table's first parts of [`LARGE`] so many pages are mapped.
const PARTS: u64 = 8;
const PAGES: u64 = 50;
/// Pieces of 4 KiB of the kernel's tables and of the next program's that are written before each `TLBI`.
const WRITTEN: usize = 3;
const OWN_WRITTEN: u64 = 7;
/// What one entry of a table stands for, and 4 KiB of them.
const PIECE: u64 = 512 * PAGE;

const KERNEL: u64 = HIGH + FIRST;
const PROGRAM: u64 = FIRST;
/// Memory that is only read, more than fits a CPU's caches.
const OTHER: u64 = bare::RAM + bare::RAM_LEN - OTHER_LEN;
const OTHER_LEN: u64 = 48 << 20;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Numbers that look like chance, the same ones each time.
struct Chance(u64);
impl Chance {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % end
    }
}

fn touch(va: u64) {
    // SAFETY: mapped memory that nobody writes meanwhile, or whose value nobody looks at.
    black_box(unsafe { (va as *const u64).read_volatile() });
}

/// Maps and reads pages below `tables` last tables from `va` on.
fn fill(chance: &mut Chance, of: Tables, va: u64, tables: u64, bits: u64) {
    for part in (0..tables * PART).step_by(PART as usize) {
        for large in (0..PARTS * LARGE).step_by(LARGE as usize) {
            // Every page once by an odd step, in an order that isn't that of their addresses.
            let (from, step) = (chance.below(LARGE / PAGE), 2 * chance.below(64) + 1);
            for n in 0..PAGES {
                let page = va + part + large + (from + n * step) % (LARGE / PAGE) * PAGE;
                let frame = bare::RAM + chance.below(bare::RAM_LEN / PAGE) * PAGE;
                of.map(page, 3, frame, bits);
                touch(page);
            }
        }
    }
}

/// Writes what is there already to an entry.
fn write_anew(of: Tables, va: u64) {
    let place = of.place(va, 3);
    // SAFETY: an entry of a table of ours.
    let entry = unsafe { place.read_volatile() };
    // SAFETY: as above.
    unsafe { place.write_volatile(entry) };
}

extern "C" fn main() {
    let mut chance = Chance(0x9e37_79b9_7f4a_7c15);
    let kernel = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_f000,
    };
    let programs = [Tables::new(Granule::K16), Tables::new(Granule::K16)];
    let root = |n: usize| programs[n].root | (n as u64 + 1) << 48;
    for (n, &program) in programs.iter().enumerate() {
        set!("ttbr0_el1", root(n));
        maintain!("tlbi vmalle1");
        fill(&mut chance, program, PROGRAM, PROGRAMS, MEMORY | NOT_GLOBAL);
    }
    fill(&mut chance, kernel, KERNEL, KERNELS, MEMORY);
    for n in 0..BLOCKS {
        let va = KERNEL + (KERNELS + n) * PART;
        kernel.map(va, 2, bare::RAM + n * PART % bare::RAM_LEN, MEMORY);
        touch(va);
    }

    let mut program = 0;
    let mut before = [0; WRITTEN];
    let mut round = |kernels: usize, own: u64, is_cold: bool| {
        let mut now_written = [0; WRITTEN];
        for n in 0..kernels {
            // Nothing is written twice in a row.
            let piece = loop {
                let part = chance.below(KERNELS) * PART;
                let piece = KERNEL + part + chance.below(PARTS * LARGE / PIECE) * PIECE;
                if !before.contains(&piece) && !now_written.contains(&piece) {
                    break piece;
                }
            };
            now_written[n] = piece;
            write_anew(kernel, piece);
        }
        before = now_written;
        program = 1 - program;
        for n in 0..own {
            write_anew(programs[program], PROGRAM + n / 2 * PART + n % 2 * PIECE);
        }
        if is_cold {
            let others = (OTHER..OTHER + OTHER_LEN).step_by(64);
            others.for_each(|at| touch(reach::<u64>(at) as u64));
        }
        set!("ttbr0_el1", root(program));
        let since = now();
        maintain!("tlbi vmalle1");
        now() - since
    };
    for (kernels, own, names) in [
        (0, 0, ["nothing written", "nothing written, cold"]),
        (WRITTEN, 0, ["3 of the kernel's", "3 of the kernel's, cold"]),
        (
            WRITTEN,
            OWN_WRITTEN,
            ["3 and 7 of the program's", "3 and 7 of the program's, cold"],
        ),
    ] {
        // Until it is known which tables are written often and which are not.
        for _ in 0..300 {
            round(kernels, own, false);
        }
        for (name, is_cold) in names.into_iter().zip([false, true]) {
            let mut samples = Samples::begin(name);
            for _ in 0..100 {
                samples.add(round(kernels, own, is_cold), 1);
            }
            samples.tell();
        }
    }
}
