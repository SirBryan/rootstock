//! Where each vCPU's time goes, by instruction: one of the CPU's own counters interrupts it, once in so many of what it counts,
//! whatever it is doing. The host's tools see where a program is, but not where ring 0 is, and neither says which ARM
//! instruction that is.
//!
//! The interrupt is an NMI, as this program takes no other while it works. A halted CPU counts nothing, so sleep isn't
//! sampled. Where the host gives the machine no such counters, there are no samples.
//!
//! It counts one [`Event`] at a time, each for some milliseconds in turn, and a second counter says how many cycles that were.
//! With several that interrupt at once, KVM loses the interrupts of some, and gives nothing to one if the host has a counter
//! for itself.
//!
//! The log gets lines of these forms each time the counts are told, with places and how many samples each had since the last
//! time, as hexadecimal numbers. EVENT is the name of an [`Event`]:
//!
//! | Line | Places |
//! |---|---|
//! | `samples: EVENT in N cycles, one of P` | none: N cycles, all vCPUs' together, were watched for this event. A place with S samples had S x P of it in them |
//! | `samples: EVENT el1` | instructions of the ARM system's kernel, by address, without its top seven bits |
//! | `samples: EVENT el0` | those of its programs |
//! | `samples: EVENT el1-words`, `el0-words` | the same samples by the word of the instruction that had just ended, whatever its address |
//! | `samples: EVENT monitor` | this program, counted from its first byte: the linker's file names the functions. From bit 24 on, the last call before it that is on the stack |
//! | `samples: EVENT between` | code that is no unit's: 1 in the lowest bit is EL1's. Above it the number of a stub from 100 on, 1 for a gate that is entered, 2 for one that is shut, or 0 |

use alloc::collections::BTreeMap;
use core::cell::Cell;
use core::fmt::{self, Display, Formatter};
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::vcpus::El;
use crate::x86::{self, cpuid, rdmsr, wrmsr};
use crate::{code, guest, heap, host, log, percpu, start, traps, way};

/// Of each vCPU's samples until they are told: 512 KiB of them.
const ORDER: usize = 7;
const ROOM: u64 = (4096 << ORDER) / 8;
/// The counters' bits.
const WIDTH: u32 = 48;
/// So many places are in one line.
const A_LINE: usize = 64;

/// What one counter counts, and how it is asked for on AMD's CPUs since Zen 4 and on Intel's since the 12th generation.
struct Event {
    name: &'static str,
    /// It interrupts once in so many: a prime.
    period: u64,
    amd: u64,
    intel: u64,
}
const fn event(name: &'static str, period: u64, amd: u64, intel: u64) -> Event {
    Event {
        name,
        period,
        amd,
        intel,
    }
}
const EVENTS: [Event; 9] = [
    // While the CPU isn't halted: some thousand samples a second.
    event("cycles", 4_000_037, 0x76, 0x3c),
    // The host's.
    event("instructions", 4_000_037, 0xc0, 0xc0),
    // Cycles in which nothing ended as what is oldest waits for memory: for any on AMD's, for what the second cache doesn't have
    // on Intel's.
    event("loads", 2_000_003, 0xa2d6, 0x0500_05a3),
    // Places for an operation, six in a cycle, that got none because the next instructions weren't there.
    event("starved", 4_000_037, 0x1_0000_01a0, 0x019c),
    // Instructions fetched past the first cache: how often on AMD's, for how many cycles on Intel's.
    event("fetches", 100_003, 0x1_0000_188e, 0x0480),
    // Addresses of instructions that were in no TLB.
    event("walks", 5_003, 0x0f85, 0x0e11),
    // Instructions fetched past the second cache.
    event("far-fetches", 20_011, 0x0164, 0x2424),
    // Addresses of data that were in no TLB.
    event("data-walks", 20_011, 0xf045, 0x0e12),
    // Loads that had to wait for a store before them to reach the cache, as it did not hold all that they read.
    event("unforwarded", 5_003, 0x0224, 0x8203),
];
/// The events in turn. Half of the time is for cycles, which the others are compared with.
const TURNS: [usize; 16] = [0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8];
/// A turn takes so many cycles, and until the next sample.
const TURN: u64 = 40_000_000;

