//! When every vCPU has let go of what was dropped, and whether a drop overtook a translation.

use alloc::boxed::Box;
use core::ops::RangeInclusive;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

use crate::Key;
use crate::lock::Line;
use crate::orders::step;

/// A point in the order of drops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Moment(pub u64);

impl Moment {
    /// Before every drop: it has always passed.
    pub(crate) const PAST: Moment = Moment(0);
}

/// The clock of drops, and what each vCPU has seen of it.
pub(crate) struct Moments {
    now: Line<AtomicU64>,
    /// The latest moment that somebody has waited for in [`Moments::let_go`].
    awaited: Line<AtomicU64>,
    /// Each vCPU writes its own.
    seen: Box<[Line<Seen>]>,
}

struct Seen {
    /// When the vCPU was quiet last, or [`AWAY`].
    quiet: AtomicU64,
    /// It is in translated code, or about to be.
    inside: AtomicBool,
}

const AWAY: u64 = u64::MAX;

impl Moments {
    /// Every vCPU starts away.
    pub(crate) fn new(cpus: usize) -> Moments {
        let seen = || Seen {
            quiet: AtomicU64::new(AWAY),
            inside: AtomicBool::new(false),
        };
        let seen = (0..cpus).map(|_| Line(seen())).collect();
        Moments {
            now: Line(AtomicU64::new(1)),
            awaited: Line(AtomicU64::new(Moment::PAST.0)),
            seen,
        }
    }

    pub(crate) fn now(&self) -> Moment {
        step();
        Moment(self.now.0.load(Ordering::SeqCst))
    }

    /// The moment of a drop, whose cuts are all written. What is retired by it takes it under the cache's lock, so that one
    /// comes after the other.
    pub(crate) fn next(&self) -> Moment {
        step();
        fence(Ordering::SeqCst);
        Moment(self.now.0.fetch_add(1, Ordering::SeqCst) + 1)
    }

    pub(crate) fn quiet(&self, cpu: usize) {
        step();
        let now = self.now.0.load(Ordering::SeqCst);
        step();
        self.seen[cpu].0.quiet.store(now, Ordering::SeqCst);
        // Coming from away: either a drop sees this vCPU here, or this vCPU sees its cuts.
        fence(Ordering::SeqCst);
    }

    /// The next moment, whenever it comes: who is quiet since then has been quiet since this call.
    pub(crate) fn coming(&self) -> Moment {
        // As in `next`: whoever is quiet after a moment that this doesn't see yet finds what was written before this call.
        fence(Ordering::SeqCst);
        step();
        Moment(self.now.0.load(Ordering::SeqCst) + 1)
    }

    pub(crate) fn away(&self, cpu: usize) {
        step();
        self.seen[cpu].0.quiet.store(AWAY, Ordering::SeqCst);
    }

    pub(crate) fn go_in(&self, cpu: usize) {
        step();
        self.seen[cpu].0.inside.store(true, Ordering::Relaxed);
    }

    pub(crate) fn missed(&self, cpu: usize) -> Option<Moment> {
        step();
        let awaited = self.awaited.0.load(Ordering::SeqCst);
        (self.seen[cpu].0.quiet.load(Ordering::Relaxed) < awaited).then_some(Moment(awaited))
    }

    /// Whether the vCPU has been quiet since every moment that there is.
    #[cfg(feature = "checks")]
    pub(crate) fn is_quiet_since_all(&self, cpu: usize) -> bool {
        self.seen[cpu].0.quiet.load(Ordering::SeqCst) == self.now.0.load(Ordering::SeqCst)
    }

    pub(crate) fn come_out(&self, cpu: usize) {
        step();
        self.seen[cpu].0.inside.store(false, Ordering::Release);
    }

    /// Whether nobody is in translated code who has not been quiet since `moment`.
    pub(crate) fn let_go(&self, moment: Moment) -> bool {
        step();
        if self.awaited.0.load(Ordering::Relaxed) < moment.0 {
            self.awaited.0.fetch_max(moment.0, Ordering::SeqCst);
        }
        // Either a vCPU that goes in is seen here, or it sees `moment`.
        fence(Ordering::SeqCst);
        moment == Moment::PAST || (0..self.seen.len()).all(|cpu| !self.is_behind(cpu, moment))
    }

    /// Whether every vCPU has been quiet since `moment`.
    pub(crate) fn passed(&self, moment: Moment) -> bool {
        moment == Moment::PAST || self.oldest() >= moment
    }

    pub(crate) fn is_behind(&self, cpu: usize, moment: Moment) -> bool {
        self.seen.get(cpu).is_some_and(|Line(seen)| {
            step();
            // In this order: whoever has come out may go in again, but not without a look at `moment`.
            seen.inside.load(Ordering::SeqCst) && seen.quiet.load(Ordering::SeqCst) < moment.0
        })
    }

