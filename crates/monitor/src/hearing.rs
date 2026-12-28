//! For how long a vCPU heard nothing: no interrupt of a device, of its timer or of another vCPU came through to it. While one is deaf
//! macOS may stand as a whole, as it holds a lock or gets the screen's interrupts. An outside tester saw freezes of seconds that no log
//! told of, so this is in every build and says so in the log.
//!
//! Two things tell. What may take long is [timed](during): an access that the VMM answers, the translation file, and work that a vCPU does
//! while it has no other. And each interrupt of the [timer](timer) says how late it came: that has whatever nobody thought of, such as a page of
//! ours or of the guest's that the host had to fetch from a disk, but only while the vCPU waits for its timer.
//!
//! All of these leave the virtual machine or are far longer than the two looks at the clock.
use core::fmt::{Display, Formatter};
use core::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{Relaxed, Release},
};

use crate::percpu::me;
use crate::{log, patience, start, x86};

/// What a vCPU was in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum What {
    /// The VMM answers an access to a device.
    Device,
    /// It asks for something of the translation file.
    File,
    /// Work that can wait, with interrupts off.
    Spare,
    /// It sleeps for want of work, and its timer was to wake it.
    Asleep,
    /// Anything else: its timer came late.
    Else,
}

const ALL: [What; 5] = [
    What::Device,
    What::File,
    What::Spare,
    What::Asleep,
    What::Else,
];

impl Display for What {
    fn fmt(&self, to: &mut Formatter<'_>) -> core::fmt::Result {
        to.write_str(match self {
            What::Device => "at a device",
            What::File => "for the translation file",
            What::Spare => "in spare work",
            What::Asleep => "in its sleep",
            What::Else => "in something else",
        })
    }
}

/// So many milliseconds are long: a frame of the screen is late by then.
const LONG: u64 = 20;
/// Those of so many are told as they come, the first [`TOLD`].
const TELL: u64 = 100;
const TOLD: u32 = 50;

struct Sum {
    most: AtomicU64,
    /// How many were long, and how long together.
    long: AtomicU64,
    all: AtomicU64,
}

static SUMS: [Sum; ALL.len()] = [const {
    Sum {
        most: AtomicU64::new(0),
        long: AtomicU64::new(0),
        all: AtomicU64::new(0),
    }
}; ALL.len()];
static LINES: AtomicU32 = AtomicU32::new(0);
static BEGAN: AtomicU64 = AtomicU64::new(0);

/// One vCPU's, which it alone writes.
struct Own {
    /// What it is in, and 1; or 0.
    doing: AtomicU8,
    /// Since when its timer is to come.
    set: AtomicU64,
    /// For how many ns the host had no CPU for it until its timer came last.
    stolen: AtomicU64,
    /// What a handler of an interrupt has found and can't say, as the log may be held by whom it interrupted.
    unsaid: AtomicBool,
    late: AtomicU64,
    late_in: AtomicU8,
    taken: AtomicU64,
}

static OWN: [Own; abi::MAX_CPUS as usize] = [const {
    Own {
        doing: AtomicU8::new(0),
        set: AtomicU64::new(0),
        stolen: AtomicU64::new(0),
        unsaid: AtomicBool::new(false),
        late: AtomicU64::new(0),
        late_in: AtomicU8::new(0),
        taken: AtomicU64::new(0),
    }
}; abi::MAX_CPUS as usize];

fn own() -> &'static Own {
    &OWN[me().number as usize]
}

/// The machine starts now.
pub(crate) fn begin() {
    BEGAN.store(x86::rdtsc(), Relaxed);
}

fn milliseconds(cycles: u64) -> u64 {
    cycles / (start::boot().tsc_hz / 1000).max(1)
}