/// The registers of the CPU's counters, and whether it is an Intel CPU.
#[derive(Clone, Copy)]
struct Counters {
    /// Of the first, which interrupts, and how far those of the second are behind them.
    select: u32,
    count: u32,
    step: u32,
    /// The registers that turn all counters on, and take back that some ran over, where there are such.
    global: Option<(u32, u32)>,
    intel: bool,
}

fn counters() -> Option<Counters> {
    const LEAF: u32 = 0x8000_0022;
    const AMD: Counters = Counters {
        select: 0xc001_0200,
        count: 0xc001_0201,
        step: 2,
        global: None,
        intel: false,
    };
    if cpuid(0x8000_0000, 0).eax >= LEAF && cpuid(LEAF, 0).eax & 1 != 0 {
        return Some(Counters {
            global: Some((0xc000_0301, 0xc000_0302)),
            ..AMD
        });
    }
    if cpuid(0, 0).eax >= 0xa && cpuid(0xa, 0).eax & 0xff >= 2 {
        return Some(Counters {
            select: 0x186,
            count: 0xc1,
            step: 1,
            global: Some((0x38f, 0x390)),
            intel: true,
        });
    }
    (cpuid(0x8000_0001, 0).ecx & 1 << 23 != 0).then_some(AMD)
}

struct Mine {
    counters: Cell<Option<Counters>>,
    ring: Cell<u64>,
    /// Which of [`TURNS`] it is, and what the second counter said at its start.
    turn: Cell<usize>,
    since: Cell<u64>,
    /// The cycles of each event's turns so far.
    watched: [AtomicU64; EVENTS.len()],
    /// Samples written, and told.
    written: AtomicU64,
    told: AtomicU64,
}
// SAFETY: the cells are the vCPU's own, and set before the first sample; `tell` reads `ring` of those that have samples.
unsafe impl Sync for Mine {}
static ALL: [Mine; abi::MAX_CPUS as usize] = [const {
    Mine {
        counters: Cell::new(None),
        ring: Cell::new(0),
        turn: Cell::new(0),
        since: Cell::new(0),
        watched: [const { AtomicU64::new(0) }; EVENTS.len()],
        written: AtomicU64::new(0),
        told: AtomicU64::new(0),
    }
}; abi::MAX_CPUS as usize];

impl Mine {
    fn samples(&self) -> &'static [AtomicU64] {
        if self.ring.get() == 0 {
            return &[];
        }
        let at = heap::reach(self.ring.get()).cast::<AtomicU64>();
        // SAFETY: so many zeros, which `begin` got for this alone, for good.
        unsafe { slice::from_raw_parts(at, ROOM as usize) }
    }
}

fn mine() -> &'static Mine {
    &ALL[percpu::me().number as usize]
}

const ALWAYS: u64 = 1 << 16 | 1 << 17;
const INTERRUPTS: u64 = 1 << 20;
const ON: u64 = 1 << 22;

/// Has the counter interrupt this vCPU from now on.
pub(crate) fn begin() {
    let mine = mine();
    let Some(counters) = counters().filter(|_| mine.ring.get() == 0) else {
        return;
    };
    let Some(ring) = heap::zeroed(ORDER) else {
        return;
    };
    mine.ring.set(ring);
    mine.counters.set(Some(counters));
    let Counters {
        select,
        count,
        step,
        global,
        ..
    } = counters;
    write([
        Some((count + step, 0)),
        Some((select + step, counters.asks_for(&EVENTS[0]) | ALWAYS | ON)),
    ]);
    watch(mine, counters);
    listen();
    write([global.map(|(all, _)| (all, 0b11))]);
}

impl Counters {
    fn asks_for(&self, event: &Event) -> u64 {
        if self.intel { event.intel } else { event.amd }
    }
}

/// Has the first counter count what the turn is for.
fn watch(mine: &Mine, counters: Counters) {
    let event = &EVENTS[TURNS[mine.turn.get()]];
    write([Some((counters.select, 0))]);
    wind(counters, event);
    let what = counters.asks_for(event) | ALWAYS | INTERRUPTS | ON;
    write([Some((counters.select, what))]);
}

