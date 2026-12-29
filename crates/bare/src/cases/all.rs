//! A `TLBI` of everything for one vCPU, as an operating system's kernel does it when it goes to another program that has no
//! ASID of its own yet. The kernel has thousands of pages all over its half, below many tables, and large blocks; each program
//! has a sixth as much. From one `TLBI` to the next someone writes to a few pages of the kernel's tables, other ones
//! each time, and to the same ones of the next program's.
//!
//! It is timed by itself, and once more with nothing of what it looks at in the CPU's caches, as after milliseconds of
//! other work. What was in the TLB has to be found again afterwards, which is in no time here.
//!
//! And what comes behind it: the kernel goes on through hundreds of pages of its code, and a program through some of its own, with
//! such a `TLBI` before it and without.
use core::hint::black_box;

use crate::cases::common::{END, PAGE, RET, branch, frame_of, run_el0, write};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, HIGH, MEMORY, NOT_GLOBAL, READ_ONLY, Tables, USER, UXN, climb, reach};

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

/// Pages of the kernel's code, behind its blocks, and of each program's, behind its last tables.
const KERNEL_CODE: u64 = 300;
const OWN_CODE: u64 = 60;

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
            fill_large(chance, of, va + part + large, bits);
        }
    }
}

/// The same for what one x86 table is for.
fn fill_large(chance: &mut Chance, of: Tables, va: u64, bits: u64) {
    // Every page once by an odd step, in an order that isn't that of their addresses.
    let (from, step) = (chance.below(LARGE / PAGE), 2 * chance.below(64) + 1);
    for n in 0..PAGES {
        let page = va + (from + n * step) % (LARGE / PAGE) * PAGE;
        let frame = bare::RAM + chance.below(bare::RAM_LEN / PAGE) * PAGE;
        of.map(page, 3, frame, bits);
        touch(page);
    }
}