/// Does `run`, in which this vCPU may hear nothing. One in another counts as that.
pub(crate) fn during<T>(what: What, run: impl FnOnce() -> T) -> T {
    let own = own();
    let outer = own.doing.load(Relaxed);
    if outer != 0 {
        return run();
    }
    own.doing.store(what as u8 + 1, Relaxed);
    let (from, stolen) = (x86::rdtsc(), patience::stolen());
    let done = run();
    let took = x86::rdtsc() - from;
    own.doing.store(0, Relaxed);
    if note(what, took) {
        tell(what, took, patience::stolen() - stolen);
    }
    done
}

/// Does `run`, in which the VMM stops the whole machine for as long as it likes: that counts as nothing.
pub(crate) fn stopped(run: impl FnOnce()) {
    let own = own();
    own.doing.store(u8::MAX, Relaxed);
    run();
    own.doing.store(0, Relaxed);
    own.set.store(x86::rdtsc(), Relaxed);
}

/// This vCPU's timer is set now.
pub(crate) fn set() {
    own().set.store(x86::rdtsc(), Relaxed);
}

/// The timer's interrupt has come, which was to come at `at`. For its handler, with interrupts off.
pub(crate) fn timer(at: u64) {
    let own = own();
    let stolen = patience::stolen();
    let before = own.stolen.swap(stolen, Relaxed);
    // What is timed says so itself.
    if at == 0 || own.doing.load(Relaxed) != 0 {
        return;
    }
    // One that is set for a time that is over comes at once.
    let since = at.max(own.set.load(Relaxed));
    let late = x86::rdtsc().saturating_sub(since);
    let what = if patience::is_asleep(me().number as usize) {
        What::Asleep
    } else {
        What::Else
    };
    if note(what, late) {
        own.late.store(late, Relaxed);
        own.late_in.store(what as u8, Relaxed);
        own.taken.store(stolen - before, Relaxed);
        own.unsaid.store(true, Relaxed);
    }
}

/// Says what its timer's handler has found. For a vCPU without work.
pub(crate) fn say() {
    let own = own();
    if own.unsaid.load(Relaxed) {
        own.unsaid.store(false, Relaxed);
        let what = ALL[usize::from(own.late_in.load(Relaxed))];
        tell(what, own.late.load(Relaxed), own.taken.load(Relaxed));
    }
}

/// Counts it. Whether it is worth a line.
fn note(what: What, took: u64) -> bool {
    let sum = &SUMS[what as usize];
    if took > sum.most.load(Relaxed) {
        sum.most.fetch_max(took, Relaxed);
    }
    let took = milliseconds(took);
    if took < LONG {
        return false;
    }
    sum.long.fetch_add(1, Relaxed);
    sum.all.fetch_add(took, Relaxed);
    took >= TELL
}

fn tell(what: What, took: u64, stolen: u64) {
    let line = LINES.fetch_add(1, Release);
    if line >= TOLD {
        return;
    }
    let end = if line + 1 == TOLD {
        "; no more of these are told"
    } else {
        ""
    };
    log::log!(
        "monitor: vCPU {} heard nothing for {} ms {what}, until {} ms after the start; the host had no CPU for it for {} ms{end}",
        me().number,
        milliseconds(took),
        milliseconds(x86::rdtsc() - BEGAN.load(Relaxed)),
        stolen / 1_000_000,
    );
}

/// The machine's end: the longest of each kind in microseconds, and how many were long.
pub(crate) fn tell_all() {
    let most = |what: What| {
        let most = SUMS[what as usize].most.load(Relaxed);
        most / (start::boot().tsc_hz / 1_000_000).max(1)
    };
    let long = |what: What| {
        let sum = &SUMS[what as usize];
        (sum.long.load(Relaxed), sum.all.load(Relaxed))
    };
    let [device, file, spare, asleep, other] = ALL.map(most);
    log::log!(
        "monitor: the longest that a vCPU heard nothing: {device} us at a device, {file} for the translation file, {spare} in spare work, {asleep} in its sleep, {other} in something else"
    );
    for (what, (times, all)) in ALL.map(|what| (what, long(what))) {
        if times != 0 {
            log::log!("monitor: {times} times over {LONG} ms {what}, {all} ms in all");
        }
    }
}
