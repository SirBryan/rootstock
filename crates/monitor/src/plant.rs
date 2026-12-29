//! Has the [checks](crate::checks) something to find: some `tlbi`s and `ic`s say that they are worked off long before they are. For the
//! tests of the checks alone, in a build for self-tests that has the checks: nobody else can ask for it.
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::Relaxed;

use cache::Moment;
use mmu::Op;

use crate::log::log;
use crate::said::Place;
use crate::{apic, checks, start, x86};

/// Where a machine says at its start what is late: a bit of what is to be in `x0` then. The ARM code doesn't [get](without) it.
const IC_FOR_ALL: u64 = 1 << 61;
const TLBI: u64 = 1 << 62;
const IC: u64 = 1 << 63;
/// Every so many of them, of those for all vCPUs. The programs name a page several times in a row, always in the same order.
const EVERY: u64 = 23;
/// Until so many have been noticed. Many a one leaves nothing that is wrong: a program names a page whose words are as they were, or that
/// nobody has run since the last time. Of the `ic`s by address in `recode`, the first 100 are such.
/// If none is noticed, it goes on to the program's end: in `recode` 183 are late then, 7 s in all.
const MOST: u64 = 10;
/// For so many milliseconds. A vCPU whose host has no CPU for it should have had one by then.
const LATE: u64 = 40;

/// The `x0` that the machine's code starts with. The programs of `bare` would take these bits for hours to rest before their end.
pub(crate) fn without(x0: u64) -> u64 {
    x0 & !(IC_FOR_ALL | TLBI | IC)
}

/// So many were noticed.
static NOTICED: AtomicU64 = AtomicU64::new(0);

fn is_next(which: u64) -> bool {
    static TURN: AtomicU64 = AtomicU64::new(1);
    start::boot().arm_x0 & which != 0
        && NOTICED.load(Relaxed) < MOST
        && TURN.fetch_add(1, Relaxed).is_multiple_of(EVERY)
}

/// So many vCPUs have one that is late now.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Whether one is late now. Then every entry is looked at: what it has left is there for a moment only.
pub(crate) fn is_any() -> bool {
    WAITING.load(Relaxed) != 0
}

/// A `tlbi` for all vCPUs is about to take the marks. `number`: the cache's.
pub(crate) fn tlbi(number: u64, op: Op) {
    if is_next(TLBI) {
        checks::unmapped(number, op, None);
        wait();
    }
}

/// EL1's `ic` that began behind the moment `began` is about to drop units.
pub(crate) fn ic(place: Place, began: Moment) {
    if is_next(if place == Place::All { IC_FOR_ALL } else { IC }) {
        checks::dropped(place, began);
        wait();
    }
}

/// The others leave their units again and again meanwhile, and are looked at as they go in.
#[expect(clippy::disallowed_methods, reason = "for a time, in a test")]
fn wait() {
    let before = checks::ALARMS.load(Relaxed);
    WAITING.fetch_add(1, Relaxed);
    let ms = start::boot().tsc_hz / 1000;
    let start = x86::rdtsc();
    let mut next = 0;
    while x86::rdtsc() - start < LATE * ms {
        if x86::rdtsc() - start > next {
            next += ms / 5;
            apic::send_others(apic::REQUEST);
        }
        core::hint::spin_loop();
    }
    WAITING.fetch_sub(1, Relaxed);
    // From these lines a machine that is slow is told from one that hangs.
    let (at, looks) = (x86::rdtsc() / ms, checks::LOOKS.load(Relaxed));
    let noticed = checks::ALARMS.load(Relaxed) - before;
    NOTICED.fetch_add(u64::from(noticed != 0), Relaxed);
    log!("checks: one was late until {at} ms, {noticed} times noticed, {looks} looks so far");
}
