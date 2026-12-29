//! A device whose answer takes the VMM 200 ms. One vCPU reads it again and again. Another does a `TLBI` with its `dsb` each millisecond, and six
//! sleep ten milliseconds at a time. Nobody changes a mapping of the device, so on a real chip the read is no matter to any of the others: here it tells
//! how long the slowest `dsb` took, and how late the latest sleeper was.
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cases::common::{DATA, Line, together};
use crate::cases::now;
use crate::cases::slept::sleep;
use crate::gic::{self, VIRTUAL};
use crate::mmu::{Granule, climb, reach};
use crate::psci::cpu_off;

const CPUS: u64 = 8;
/// A register of the serial port that is none: `run-vm` has it answer late.
const LATE: u64 = bare::SERIAL + 0xf00;
const READS: u64 = 5;
/// What a `TLBI` for a page takes that nobody has: an ASID of nobody.
const NOWHERE: u64 = 0xf0 << 48 | DATA >> 12;
const PARTS: [&str; 3] = [
    "of a page that nobody has",
    "of everything",
    "of the device's page, which stays",
];

/// Which part it is, from 1 on.
static PART: Line = Line::new();
static DONE: Line = Line::new();
/// By part: the longest read, the longest `dsb` with its `TLBI`, how many of those, and the latest sleeper.
static MOST: [[AtomicU64; 4]; PARTS.len()] =
    [const { [const { AtomicU64::new(0) }; 4] }; PARTS.len()];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    gic::start();
    together(CPUS);
    let device = reach::<u32>(LATE);
    for (part, most) in (1..).zip(&MOST) {
        PART.set(part);
        for _ in 0..READS {
            let since = now();
            // SAFETY: reads a register of a device, which does nothing else.
            unsafe { device.read_volatile() };
            most[0].fetch_max(now() - since, SeqCst);
        }
    }
    PART.set(PARTS.len() as u64 + 1);
    DONE.wait_for(|done| done == CPUS - 1);
    let hz = read!("cntfrq_el0");
    for (name, most) in PARTS.iter().zip(&MOST) {
        let [read, wait, times, late] = most.each_ref().map(|its| its.load(SeqCst));
        let [read, wait, late] = [read, wait, late].map(|ticks| ticks * 1000 / (hz / 1000));
        say!(
            "a TLBI {name}: {wait} us at most, of {times}; a sleeper {late} us late at most; a read of the device {read} us"
        );
    }
}

pub(crate) fn other(number: usize) -> ! {
    let hz = read!("cntfrq_el0");
    if number > 1 {
        gic::join();
        gic::mark(gic::ENABLE, VIRTUAL);
    }
    let device = reach::<u32>(LATE).addr() as u64;
    loop {
        // What begins in one part counts for that.
        let part = PART.get() as usize;
        if part > PARTS.len() {
            break;
        }
        let Some(most) = part.checked_sub(1).map(|part| &MOST[part]) else {
            continue;
        };
        let since = now();
        if number > 1 {
            sleep(10);
            most[3].fetch_max((now() - since).saturating_sub(hz / 100), SeqCst);
            continue;
        }
        match part {
            1 => maintain!("tlbi vae1is", NOWHERE),
            2 => maintain!("tlbi vmalle1is"),
            _ => maintain!("tlbi vaae1is", device << 8 >> 20),
        }
        most[1].fetch_max(now() - since, SeqCst);
        most[2].fetch_add(1, SeqCst);
        while now() - since < hz / 1000 {
            core::hint::spin_loop();
        }
    }
    DONE.add(1);
    cpu_off()
}