    /// The latest moment that every vCPU has seen.
    pub(crate) fn oldest(&self) -> Moment {
        step();
        fence(Ordering::SeqCst);
        let seen = self
            .seen
            .iter()
            .map(|seen| seen.0.quiet.load(Ordering::SeqCst))
            .min();
        Moment(seen.unwrap_or(AWAY))
    }
}

/// What a drop was for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Dropped {
    Frames(RangeInclusive<u64>),
    Mapping(RangeInclusive<u64>),
    Everything,
}

impl Dropped {
    /// Whether the drop is for what `key` was translated from, or for the larger mapping of so many address bits that it was found by.
    pub(crate) fn hits(&self, key: &Key, wide: Option<u8>) -> bool {
        match self {
            Dropped::Frames(frames) => frames.contains(&key.frame),
            Dropped::Mapping(va) => {
                let va = wide.map_or_else(|| va.clone(), |bits| crate::around(va, bits));
                key.va_page <= *va.end() && key.va_page | (crate::PAGE - 1) >= *va.start()
            }
            Dropped::Everything => true,
        }
    }
}

/// How many drops back a translation can be checked against. One that took longer starts again.
const KEPT: usize = 256;

/// The latest drops, each with its moment, the newest first.
pub(crate) struct Recent {
    /// A ring.
    drops: Box<[(Moment, Dropped)]>,
    newest: usize,
}

impl Recent {
    pub(crate) fn new() -> Recent {
        Recent {
            drops: (0..KEPT)
                .map(|_| (Moment::PAST, Dropped::Everything))
                .collect(),
            newest: 0,
        }
    }

    /// Notes a drop. `at` is later than every one before. If it is of the same as the last one, that one goes: who asks wants to know of any
    /// behind a moment. A kernel that brings in one page of code drops it 256 times.
    pub(crate) fn note(&mut self, at: Moment, dropped: Dropped) {
        if self.drops[self.newest].1 != dropped {
            self.newest = (self.newest + 1) % KEPT;
        }
        self.drops[self.newest] = (at, dropped);
    }

    /// Whether a drop after `since` was for `key`, or may have been, as it is not known any more.
    pub(crate) fn overtook(&self, key: &Key, since: Moment) -> bool {
        let (newer, older) = self.drops.split_at(self.newest + 1);
        for (at, dropped) in newer.iter().rev().chain(older.iter().rev()) {
            if *at <= since {
                return false;
            }
            // The only mappings here are those of a cache without marks, where nobody says by which one he has found a page.
            if dropped.hits(key, None) {
                return true;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::time::{Duration, Instant};

    use super::*;
    use crate::tests::{Come, delay};

    /// On two real CPUs, as it is their store buffers that this is about. One writes and asks for the coming moment, and the other
    /// makes that and is quiet. Without the fence in `coming`, x86 lets the look at the moment go before the write.
    #[test]
    fn who_is_quiet_since_a_coming_moment_has_seen_what_was_written_before_it() {
        let moments = Moments::new(1);
        // A list, and what leads to the last one. The other CPU has the lines, so that the writes take long.
        let list = [const { Line(AtomicU64::new(0)) }; 16];
        let last = Line([const { AtomicU64::new(0) }; 2]);
        let come = Come::default();
        let (coming, is_last) = (AtomicU64::new(0), AtomicBool::new(false));
        let (mut rounds, mut missed) = (0, 0);
        let end = Instant::now() + Duration::from_secs(1);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for round in 1.. {
                    come.meet(0);
                    // It has the moment at hand.
                    core::hint::black_box(moments.now());
                    come.meet(0);
                    delay(round);
                    for Line(entry) in &list {
                        entry.store(round, Ordering::Relaxed);
                    }
                    last.0[0].store(round, Ordering::Release);
                    let moment = moments.coming();
                    coming.store(moment.0, Ordering::Relaxed);
                    come.meet(0);
                    if is_last.load(Ordering::Relaxed) {
                        break;
                    }
                }
            });
            for round in 1.. {
                for Line(entry) in &list {
                    entry.store(0, Ordering::Relaxed);
                }
                last.0[1].store(round, Ordering::SeqCst);
                come.meet(1);
                is_last.store(Instant::now() > end, Ordering::Relaxed);
                come.meet(1);
                delay(round / 16);
                moments.next();
                moments.quiet(0);
                let found = last.0[0].load(Ordering::Acquire);
                come.meet(1);
                let has_passed = moments.passed(Moment(coming.load(Ordering::Relaxed)));
                missed += u64::from(has_passed && found != round);
                rounds = round;
                if is_last.load(Ordering::Relaxed) {
                    break;
                }
            }
        });
        assert_eq!(
            missed, 0,
            "of {rounds} times it was quiet and had not seen the write"
        );
    }
}
