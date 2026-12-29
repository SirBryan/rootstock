//! A kernel has its programs' libraries mapped for all of them, and some programs have others at the same addresses. As it goes
//! from one kind to the other it does a TLBI for all these addresses, on its own vCPU alone. Then the program runs what it ran
//! before, in some 400 last-level tables, and nothing there has changed. Often it also does one for the ASID of a new program.
//! And a program may be away when the kernel does one for all, or go on on a vCPU where it never was.
use crate::cases::common::{Line, together};
use crate::cases::visits::{FUNCTIONS, PAGE, PART, Program};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach};
use crate::psci::cpu_off;

const PARTS: u64 = 400;
const PAGES: u64 = 10;
/// Of a program's own code, in one table.
const OWN_PAGES: u64 = 200;
/// So many of these go to another vCPU, one after the other.
const MOVE: u64 = 10;
const ROUNDS: usize = 60;
/// After so many TLBIs a run that nobody came to since is one that is no longer used.
const UNUSED: usize = 40;
/// More than the second level of any CPU's caches has.
const OTHER_DATA: u64 = 8 << 20;

/// The program that the other vCPU is to run now, and how often it has done so.
static ROOT: Line = Line::new();
static ASID: Line = Line::new();
static CAME: Line = Line::new();
/// What the first time took there, and the second.
static TOOK: [Line; 2] = [const { Line::new() }; 2];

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
    let own = Program::new(3, 1, OWN_PAGES, false);
    let forget_away = || {
        set!("ttbr0_el1", nothing);
        maintain!("tlbi vmalle1");
        read(data);
        own.switch_to();
    };
    let run = || own.run(1);
    let nothing_before = || own.switch_to();
    part("a program's own run of 200 pages", 1, nothing_before, run);
    let name = "the same, that was away at a TLBI for everything";
    part(name, 1, forget_away, run);
    together(2);
    let names = [
        "400 runs of all programs that another vCPU has found",
        "again",
    ];
    moves(names, PARTS, [one, other].into_iter());
    let names = [
        "a run of 200 pages of a program that another vCPU has run",
        "the second time there",
    ];
    let new = |n| Program::new(4 + n, 1, OWN_PAGES, false);
    moves(names, 1, (0..MOVE).map(new));
    ROOT.set(0);
    ASID.add(1);
    maintain!("tlbi vmalle1");
    one.switch_to();
    one.run(1);
    for _ in 0..UNUSED {
        forget();
        one.run_tenth();
    }
    let name = "a run after such a TLBI, beside nine that nobody uses any more";
    part(name, PARTS / 10, forget, || one.run_tenth());
    let name = "the same and 8 MiB of other data";
    part(name, PARTS / 10, forget_and_read, || one.run_tenth());
}

/// Each program is run here, and then for the first time by the other vCPU, and once more there.
fn moves(names: [&'static str; 2], times: u64, programs: impl Iterator<Item = Program>) {
    let mut samples = names.map(Samples::beside);
    for program in programs {
        // Another one may have had others for all programs at these addresses.
        maintain!("tlbi vmalle1");
        program.switch_to();
        program.run(2);
        let (root, asid) = program.root();
        let came = CAME.get();
        ROOT.set(root);
        ASID.set(asid);
        CAME.wait_for(|now| now != came);
        for (samples, took) in samples.iter_mut().zip(&TOOK) {
            samples.add(took.get(), times);
        }
    }
    samples.into_iter().for_each(Samples::tell);
}

pub(crate) fn other() -> ! {
    let mut last = 0;
    loop {
        last = ASID.wait_for(|asid| asid != last);
        let root = ROOT.get();
        if root == 0 {
            cpu_off();
        }
        let program = Program::of((root, last));
        maintain!("tlbi vmalle1");
        program.switch_to();
        for took in &TOOK {
            let since = now();
            program.run(1);
            took.set(now() - since);
        }
        CAME.add(1);
    }
}
