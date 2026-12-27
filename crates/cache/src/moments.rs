//! When every vCPU has let go of what was dropped, and whether a drop overtook a translation.

use alloc::boxed::Box;
use core::ops::RangeInclusive;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

use unit::SpaceId;

use crate::lock::Line;
use crate::orders::step;
use crate::{Key, Walk};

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

    /// The moment of a drop, whose cuts are all written. The caller holds the cache's lock.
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
#[derive(Clone, Debug)]
pub(crate) enum Dropped {
    Frames(RangeInclusive<u64>),
    /// In some spaces and the global one, and what is for all; in one region; or in all but the regions.
    Mapping(Option<RangeInclusive<SpaceId>>, RangeInclusive<u64>),
    Spaces(RangeInclusive<SpaceId>),
    Everything,
}

impl Dropped {
    /// Whether the drop is for what `key` was translated from, by a mapping [`for_all`](Walk::for_all) or for its space.
    pub(crate) fn hits(&self, key: &Key, for_all: bool) -> bool {
        match self {
            Dropped::Frames(frames) => frames.contains(&key.frame),
            Dropped::Mapping(spaces, va) => {
                let of = |space: SpaceId| match spaces {
                    None => space.as_region().is_none(),
                    Some(spaces) => {
                        let region = spaces.start().as_region().is_some();
                        let for_all = for_all || space == SpaceId::GLOBAL;
                        spaces.contains(&space) || for_all && !region
                    }
                };
                key.va_page <= *va.end()
                    && key.va_page | (crate::PAGE - 1) >= *va.start()
                    && of(key.space)
            }
            Dropped::Spaces(spaces) => spaces.contains(&key.space),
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

    /// Notes a drop. `at` is later than every one before.
    pub(crate) fn note(&mut self, at: Moment, dropped: Dropped) {
        self.newest = (self.newest + 1) % KEPT;
        self.drops[self.newest] = (at, dropped);
    }

    /// Whether a drop after a walk's `since` was for `key`, or may have been, as it is not known any more.
    pub(crate) fn overtook(&self, key: &Key, Walk { since, for_all }: Walk) -> bool {
        let (newer, older) = self.drops.split_at(self.newest + 1);
        for (at, dropped) in newer.iter().rev().chain(older.iter().rev()) {
            if *at <= since {
                return false;
            }
            if dropped.hits(key, for_all) {
                return true;
            }
        }
        true
    }
}
