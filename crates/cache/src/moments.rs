//! When every vCPU has let go of what was dropped, and whether a drop overtook a translation.

use alloc::boxed::Box;
use core::ops::RangeInclusive;
use core::sync::atomic::{AtomicU64, Ordering, fence};

use unit::SpaceId;

use crate::Key;

/// A point in the order of drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Moment(pub(crate) u64);

impl Moment {
    /// Before every drop: it has always passed.
    pub(crate) const PAST: Moment = Moment(0);
}

/// Each vCPU writes its own cache line.
#[repr(align(64))]
struct Seen(AtomicU64);

/// The clock of drops, and what each vCPU has seen of it.
pub(crate) struct Moments {
    now: AtomicU64,
    seen: Box<[Seen]>,
}

const AWAY: u64 = u64::MAX;

impl Moments {
    /// Every vCPU starts away.
    pub(crate) fn new(cpus: usize) -> Moments {
        let seen = (0..cpus).map(|_| Seen(AtomicU64::new(AWAY))).collect();
        Moments {
            now: AtomicU64::new(1),
            seen,
        }
    }

    pub(crate) fn now(&self) -> Moment {
        Moment(self.now.load(Ordering::SeqCst))
    }

    /// The moment of a drop, whose cuts are all written. The caller holds the cache's lock.
    pub(crate) fn next(&self) -> Moment {
        fence(Ordering::SeqCst);
        Moment(self.now.fetch_add(1, Ordering::SeqCst) + 1)
    }

    pub(crate) fn quiet(&self, cpu: usize) {
        self.seen[cpu]
            .0
            .store(self.now.load(Ordering::SeqCst), Ordering::SeqCst);
        // Coming from away: either a drop sees this vCPU here, or this vCPU sees its cuts.
        fence(Ordering::SeqCst);
    }

    pub(crate) fn away(&self, cpu: usize) {
        self.seen[cpu].0.store(AWAY, Ordering::SeqCst);
    }

    /// Whether every vCPU has been quiet since `moment`.
    pub(crate) fn passed(&self, moment: Moment) -> bool {
        moment == Moment::PAST || self.oldest() >= moment
    }

    /// The latest moment that every vCPU has seen.
    pub(crate) fn oldest(&self) -> Moment {
        fence(Ordering::SeqCst);
        let seen = self
            .seen
            .iter()
            .map(|seen| seen.0.load(Ordering::SeqCst))
            .min();
        Moment(seen.unwrap_or(AWAY))
    }
}

/// What a drop was for.
#[derive(Clone, Debug)]
pub(crate) enum Dropped {
    Frame(u64),
    /// In one space and the global one, or in all of them.
    Mapping(Option<SpaceId>, RangeInclusive<u64>),
    Space(SpaceId),
    Everything,
    /// Units whose keys were dropped already.
    Nothing,
}

impl Dropped {
    /// Whether the drop is for what `key` was translated from.
    pub(crate) fn hits(&self, key: &Key) -> bool {
        match self {
            Dropped::Frame(frame) => *frame == key.frame,
            Dropped::Mapping(space, va) => {
                space.is_none_or(|space| key.space == space || key.space == SpaceId::GLOBAL)
                    && key.va_page <= *va.end()
                    && key.va_page | (crate::PAGE - 1) >= *va.start()
            }
            Dropped::Space(space) => *space == key.space,
            Dropped::Everything => true,
            Dropped::Nothing => false,
        }
    }
}

/// How many drops back a translation can be checked against. One that took longer starts again.
const KEPT: usize = 256;

/// The latest drops, each at its moment modulo the length.
pub(crate) struct Recent(Box<[Dropped]>);

impl Recent {
    pub(crate) fn new() -> Recent {
        Recent((0..KEPT).map(|_| Dropped::Everything).collect())
    }

    pub(crate) fn note(&mut self, at: Moment, dropped: Dropped) {
        self.0[at.0 as usize % KEPT] = dropped;
    }

    /// Whether a drop after `since`, up to `now`, was for `key`, or may have been.
    pub(crate) fn overtook(&self, key: &Key, since: Moment, now: Moment) -> bool {
        now.0 - since.0 > KEPT as u64
            || (since.0 + 1..=now.0).any(|at| self.0[at as usize % KEPT].hits(key))
    }
}
