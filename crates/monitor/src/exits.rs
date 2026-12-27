//! What the monitor leaves the virtual machine for by itself, how often and how long: with the feature `counts`.
//!
//! The time is from right before the instruction to right behind it, so it has the CPU's way out and back, what KVM or
//! the VMM did, and whatever else the host did meanwhile. When KVM says that the host had other work for the CPU then, it
//! is told apart. Where the CPU does the thing itself, as an interrupt controller of its own, that shows by the time:
//! some tens of ns, where an exit takes a microsecond.
//!
//! What it can't show: `hlt`, which `- asleep` is for, the calls to the VMM, and what the host does by itself: its own
//! interrupts and page faults. KVM's statistics have their number.
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::counts::Exit;
use crate::x86::rdtsc;
use crate::{log, patience, start};

/// Of each [`Exit`].
const NAMES: [&str; 4] = [
    "the timer is set or taken back",
    "the end of an interrupt is told, and not in memory",
    "an interrupt is sent",
    "an access to a device",
];

/// How often and how many cycles, and the same for those with other work for the CPU.
struct Sum([AtomicU64; 4]);

static SUMS: [Sum; NAMES.len()] = [const { Sum([const { AtomicU64::new(0) }; 4]) }; NAMES.len()];

/// The interrupts that all vCPUs have taken, by vector from 0xe0 on.
static TAKEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn taken(vector: u8) {
    TAKEN[usize::from(vector - abi::VECTOR)].fetch_add(1, Relaxed);
}

/// Runs what leaves the machine.
pub(crate) fn timed<T>(what: Exit, run: impl FnOnce() -> T) -> T {
    let (stolen, from) = (patience::stolen(), rdtsc());
    let done = run();
    let cycles = rdtsc() - from;
    let at = if patience::stolen() == stolen { 0 } else { 2 };
    let sum = &SUMS[what as usize].0;
    sum[at].fetch_add(1, Relaxed);
    sum[at + 1].fetch_add(cycles, Relaxed);
    done
}

pub(crate) fn tell() {
    let mhz = (start::boot().tsc_hz / 1_000_000).max(1);
    for (sum, name) in SUMS.iter().zip(NAMES) {
        let [times, cycles, late, late_cycles] = [0, 1, 2, 3].map(|at| sum.0[at].load(Relaxed));
        if times + late != 0 {
            log::log!(
                "counts: exits: {times:>10} times {:>8} ns  {name}; the host had other work in {late} more, {} us",
                cycles * 1000 / times.max(1) / mhz,
                late_cycles / mhz
            );
        }
    }
    let [vmm, request, timer, look] = [0, 1, 2, 3].map(|at| TAKEN[at].load(Relaxed));
    log::log!(
        "counts: exits: interrupts taken: {vmm} of the VMM's, {request} requests, {timer} of the timer's, {look} calls"
    );
}
