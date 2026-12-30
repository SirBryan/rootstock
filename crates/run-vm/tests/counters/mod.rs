//! Whether the time-stamp counters of this host's CPUs are in step. A guest reads its clock from them, so where one steps back, the
//! guest's does. Linux looks at them once, as it starts. A host that is a virtual machine itself can lose step later: on one of
//! GitHub's, with a Xeon Platinum 8370C, one CPU got some 65 ticks ahead of the others within two minutes (29 December 2026).
use std::arch::x86_64::{_mm_lfence, _rdtsc};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::thread::{scope, sleep};
use std::time::Duration;

/// How long it takes to compare all of them, each two in turn.
const LONG: Duration = Duration::from_secs(10);

/// Of a host with more CPUs, so many are compared.
const MOST: usize = 16;

/// What a CPU has read last. In a cache line of its own.
#[repr(align(128))]
#[derive(Default)]
struct Last(AtomicU64);

/// What one CPU saw as it read its own counter behind another's.
struct Seen {
    /// How often it had less than what the other had read before, and by how much at the most.
    behind: u64,
    most: u64,
    /// The least that it was ahead, which is less than nothing if it was behind.
    least: i64,
}

/// What came of a comparison.
pub(crate) struct Compared {
    /// Any program on this host sees time step back, a guest's too.
    pub(crate) is_out_of_step: bool,
    pub(crate) text: String,
}

/// Compares them, for whoever has seen a guest's time step back.
pub(crate) fn compared() -> Compared {
    let cpus = own_cpus();
    let pairs: Vec<_> = (cpus.iter().enumerate())
        .flat_map(|(n, &one)| cpus[n + 1..].iter().map(move |&two| [one, two]))
        .collect();
    let each = LONG / u32::try_from(pairs.len()).unwrap_or(u32::MAX).max(1);
    let (mut text, mut least, mut looked) = (String::new(), i64::MAX, 0);
    for pair in pairs {
        let Some(seen) = compare(pair, 0, each) else {
            continue;
        };
        looked += 1;
        for (seen, [own, other]) in seen.iter().zip([pair, [pair[1], pair[0]]]) {
            least = least.min(seen.least);
            if seen.behind != 0 {
                let _ = writeln!(
                    text,
                    "this host's own counters are out of step: CPU {own} was behind what CPU {other} had just read {} times, by up to {} ticks",
                    seen.behind, seen.most
                );
            }
        }
    }
    if looked == 0 {
        return Compared {
            is_out_of_step: false,
            text: "this host's own counters could not be compared".to_owned(),
        };
    }
    let is_out_of_step = !text.is_empty();
    if !is_out_of_step {
        text = format!(
            "this host's own counters are in step now: in {looked} pairs of CPUs each was at least {least} ticks ahead of what the other had just read"
        );
    }
    Compared {
        is_out_of_step,
        text,
    }
}

/// The CPUs that this process may run on.
fn own_cpus() -> Vec<usize> {
    // SAFETY: a set of CPUs is made of numbers alone, and 0 is one.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: the kernel writes no more than the size that it is given, which is the set's.
    let answer = unsafe { libc::sched_getaffinity(0, size_of_val(&set), &raw mut set) };
    if answer != 0 {
        return Vec::new();
    }
    (0..8 * size_of_val(&set))
        // SAFETY: the number is less than the set has bits.
        .filter(|&cpu| unsafe { libc::CPU_ISSET(cpu, &set) })
        .take(MOST)
        .collect()
}

/// Has this thread run on this CPU alone, if it may.
fn stay_on(cpu: usize) -> bool {
    // SAFETY: as above.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: the number is one of a set of the same size.
    unsafe { libc::CPU_SET(cpu, &mut set) };
    // SAFETY: the kernel reads no more than the size that it is given, which is the set's.
    unsafe { libc::sched_setaffinity(0, size_of_val(&set), &raw const set) == 0 }
}

/// Two CPUs that read their counters for that long, each against what the other has read last. The first one's is taken for `late` less than it is.
fn compare([one, two]: [usize; 2], late: u64, long: Duration) -> Option<[Seen; 2]> {
    let (last, over) = (<[Last; 2]>::default(), AtomicBool::new(false));
    scope(|scope| {
        let first = scope.spawn(|| reads(one, late, &last[0], &last[1], &over));
        let second = scope.spawn(|| reads(two, 0, &last[1], &last[0], &over));
        sleep(long);
        over.store(true, SeqCst);
        Some([first.join().ok()??, second.join().ok()??])
    })
}

fn reads(cpu: usize, late: u64, own: &Last, other: &Last, over: &AtomicBool) -> Option<Seen> {
    if !stay_on(cpu) {
        return None;
    }
    let mut seen = Seen {
        behind: 0,
        most: 0,
        least: i64::MAX,
    };
    while !over.load(SeqCst) {
        let before = other.0.load(SeqCst);
        // As translated code has it for a guest: the load is over by then, and nothing holds back what follows.
        // SAFETY: every x86-64 CPU has the instruction.
        unsafe { _mm_lfence() };
        // SAFETY: Linux lets programs read the counter.
        let now = unsafe { _rdtsc() }.wrapping_sub(late);
        if before != 0 {
            let ahead = now.wrapping_sub(before).cast_signed();
            seen.least = seen.least.min(ahead);
            if ahead < 0 {
                seen.behind += 1;
                seen.most = seen.most.max(ahead.unsigned_abs());
            }
        }
        own.0.store(now, SeqCst);
    }
    Some(seen)
}

#[test]
fn a_counter_that_is_behind_is_found() {
    const LATE: u64 = 1 << 32;
    let cpus = own_cpus();
    let [one, two, ..] = cpus[..] else {
        return;
    };
    let mut long = Duration::from_millis(50);
    // On a full host the two may not run at the same time at first.
    while long < Duration::from_secs(20) {
        let [first, second] = compare([one, two], LATE, long).unwrap();
        if first.behind != 0 {
            assert!(first.most > LATE / 2, "by {} ticks", first.most);
            assert_eq!(second.behind, 0, "by {} ticks", second.most);
            return;
        }
        long *= 2;
    }
    panic!("the two never read one behind the other");
}