/// Maps pages of code from `va` on: each goes to the next, and the last does `end`.
fn code(of: Tables, va: u64, pages: u64, end: u32, bits: u64) {
    let on = branch(false, PAGE as i64);
    for n in 0..pages {
        let word = if n + 1 == pages { end } else { on };
        of.map(va + n * PAGE, 3, frame_of(0, &[word]), bits | READ_ONLY);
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
    // The kernel has its code by pages, or by a block.
    let by_pages = KERNEL + (KERNELS + BLOCKS) * PART;
    code(kernel, by_pages, KERNEL_CODE, RET, MEMORY | UXN);
    let by_block = by_pages + PART;
    let block = (OTHER + OTHER_LEN) / PART * PART - PART;
    for n in 0..KERNEL_CODE {
        let word = if n + 1 == KERNEL_CODE {
            RET
        } else {
            branch(false, PAGE as i64)
        };
        write(block + n * PAGE, &[word]);
    }
    kernel.map(by_block, 2, block, MEMORY | UXN | READ_ONLY);
    let owns = PROGRAM + PROGRAMS * PART;
    for of in programs {
        let bits = MEMORY | USER | NOT_GLOBAL;
        code(of, owns, OWN_CODE, END, bits);
    }
    back_to_code(
        by_pages,
        owns,
        [
            "300 pages of the kernel's code",
            "60 of a program's behind it",
            "300 pages of the kernel's code, after a TLBI",
            "60 of a program's behind it, after a TLBI",
        ],
    );
    back_to_code(
        by_block,
        owns,
        [
            "300 pages of the kernel's code by a block",
            "60 of a program's behind the block",
            "300 pages of the kernel's code by a block, after a TLBI",
            "60 of a program's behind the block, after a TLBI",
        ],
    );
    before_a_switch(&mut chance);
    before_a_large_one(&mut chance, kernel);
}

/// Three programs take turns, and before each comes a `TLBI` of everything: a kernel gives a program an ASID that another one had,
/// and right behind that it writes TTBR0. PAN is set, as with macOS.
fn before_a_switch(chance: &mut Chance) {
    let programs = [(); 3].map(|()| Tables::new(Granule::K16));
    let root = |n: usize| programs[n].root | (n as u64 + 0x100) << 48;
    let bits = MEMORY | USER | NOT_GLOBAL;
    let owns = PROGRAM + PROGRAMS * PART;
    for (n, of) in programs.into_iter().enumerate() {
        code(of, owns, OWN_CODE, END, bits);
        set!("ttbr0_el1", root(n));
        fill(chance, of, PROGRAM, PROGRAMS, bits);
    }
    // SAFETY: from here on the kernel reads nothing that programs may.
    unsafe { core::arch::asm!(".arch_extension pan", "msr pan, #1") };
    let round = |samples: &mut [Samples; 2]| {
        for n in 0..programs.len() {
            let since = now();
            maintain!("tlbi vmalle1");
            set!("ttbr0_el1", root(n));
            let between = now();
            run_el0(owns, 0, 0);
            samples[0].add(between - since, 1);
            samples[1].add(now() - between, 1);
        }
    };
    let names = [
        "a TLBI of everything and another TTBR0",
        "a program behind it",
    ];
    round(&mut names.map(Samples::beside));
    let mut samples = [Samples::begin(names[0]), Samples::beside(names[1])];
    (0..60).for_each(|_| round(&mut samples));
    samples.into_iter().for_each(Samples::tell);
}

/// The same as macOS 27.3 does it while Safari opens (28 December): programs with 220 x86 tables, of whose pieces 13 were written since the last time and 10 of the
/// kernel's, always the same ones.
fn before_a_large_one(chance: &mut Chance, kernel: Tables) {
    const TABLES: u64 = 28;
    const KERNELS_WRITTEN: u64 = 10;
    const OWNS_WRITTEN: u64 = 13;
    let programs = [(); 3].map(|()| Tables::new(Granule::K16));
    let root = |n: usize| programs[n].root | (n as u64 + 0x200) << 48;
    // In no order, so that what a machine keeps for each lies in no order either.
    let all = programs.len() as u64 * TABLES * PARTS;
    for step in 0..all {
        let which = step * 271 % all;
        let n = (which % programs.len() as u64) as usize;
        let large = which / programs.len() as u64;
        let at = PROGRAM + large / PARTS * PART + large % PARTS * LARGE;
        set!("ttbr0_el1", root(n));
        fill_large(chance, programs[n], at, MEMORY | NOT_GLOBAL);
    }
    let round = |samples: &mut Samples, is_cold: bool| {
        for (n, program) in programs.into_iter().enumerate() {
            for piece in 0..KERNELS_WRITTEN {
                write_anew(kernel, KERNEL + piece * 7 * PART);
            }
            for piece in 0..OWNS_WRITTEN {
                write_anew(program, PROGRAM + piece * 2 * PART);
            }
            if is_cold {
                let others = (OTHER..OTHER + OTHER_LEN).step_by(64);
                others.for_each(|at| touch(reach::<u64>(at) as u64));
            }
            let since = now();
            maintain!("tlbi vmalle1");
            set!("ttbr0_el1", root(n));
            samples.add(now() - since, 1);
        }
    };
    for (name, is_cold) in [
        ("a TLBI of everything and a program of 224 tables", false),
        (
            "a TLBI of everything and a program of 224 tables, cold",
            true,
        ),
    ] {
        (0..100).for_each(|_| round(&mut Samples::beside(name), false));
        let mut samples = Samples::begin(name);
        (0..40).for_each(|_| round(&mut samples, is_cold));
        samples.tell();
    }
}

/// Goes through the kernel's code and then the program's, without a `TLBI` before it and with one.
fn back_to_code(kernels: u64, owns: u64, names: [&'static str; 4]) {
    // SAFETY: code of ours, which changes no register and returns.
    let go: extern "C" fn() = unsafe { core::mem::transmute(kernels) };
    for (is_after, first) in [(false, 0), (true, 2)] {
        let mut kernels = Samples::begin(names[first]);
        let mut own = Samples::beside(names[first + 1]);
        for n in 0..200 {
            if is_after {
                maintain!("tlbi vmalle1");
            }
            let since = now();
            go();
            let between = now();
            run_el0(owns, 0, 0);
            let end = now();
            if n >= 100 {
                kernels.add(between - since, 1);
                own.add(end - between, 1);
            }
        }
        kernels.tell();
        own.tell();
    }
}
