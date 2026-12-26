//! A page that one vCPU takes away and gives back while the others store and load there.
//!
//! Once the TLBI and its DSB are over, no store by the old entry is still to come, and nobody gets through
//! it. That is what a kernel counts on before it copies a page or uses it for something else.
use core::arch::asm;
use core::array;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cpu::{Frame, hook, step_over};
use crate::mmu::{
    Granule, HIGH, MEMORY, READ_ONLY, TABLE, Tables, USER, climb, fresh, reach, use_low,
};
use crate::programs::{EFFORT, each_took, now};
use crate::psci::cpu_off;

const CPUS: usize = bare::RACERS;
const ROUNDS: u64 = 600;
const LOW: u64 = 0x10_0000_0000;
/// Behind the memory, where the high half has nothing.
const FREE: u64 = HIGH + 0x10_0000_0000;
/// The word of the page that says which round it is of. Each vCPU stores at the one of its number.
const VERSION_AT: u64 = 8 * CPUS as u64;

/// A number on cache lines of its own.
#[repr(align(128))]
struct Line(AtomicU64);
impl Line {
    const fn new() -> Line {
        Line(AtomicU64::new(0))
    }
    fn get(&self) -> u64 {
        self.0.load(SeqCst)
    }
    fn set(&self, value: u64) {
        self.0.store(value, SeqCst);
    }
    fn add(&self) {
        self.0.fetch_add(1, SeqCst);
    }
}

static ROOT: Line = Line::new();
/// Where the page is, or 0 before the start, and whether loads go on when it is closed.
static PAGE: Line = Line::new();
static READABLE: Line = Line::new();
/// Whether the accesses are those with EL0's rights.
static AS_EL0: Line = Line::new();
/// The last round whose page is there, the last whose is gone, and the last to be given back or to come.
static THERE: Line = Line::new();
static GONE: Line = Line::new();
static BACK: Line = Line::new();
/// Accesses that got through and that did not, of each vCPU.
static THROUGH: [Line; CPUS] = [const { Line::new() }; CPUS];
static FAULTED: [Line; CPUS] = [const { Line::new() }; CPUS];
/// Accesses that got through a closed page, and versions of an earlier page.
static WRONGLY: Line = Line::new();
static OLD: Line = Line::new();

const END: u64 = u64::MAX;
/// What all have to have left before the next page.
static LEFT: Line = Line::new();

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let low = Tables::new(Granule::K16);
    let high = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_f000,
    };
    ROOT.set(low.root);
    use_low(low.root);
    let frames = [fresh(1), fresh(1)];
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    // The last is behind the first `ldtr`, from which on a machine may do such accesses in another way.
    for (name, tables, va, bits, as_el0) in [
        ("a kernel's page", &high, FREE, MEMORY, false),
        ("a program's page", &low, LOW, MEMORY | USER, false),
        (
            "a program's page by ldtr and sttr",
            &low,
            LOW,
            MEMORY | USER,
            true,
        ),
        ("a kernel's page in the low half", &low, LOW, MEMORY, false),
    ] {
        for (what, readable) in [("taken away", false), ("closed to stores", true)] {
            for line in THROUGH.iter().chain(&FAULTED) {
                line.set(0);
            }
            for line in [&THERE, &GONE, &BACK, &WRONGLY, &OLD, &LEFT] {
                line.set(0);
            }
            READABLE.set(readable.into());
            AS_EL0.set(as_el0.into());
            PAGE.set(va);
            let start = now();
            let late = rounds(tables, va, bits, frames, readable);
            let took = each_took(start, ROUNDS * EFFORT.load(SeqCst));
            PAGE.set(0);
            while LEFT.get() != CPUS as u64 - 1 {
                spin_loop();
            }
            tables.set(va, 3, 0);
            maintain!("tlbi vmalle1is");
            say!(
                "{name}, {what} again and again: {late} stores late, {} accesses got through, {} old",
                WRONGLY.get(),
                OLD.get()
            );
            say!("# {took} ns each time");
        }
    }
    PAGE.set(END);
}

