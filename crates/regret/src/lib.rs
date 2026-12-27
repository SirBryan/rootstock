//! What was thrown away for want of room, and was needed again: see the README. All vCPUs count together, so what is one vCPU's
//! alone has its number in the hash.
#![no_std]

#[cfg(test)]
mod audit;
#[cfg(any(test, feature = "counts"))]
mod memory;

/// Whether anything is counted. For whoever has to go through what goes to say what it was.
pub const ON: bool = cfg!(any(test, feature = "counts"));

macro_rules! bounds {
    ($($(#[$doc:meta])* $bound:ident $name:literal $of:expr,)*) => {
        /// Everything with a bound that throws something away.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Bound { $($(#[$doc])* $bound),* }

        /// The name of each, in the same order.
        pub const NAMES: &[&str] = &[$($name),*];

        /// The constants that say how much each may have, by file and name.
        #[cfg(test)]
        const CONSTANTS: &[&[&str]] = &[$(&$of),*];
    };
}

bounds! {
    /// There were more units at hand than may be.
    AtHand "units at hand" [],
    /// There were more units that this run has added to the file than are noted.
    Added "units that the file got" [],
    /// Where an address leads by the last lookup table that translated code looks at. Another address took its place. The cost is from
    /// where the runtime looks for the code on, without the way out of the code and back.
    Jumps "jumps in the lookup tables" [],
    /// Where an address leads that a vCPU left the code for. The cost is the same.
    Known "code that a way out leads to" [],
    /// A jump from one unit to another, of which one went.
    LinkGone "links as a unit went" [],
    /// The same, and the page of one fell asleep or moved.
    LinkAsleep "links as a page fell asleep" [],
    /// The same, and the page of one came to another run.
    LinkRun "links as a page changed its run" [],
    /// There were more profiles of pages at hand than may be.
    Profiles "profiles at hand" [],
    /// The same of units of several pages.
    Regions "units of several pages at hand" [],
}

/// Cycles of the CPU's clock, or 0 if nothing is counted.
#[must_use]
#[inline]
pub fn now() -> u64 {
    #[cfg(all(any(test, feature = "counts"), target_arch = "x86_64"))]
    // SAFETY: every x86-64 CPU has it, and the monitor lets no code turn it off.
    let now = unsafe { core::arch::x86_64::_rdtsc() };
    #[cfg(not(all(any(test, feature = "counts"), target_arch = "x86_64")))]
    let now = 0;
    now
}

/// A hash of some numbers. The order counts.
#[must_use]
#[inline]
pub fn hash(of: &[u64]) -> u64 {
    if !ON {
        return 0;
    }
    of.iter().fold(0, |all, of| {
        let mixed = (all ^ of).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        mixed ^ mixed >> 32
    })
}

#[cfg(any(test, feature = "counts"))]
mod on {
    use super::{Bound, NAMES};
    use crate::memory::{Memory, Told};

    static ALL: [Memory; NAMES.len()] = [const { Memory::NEW }; NAMES.len()];

    /// This went, by its hash, as there was no more room.
    pub fn thrown(bound: Bound, what: u64) {
        ALL[bound as usize].thrown(what);
    }

    /// Somebody makes this now. Whether it went before is in the answer, for what it cost.
    #[must_use]
    pub fn needed(bound: Bound, what: u64) -> Again {
        Again(ALL[bound as usize].needed(what).map(|times| (bound, times)))
    }

    /// `now` of `most` are in use.
    pub fn filled(bound: Bound, now: u64, most: u64) {
        ALL[bound as usize].filled(now, most);
    }

    /// Something that went before, and for how many it stands.
    #[derive(Debug)]
    pub struct Again(Option<(Bound, u64)>);

    impl Again {
        /// It did not go before.
        pub const NONE: Again = Again(None);

        /// Whether it went before.
        #[must_use]
        pub fn is_known(&self) -> bool {
            self.0.is_some()
        }

        /// It is there again. That took from `since` on, by [`now`](super::now).
        pub fn took(self, since: u64) {
            self.cost(super::now().wrapping_sub(since));
        }

        /// It is there again, for so many cycles.
        pub fn cost(self, cycles: u64) {
            if let Some((bound, times)) = self.0 {
                ALL[bound as usize].took(cycles * times);
            }
        }
    }

    /// What came of each, the dearest first.
    pub fn told(mut with: impl FnMut(&'static str, Told)) {
        let mut all =
            core::array::from_fn::<_, { NAMES.len() }, _>(|at| (NAMES[at], ALL[at].told()));
        all.sort_unstable_by_key(|(_, told)| core::cmp::Reverse(told.cost));
        for (name, told) in all {
            with(name, told);
        }
    }

    /// Begins again from nothing. What went is still known.
    pub fn clear() {
        ALL.iter().for_each(Memory::clear);
    }
}

#[cfg(not(any(test, feature = "counts")))]
mod off {
    use super::Bound;

    /// Nothing, as this monitor doesn't count.
    #[inline]
    pub fn thrown(_: Bound, _: u64) {}

    /// Nothing, as this monitor doesn't count.
    #[must_use]
    #[inline]
    pub fn needed(_: Bound, _: u64) -> Again {
        Again
    }

    /// Nothing, as this monitor doesn't count.
    #[inline]
    pub fn filled(_: Bound, _: u64, _: u64) {}

    /// Nothing, as this monitor doesn't count.
    #[derive(Debug)]
    pub struct Again;

    impl Again {
        /// It did not go before.
        pub const NONE: Again = Again;

        /// Never.
        #[must_use]
        #[inline]
        pub fn is_known(&self) -> bool {
            false
        }

        /// Nothing, as this monitor doesn't count.
        #[inline]
        pub fn took(self, _: u64) {}

        /// Nothing, as this monitor doesn't count.
        #[inline]
        pub fn cost(self, _: u64) {}
    }
}

#[cfg(not(any(test, feature = "counts")))]
pub use off::*;
#[cfg(any(test, feature = "counts"))]
pub use {memory::Told, on::*};
