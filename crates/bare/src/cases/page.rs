//! A kernel does a TLBI for one page of a program's code again and again, and has not changed what is there, or has changed it
//! back. The program runs on three other vCPUs, and goes by all its pages there after each.
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cases::visits::{PAGE, PART, Program};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb};

const PAGES: u64 = 64;
/// How many rounds, each behind a TLBI or none, make a sample.
const ROUNDS: u64 = 200;
const SAMPLES: usize = 30;
const OTHERS: u64 = 3;

/// The program's root.
static ROOT: AtomicU64 = AtomicU64::new(0);
const ASID: u64 = 1;
/// Goes up when the others are to run a round, and is `END` at the end.
static GO: AtomicU64 = AtomicU64::new(0);
const END: u64 = u64::MAX;
/// How many of them are done, and the ticks of all together.
static DONE: AtomicU64 = AtomicU64::new(0);
static TOOK: AtomicU64 = AtomicU64::new(0);

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Has the others run one round each, all at once, again and again, and before each does a TLBI while they wait. How long their
/// rounds took together, and how long the TLBIs.
///
/// Not the speed of a program that runs on meanwhile: that is another one for other reasons if somebody has it leave its code
/// all the time.
fn rounds(named: Option<u64>) -> (u64, u64) {
    TOOK.store(0, SeqCst);
    let mut own = 0;
    for _ in 0..ROUNDS {
        if let Some(named) = named {
            let since = now();
            maintain!("tlbi vale1is", named);
            own += now() - since;
        }
        DONE.store(0, SeqCst);
        GO.fetch_add(1, SeqCst);
        while DONE.load(SeqCst) != OTHERS {
            spin_loop();
        }
    }
    (TOOK.load(SeqCst), own)
}

extern "C" fn main() {
    let program = Program::new(ASID, 1, PAGES, false);
    ROOT.store(program.root().0, SeqCst);
    for cpu in 1..=OTHERS {
        crate::psci::start(cpu);
    }
    // One that is called like all others, for want of one that isn't: the program goes by all pages.
    let named = program.named(PAGES / 2);
    // In another last-level table.
    let unused = program.named(PART / PAGE);
    for named in [None, Some(unused), Some(named)] {
        rounds(named);
    }
    // The differences are not said, as they may be less than what the samples differ by, and that must be seen.
    let calls = "64 calls by each of three others, behind no TLBI";
    let beside = "behind a TLBI for a page that they don't run";
    let with = "behind a TLBI for one of the 64 pages";
    for (name, named) in [(calls, None), (beside, Some(unused)), (with, Some(named))] {
        let mut samples = Samples::begin(name);
        for _ in 0..SAMPLES {
            samples.add(rounds(named).0, OTHERS * ROUNDS);
        }
        samples.tell();
    }
    let mut own = Samples::begin("that TLBI and its DSB");
    for _ in 0..SAMPLES {
        own.add(rounds(Some(named)).1, ROUNDS);
    }
    own.tell();
    GO.store(END, SeqCst);
}

pub(crate) fn other() -> ! {
    let program = Program::of((ROOT.load(SeqCst), ASID));
    program.switch_to();
    let mut last = 0;
    loop {
        let go = GO.load(SeqCst);
        if go == END {
            crate::psci::cpu_off();
        }
        if go == last {
            spin_loop();
            continue;
        }
        last = go;
        let since = now();
        program.run(1);
        TOOK.fetch_add(now() - since, SeqCst);
        DONE.fetch_add(1, SeqCst);
    }
}