/// Gives a page, takes it away, and looks whether it stays as it is then. Returns how often it did not.
fn rounds(tables: &Tables, va: u64, bits: u64, frames: [u64; 2], readable: bool) -> u64 {
    let page = (va >> 12) & ((1 << 44) - 1);
    let mut late = 0;
    for n in 1..=ROUNDS * EFFORT.load(SeqCst) {
        let frame = frames[n as usize % 2];
        let word = |at: u64| reach::<u64>(frame + at);
        // SAFETY: a page of ours that is mapped nowhere else.
        unsafe { word(VERSION_AT).write_volatile(n) };
        BACK.set(n);
        tables.map(va, 3, frame, bits);
        THERE.set(n);
        if n % 10 == 0 {
            // All take part, or this would say nothing.
            everybody(&THROUGH);
        }
        wait(n * 7919 % 512);
        let closed = if readable {
            frame | bits | TABLE | READ_ONLY
        } else {
            0
        };
        let place = tables.place(va, 3);
        // SAFETY: the page's entry. Those who use it count on nothing.
        unsafe { place.write_volatile(closed) };
        match n % 3 {
            0 => maintain!("tlbi vaae1is", page),
            1 => maintain!("tlbi vaale1is", page),
            _ => maintain!("tlbi vmalle1is"),
        }
        let content = || {
            // SAFETY: memory of ours, which others may still store to.
            array::from_fn::<_, { CPUS - 1 }, _>(|n| unsafe {
                word(8 * (n as u64 + 1)).read_volatile()
            })
        };
        let first = content();
        GONE.set(n);
        if n % 10 == 0 {
            everybody(&FAULTED);
        }
        wait(256);
        if content() != first {
            late += 1;
        }
        if readable {
            // The other page comes with an entry that is nobody's in between.
            // SAFETY: as above.
            unsafe { place.write_volatile(0) };
            maintain!("tlbi vaae1is", page);
        }
    }
    late
}

/// Waits until each of the others has counted once more.
fn everybody(counts: &[Line; CPUS]) {
    let before = array::from_fn::<_, { CPUS - 1 }, _>(|n| counts[n + 1].get());
    while (1..CPUS).any(|cpu| counts[cpu].get() == before[cpu - 1]) {
        spin_loop();
    }
}

fn wait(turns: u64) {
    (0..turns).for_each(|_| spin_loop());
}

/// A store of `count` and a load, and whether each of them faulted.
macro_rules! access {
    ($store:literal, $load:literal, $count:ident, $own:ident, $at:ident) => {{
        let (not_stored, not_loaded, loaded): (u64, u64, u64);
        // SAFETY: a store to this vCPU's word of the page, and a load. If the page isn't there, the
        // handler goes on behind them.
        unsafe {
            asm!("mov x9, #0", concat!($store, " {count}, [{own}]"), "mov {a}, x9", "mov x9, #0",
                concat!($load, " {loaded}, [{at}]"), "mov {b}, x9", "dmb ish", count = in(reg) $count,
                own = in(reg) $own, a = out(reg) not_stored, b = out(reg) not_loaded, at = in(reg) $at,
                loaded = out(reg) loaded, out("x9") _)
        };
        (not_stored, not_loaded, loaded)
    }};
}

/// Notes the fault in `x9`.
fn faulted(frame: &mut Frame) {
    frame.x[9] = 1;
    step_over(frame);
}

pub(crate) fn other(cpu: usize) -> ! {
    use_low(ROOT.get());
    hook(Some(faulted));
    loop {
        let page = PAGE.get();
        if page == END {
            cpu_off();
        }
        if page == 0 {
            spin_loop();
            continue;
        }
        let (readable, as_el0) = (READABLE.get() != 0, AS_EL0.get() != 0);
        let mut count: u64 = 0;
        while PAGE.get() == page {
            count += 1;
            let (there, gone) = (THERE.get(), GONE.get());
            let own = page + 8 * cpu as u64;
            let at = page + VERSION_AT;
            let (not_stored, not_loaded, version) = if as_el0 {
                access!("sttr", "ldtr", count, own, at)
            } else {
                access!("str", "ldr", count, own, at)
            };
            let back = BACK.get();
            if gone == back && (not_stored == 0 || not_loaded == 0 && !readable) {
                WRONGLY.add();
            }
            if not_loaded == 0 && version < there {
                OLD.add();
            }
            let counts = if not_stored == 0 { &THROUGH } else { &FAULTED };
            counts[cpu].add();
        }
        LEFT.add();
        while PAGE.get() == 0 {
            spin_loop();
        }
    }
}