/// Goes on to the next event if this one has had its time.
fn next(mine: &Mine, counters: Counters) {
    // SAFETY: the CPU has the register.
    let now = unsafe { rdmsr(counters.count + counters.step) };
    let took = now.wrapping_sub(mine.since.get()) & ((1 << WIDTH) - 1);
    if took < TURN {
        return;
    }
    mine.since.set(now);
    let turn = mine.turn.get();
    mine.watched[TURNS[turn]].fetch_add(took, Relaxed);
    mine.turn.set((turn + 1) % TURNS.len());
    watch(mine, counters);
}

/// Writes these registers, which the CPU has said that it has.
fn write<const N: usize>(all: [Option<(u32, u64)>; N]) {
    for (register, value) in all.into_iter().flatten() {
        // SAFETY: the registers are those of a counter that this vCPU has for itself, or their entry in its interrupt
        // controller, whose vector stands.
        unsafe { wrmsr(register, value) };
    }
}

/// The first counter interrupts when as many of the event as its period says have come.
fn wind(counters: Counters, event: &Event) {
    let from = event.period.wrapping_neg() & ((1 << WIDTH) - 1);
    // An Intel CPU takes 32 bits and extends their sign.
    let from = if counters.intel {
        from & 0xffff_ffff
    } else {
        from
    };
    write([
        Some((counters.count, from)),
        counters.global.map(|(_, taken)| (taken, 1)),
    ]);
}

/// Lets the counter interrupt. The CPU shuts this when it has.
fn listen() {
    /// The local interrupt controller's entry for the counters.
    const ENTRY: u32 = 0x834;
    const NMI: u64 = 4 << 8;
    write([Some((ENTRY, NMI))]);
}

/// What a sample says: the place in the low bits, above it what that is, and in the top four bits the event.
const KINDS: [&str; 6] = ["monitor", "el0", "el1", "between", "el0-words", "el1-words"];
/// What is behind the kinds of translated code to have those by words.
const WORDS: u64 = 3;
const KIND_AT: u32 = 57;
const EVENT_AT: u32 = 60;
const PLACE: u64 = (1 << KIND_AT) - 1;

/// An NMI: true if this vCPU has counters, as they alone send it one.
pub(crate) fn taken(f: &mut traps::Frame) -> bool {
    let mine = mine();
    let Some(counters) = mine.counters.get() else {
        return false;
    };
    // SAFETY: the CPU has the register.
    let count = unsafe { rdmsr(counters.count) };
    // Else it was on its way when the turn ended.
    if count >> (WIDTH - 1) & 1 == 0 {
        let event = TURNS[mine.turn.get()];
        let (kind, place, word) = place(f);
        keep(mine, event, kind, place);
        if let Some(word) = word {
            keep(mine, event, kind + WORDS, word.into());
        }
        wind(counters, &EVENTS[event]);
        next(mine, counters);
    }
    not_before_sleep(f);
    listen();
    true
}

fn keep(mine: &Mine, event: usize, kind: u64, place: u64) {
    let written = mine.written.load(Relaxed);
    if let Some(to) = mine.samples().get((written % ROOM) as usize) {
        let sample = (event as u64) << EVENT_AT | kind << KIND_AT | place & PLACE;
        to.store(sample, Relaxed);
    }
    mine.written.store(written + 1, Relaxed);
}

/// The kind, the place, and the instruction's word if it is translated code.
fn place(f: &traps::Frame) -> (u64, u64, Option<u32>) {
    let Some(el) = way::running(f) else {
        let at = f.rip.wrapping_sub(start::image());
        return (0, at & 0xff_ffff | called(f) << 24, None);
    };
    let el = u64::from(el == El::El1);
    // SAFETY: the vCPU is in the unit now, if it is in one.
    let origin = |at| unsafe { host::cache().origin(at) };
    match origin(f.rip) {
        Some(here) => {
            // What took long has just ended: the instruction in front of this address, but where a branch led here.
            let last = origin(f.rip - 1).filter(|last| last.unit == here.unit);
            let origin = last.unwrap_or(here.clone());
            let page = origin.key.frame & !3;
            let word = guest::ram(page + (origin.pc - origin.key.va_page));
            // SAFETY: an aligned word of the ARM system's memory, which is mapped for good. Other vCPUs may write it, and
            // whatever is read then is as good.
            let word = word.map(|at| unsafe { at.cast::<u32>().read_volatile() });
            (1 + el, here.pc, word)
        }
        None => (3, el | between(f.rip) << 1, None),
    }
}

