//! Requests that a `dsb` sends late.
//!
//! An interrupt nearly always comes before the vCPU that sent it goes on, as KVM delivers it during the send. So a `dsb` that asks the
//! others and then waits for nobody is right by luck in nearly every run, though a CPU that is busy with something else would answer it
//! late. Here one request in [`EVERY`] isn't sent at once but by [`turn`], some 20 to 50 us into the wait for its answers. A `dsb` that waits
//! only takes longer by that. One that doesn't wait returns while the others still go through what it dropped, which the programs of
//! `bare` see: `allocator` first.
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::apic;
use crate::percpu::me;
use crate::start::boot;
use crate::x86::rdtsc;

const EVERY: u64 = 64;

/// What a vCPU has still to send, each vCPU its own.
struct Late {
    requests: AtomicU64,
    /// To whom, a bit each by number.
    to: AtomicU64,
    /// From when on, by the CPU's clock.
    at: AtomicU64,
}

static ALL: [Late; abi::MAX_CPUS as usize] = [const {
    Late {
        requests: AtomicU64::new(0),
        to: AtomicU64::new(0),
        at: AtomicU64::new(0),
    }
}; abi::MAX_CPUS as usize];

fn own() -> &'static Late {
    &ALL[me().number as usize]
}

/// Asks `cpus`, a bit each by number, now or in a while.
pub(crate) fn request(cpus: u64) {
    let own = own();
    // Whoever waits for this one may need the one before too.
    let cpus = cpus | own.to.swap(0, Relaxed);
    let number = own.requests.fetch_add(1, Relaxed);
    if number % EVERY != EVERY - 1 {
        return apic::send_set(cpus, apic::REQUEST);
    }
    let us = 20 + number / EVERY * 7 % 31;
    own.at
        .store(rdtsc() + boot().tsc_hz / 1_000_000 * us, Relaxed);
    own.to.store(cpus, Relaxed);
}

/// Whether vCPU `cpu` has still to be asked by this one: then it isn't held up by an interrupt that waits for it.
pub(crate) fn has_to_ask(cpu: usize) -> bool {
    own().to.load(Relaxed) >> cpu & 1 != 0
}

/// One turn of a wait: sends what is due.
pub(crate) fn turn() {
    let own = own();
    if own.to.load(Relaxed) != 0 && rdtsc() >= own.at.load(Relaxed) {
        apic::send_set(own.to.swap(0, Relaxed), apic::REQUEST);
    }
}
