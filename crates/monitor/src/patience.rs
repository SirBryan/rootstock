//! Waiting for another vCPU.
//!
//! It takes about a microsecond while both run. But the host may have put the other one off its CPU, and then a waiter
//! that spins keeps a CPU from the very vCPU it waits for, for as long as the host lets a thread run: milliseconds. KVM
//! marks the vCPUs that do not run, in memory each of them names ("steal time": its documentation, under
//! `virt/kvm/x86`). So a waiter [naps](nap) when whom it waits for has no CPU, and so does one that has just done what it
//! was asked for, when the waiter has none: it would keep its own as long as the host lets it. A nap takes the vCPU off
//! its CPU for certain. KVM's hypercall that asks the host to run another one often does nothing.
//!
//! While each vCPU has a CPU, all this is a look at the marks at every 16th turn of a wait. Where KVM does not mark,
//! waiters spin.
use core::cell::UnsafeCell;
use core::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU64,
    Ordering::{Relaxed, SeqCst},
    fence,
};

use crate::apic;
use crate::counts;
use crate::percpu::{me, taken_all};
use crate::start::{boot, physical};
use crate::x86::{self, rdtsc, wrmsr};

/// Of a waiting loop, how many turns pass between two looks at who does not run.
const TURNS: u32 = 16;

/// What KVM keeps about a vCPU, at the place and in the form it documents.
#[repr(C, align(64))]
struct StealTime {
    /// The ns for which the vCPU could have run but had no CPU.
    stolen: AtomicU64,
    _version: UnsafeCell<[u32; 2]>,
    /// Not 0 while the vCPU does not run, be it put off or asleep.
    preempted: AtomicU8,
    _rest: UnsafeCell<[u8; 47]>,
}

/// For how many ns the host had no CPU for this vCPU so far.
#[cfg(feature = "counts")]
pub(crate) fn stolen() -> u64 {
    own().kvm.stolen.load(Relaxed)
}

// SAFETY: what is no atomic is KVM's alone, and nobody here reads it.
unsafe impl Sync for StealTime {}

#[repr(C)]
pub(crate) struct Seen {
    kvm: StealTime,
    /// It does not run because it has nothing to do.
    asleep: AtomicBool,
    /// It waits for others to do something.
    waiting: AtomicBool,
}

impl Seen {
    #[cfg(feature = "counts")]
    pub(crate) fn them(&self) -> counts::Them {
        if self.asleep.load(Relaxed) {
            counts::Them::Asleep
        } else if self.kvm.preempted.load(Relaxed) != 0 {
            counts::Them::PutOff
        } else {
            counts::Them::Runs
        }
    }
}

static ALL: [Seen; abi::MAX_CPUS as usize] = [const {
    Seen {
        kvm: StealTime {
            stolen: AtomicU64::new(0),
            _version: UnsafeCell::new([0; 2]),
            preempted: AtomicU8::new(0),
            _rest: UnsafeCell::new([0; 47]),
        },
        asleep: AtomicBool::new(false),
        waiting: AtomicBool::new(false),
    }
}; abi::MAX_CPUS as usize];

/// Has KVM mark this vCPU whenever it does not run.
pub(crate) fn init() {
    const STEAL_TIME: u32 = 1 << 5;
    const MSR_STEAL_TIME: u32 = 0x4b56_4d03;
    const ON: u64 = 1;
    if x86::kvm_features() & STEAL_TIME == 0 {
        return;
    }
    let at = physical(&raw const own().kvm);
    // SAFETY: the feature is there. The memory is a static of the image, laid out as KVM wants it, and nothing else ever
    // is there, as the monitor stays for as long as the vCPU does.
    unsafe { wrmsr(MSR_STEAL_TIME, at | ON) };
}

fn own() -> &'static Seen {
    &ALL[me().number as usize]
}

/// The vCPU's number and 1, or what is no vCPU's before all have an area to read it from.
pub(crate) fn name() -> u32 {
    if ALL_THERE.load(Relaxed) {
        me().number + 1
    } else {
        u32::MAX
    }
}

static ALL_THERE: AtomicBool = AtomicBool::new(false);

/// From here on every vCPU has its area.
pub(crate) fn all_there() {
    ALL_THERE.store(true, Relaxed);
}

/// One turn of a loop that waits until those of the other vCPUs that are `wanted` have answered a request. The next
/// [`done`] ends the wait.
pub(crate) fn pause_for(wanted: impl Fn(u32) -> bool) {
    counts::waits_for(&wanted, || {
        if turn() {
            own().waiting.store(true, Relaxed);
            nap_for(|cpu, _| wanted(cpu));
        }
    });
}