/// Which code at `rip` it is that no unit has.
fn between(rip: u64) -> u64 {
    if let Some(number) = code::number_at(rip) {
        return 0x100 + number;
    }
    cache::in_gate(rip, code::byte_at)
        .map_or(0, |in_it| if in_it < cache::GATE_SHUT { 1 } else { 2 })
}

/// The first word on the stack that is an address behind a call: mostly who called the function that was interrupted. 0 if none is near.
fn called(f: &traps::Frame) -> u64 {
    const NEAR: u64 = 48;
    const CALL: u8 = 0xe8;
    let text = start::text();
    let is_call = |at: usize| {
        let direct = at.checked_sub(5).and_then(|from| text.get(from));
        direct == Some(&CALL)
    };
    let words = percpu::on_stack(f.rsp, NEAR);
    words
        .iter()
        .map(|word| word.load(Relaxed).wrapping_sub(start::image()))
        .find(|&at| at < text.len() as u64 && is_call(at as usize))
        .unwrap_or(0)
}

/// Behind `sti` an interrupt waits for one more instruction. If that is `hlt`, it is to be taken there and not here, or the
/// vCPU would sleep though it has come. So both are run again.
fn not_before_sleep(f: &mut traps::Frame) {
    const STI_HLT: [u8; 2] = [0xfb, 0xf4];
    const INTERRUPTS: u64 = 1 << 9;
    let text = start::text();
    let at = f.rip.wrapping_sub(start::image()) as usize;
    let around = at.checked_sub(1).and_then(|from| text.get(from..=at));
    if around == Some(&STI_HLT) {
        f.rip -= 1;
        f.flags &= !INTERRUPTS;
    }
}

/// Places and their samples, as a line has them.
struct Places<'a>(&'a [(u64, u32)]);

impl Display for Places<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.0
            .iter()
            .try_for_each(|(place, samples)| write!(f, " {place:x}:{samples:x}"))
    }
}

/// Writes to the log what came since the last time. One caller at a time.
pub(crate) fn tell() {
    let mut all = BTreeMap::<u64, u32>::new();
    let (mut samples, mut lost) = (0, 0);
    for vcpu in &ALL {
        let (told, written) = (vcpu.told.load(Relaxed), vcpu.written.load(Relaxed));
        let from = told.max(written.saturating_sub(ROOM));
        lost += from - told;
        samples += written - from;
        for n in from..written {
            // Its vCPU may be writing over the oldest.
            let sample = vcpu.samples().get((n % ROOM) as usize);
            let sample = sample.map_or(0, |sample| sample.load(Relaxed));
            *all.entry(sample).or_default() += 1;
        }
        vcpu.told.store(written, Relaxed);
    }
    log::log!(
        "samples: {samples}, {lost} lost, at {} ms",
        x86::rdtsc() / (start::boot().tsc_hz / 1000).max(1)
    );
    for (n, event) in (0..).zip(&EVENTS) {
        let watched = ALL.iter().map(|vcpu| &vcpu.watched[n as usize]);
        let watched: u64 = watched.map(|cycles| cycles.swap(0, Relaxed)).sum();
        log::log!(
            "samples: {} in {watched} cycles, one of {}",
            event.name,
            event.period
        );
        for (kind, name) in (0..).zip(KINDS) {
            let first = n << EVENT_AT | kind << KIND_AT;
            let places = all.range(first..=first | PLACE);
            let mut places = places.map(|(sample, &samples)| (sample & PLACE, samples));
            loop {
                let line: alloc::vec::Vec<_> = places.by_ref().take(A_LINE).collect();
                if line.is_empty() {
                    break;
                }
                log::log!("samples: {} {name}{}", event.name, Places(&line));
            }
        }
    }
}