/// Whether vCPU `cpu`, which this one has sent an interrupt, is off its CPU. Then it runs nothing before that interrupt
/// if it takes interrupts: KVM marks it only once it is out of the guest, takes the mark away before it looks for
/// interrupts, and delivers those as it lets it in. `sti` and `iretq` with one waiting run no instruction of a unit either.
pub(crate) fn is_held(cpu: usize) -> bool {
    // The interrupt is there for KVM to see before the mark is read.
    fence(SeqCst);
    ALL[cpu].kvm.preempted.load(SeqCst) != 0
}

/// Whatever this vCPU waited for, it goes on.
pub(crate) fn done() {
    if own().waiting.load(Relaxed) {
        own().waiting.store(false, Relaxed);
    }
}

/// One turn of a loop that waits for a lock, whose holder has that [`name`].
pub(crate) fn pause_for_holder(holder: u32) {
    counts::waits(|| {
        if turn() {
            nap_for(|cpu, _| cpu + 1 == holder);
        }
    });
}

/// The same where nobody knows who holds it.
pub(crate) fn pause_for_lock() {
    counts::waits(pause_for_unknown);
}

/// One turn of a loop that waits for some vCPU, which does not wait itself.
pub(crate) fn pause_for_unknown() {
    if turn() {
        nap_for_unknown();
    }
}

/// Naps if some vCPU that does not wait itself has something to do but no CPU, for one that has already waited for an
/// unknown one.
pub(crate) fn nap_for_unknown() {
    nap_for(|_, seen| !seen.waiting.load(Relaxed));
}

/// Whether it is time to see who runs.
fn turn() -> bool {
    core::hint::spin_loop();
    let turns = me().turns.get().wrapping_add(1);
    me().turns.set(turns);
    turns.is_multiple_of(TURNS)
}

/// Every vCPU but this one, by number.
pub(crate) fn others() -> impl Iterator<Item = (u32, &'static Seen)> {
    let own = me().number;
    let all = (0..).zip(&ALL).take(boot().cpus as usize);
    all.filter(move |&(cpu, _)| cpu != own)
}

/// Whether some vCPU waits for others and does not run.
pub(crate) fn is_waited_for() -> bool {
    others().any(|(_, seen)| {
        seen.waiting.load(Relaxed)
            && (seen.kvm.preempted.load(Relaxed) != 0 || seen.asleep.load(Relaxed))
    })
}

/// Naps, again and again until those run that wait for others. The host may have other programs to run in place of them,
/// so it is not for long.
pub(crate) fn nap_until_waiters_run() {
    let end = rdtsc() + 8 * nap_length();
    loop {
        nap();
        if !is_waited_for() || rdtsc() >= end {
            return;
        }
    }
}

/// Naps if one of the vCPUs that are `wanted` has something to do but no CPU.
fn nap_for(wanted: impl Fn(u32, &Seen) -> bool) {
    if others().any(|(cpu, seen)| {
        seen.kvm.preempted.load(Relaxed) != 0 && !seen.asleep.load(Relaxed) && wanted(cpu, seen)
    }) {
        nap();
    }
}

/// 20 microseconds: some switches from one thread to another.
pub(crate) fn nap_length() -> u64 {
    boot().tsc_hz / 50_000
}

/// Leaves the CPU to others for a moment, or until an interrupt comes. The timer still comes when it was to.
pub(crate) fn nap() {
    let me = me();
    let until = rdtsc() + nap_length();
    let before = me.timer.get();
    if before != 0 && before <= until {
        sleep();
        return;
    }
    let taken = || {
        let timer = me.taken[usize::from(apic::TIMER - 0xe0)].load(Relaxed);
        (taken_all(), timer)
    };
    let (marks, noted, (all, timer)) = (me.marks.get(), me.way.take_noted(), taken());
    apic::deadline(until);
    sleep();
    // If the host kept the vCPU from running until the other deadline had passed as well, the nap's interrupt is as good
    // as that one's: it has been told, or waits to be taken.
    if before != 0 && rdtsc() >= before {
        return;
    }
    if me.timer.get() != before {
        apic::deadline(before);
    }
    // The timer's interrupt was the nap's own, so nobody is to be told of it.
    if taken() == (all + 1, timer + 1) {
        me.marks.set(marks);
        me.way.take_noted();
    }
    if noted {
        me.way.note();
    }
}

/// [`x86::sleep`], during which this vCPU needs no CPU.
pub(crate) fn sleep() {
    let asleep = &own().asleep;
    asleep.store(true, Relaxed);
    x86::sleep();
    asleep.store(false, Relaxed);
}
