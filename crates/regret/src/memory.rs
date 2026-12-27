//! What one bound has thrown away lately.

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

/// So many things are known.
const PLACES: usize = 4096;
/// Once so many had to make place for others, half as many are looked at from then on.
const MANY: u32 = PLACES as u32 / 2;
/// But never fewer than one of two to this power. So a million are known, and some thousands of them say it for all.
const RAREST: u32 = 8;

/// Several vCPUs may write at once. A count may lose one then, but no line is anything else than what somebody wrote.
pub(crate) struct Memory {
    thrown: AtomicU64,
    needed: AtomicU64,
    cost: AtomicU64,
    /// In thousandths, and one more. 0: nobody has said it.
    most: AtomicU64,
    /// Whether anybody has asked at all.
    is_asked: AtomicBool,
    /// Of the hashes, those are looked at whose lowest bits, so many, are 0.
    skipped: AtomicU32,
    /// How many wrote over another one since that number changed.
    lost: AtomicU32,
    /// The upper half of a hash, or 0.
    places: [AtomicU32; PLACES],
}

/// What came of one bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Told {
    pub thrown: u64,
    /// `None`: nobody has asked.
    pub needed: Option<u64>,
    /// Cycles.
    pub cost: u64,
    /// In thousandths. `None`: nobody has said it.
    pub most: Option<u64>,
}

impl fmt::Display for Told {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(to, "thrown {}, needed again ", self.thrown)?;
        match self.needed {
            Some(needed) => write!(to, "{needed}")?,
            None => to.write_str("?")?,
        }
        write!(to, ", cost {} cycles, full at most ", self.cost)?;
        match self.most {
            Some(most) => write!(to, "{}.{} %", most / 10, most % 10),
            None => to.write_str("? %"),
        }
    }
}

impl Memory {
    #[expect(
        clippy::declare_interior_mutable_const,
        reason = "each static is made of a copy of its own"
    )]
    pub(crate) const NEW: Memory = Memory {
        thrown: AtomicU64::new(0),
        needed: AtomicU64::new(0),
        cost: AtomicU64::new(0),
        most: AtomicU64::new(0),
        is_asked: AtomicBool::new(false),
        skipped: AtomicU32::new(0),
        lost: AtomicU32::new(0),
        places: [const { AtomicU32::new(0) }; PLACES],
    };

    /// Where a hash is looked for, and by what. `None`: it isn't.
    fn place(&self, what: u64) -> Option<(&AtomicU32, u32)> {
        // The caller's hash may have little in its lowest bits.
        let what = what.wrapping_mul(0xff51_afd7_ed55_8ccd);
        let what = what ^ what >> 29;
        let skipped = self.skipped.load(Relaxed);
        let is_looked_at = what & ((1 << skipped) - 1) == 0;
        let place = &self.places[(what >> 20) as usize % PLACES];
        is_looked_at.then_some((place, (what >> 32) as u32 | 1))
    }

    pub(crate) fn thrown(&self, what: u64) {
        self.thrown.fetch_add(1, Relaxed);
        let Some((place, it)) = self.place(what) else {
            return;
        };
        let before = place.load(Relaxed);
        place.store(it, Relaxed);
        if before != 0 && before != it && self.lost.fetch_add(1, Relaxed) + 1 >= MANY {
            self.lost.store(0, Relaxed);
            // Those that are known and are looked at still are a share of all that went, too.
            let skipped = self.skipped.load(Relaxed);
            self.skipped.store((skipped + 1).min(RAREST), Relaxed);
        }
    }

    /// Whether it went, and then for how many it stands. It counts once.
    pub(crate) fn needed(&self, what: u64) -> Option<u64> {
        if !self.is_asked.load(Relaxed) {
            self.is_asked.store(true, Relaxed);
        }
        let (place, it) = self.place(what)?;
        if place.load(Relaxed) != it {
            return None;
        }
        place.store(0, Relaxed);
        let times = 1 << self.skipped.load(Relaxed);
        self.needed.fetch_add(times, Relaxed);
        Some(times)
    }

    pub(crate) fn took(&self, cycles: u64) {
        self.cost.fetch_add(cycles, Relaxed);
    }

    /// More than all is all.
    pub(crate) fn filled(&self, now: u64, most: u64) {
        let part = now.min(most) * 1000 / most.max(1) + 1;
        if self.most.load(Relaxed) < part {
            self.most.fetch_max(part, Relaxed);
        }
    }

    pub(crate) fn told(&self) -> Told {
        let is_asked = self.is_asked.load(Relaxed);
        Told {
            thrown: self.thrown.load(Relaxed),
            needed: is_asked.then(|| self.needed.load(Relaxed)),
            cost: self.cost.load(Relaxed),
            most: self.most.load(Relaxed).checked_sub(1),
        }
    }

    pub(crate) fn clear(&self) {
        for count in [&self.thrown, &self.needed, &self.cost] {
            count.store(0, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::string::ToString;

    use super::*;

    static MEMORY: Memory = Memory::NEW;

    #[test]
    fn what_went_counts_once_when_it_is_needed_again() {
        static MEMORY: Memory = Memory::NEW;
        assert_eq!(MEMORY.told().needed, None, "nobody has asked");
        MEMORY.thrown(7);
        assert_eq!(MEMORY.needed(8), None);
        assert_eq!(MEMORY.needed(7), Some(1));
        assert_eq!(MEMORY.needed(7), None);
        MEMORY.took(500);
        MEMORY.filled(3, 4);
        MEMORY.filled(1, 4);
        let line = "thrown 1, needed again 1, cost 500 cycles, full at most 75.0 %";
        assert_eq!(MEMORY.told().to_string(), line);
    }

    #[test]
    fn a_line_says_what_nobody_has_looked_at() {
        static MEMORY: Memory = Memory::NEW;
        let line = "thrown 0, needed again ?, cost 0 cycles, full at most ? %";
        assert_eq!(MEMORY.told().to_string(), line);
    }

    #[test]
    fn where_more_go_than_have_a_place_a_share_of_them_says_it_for_all() {
        const EACH: u64 = 100_000;
        for round in 0..10 {
            // Every second one is needed again.
            let all = round * EACH..(round + 1) * EACH;
            all.clone().for_each(|what| MEMORY.thrown(what));
            all.step_by(2).for_each(|what| {
                MEMORY.needed(what);
            });
        }
        let told = MEMORY.told();
        assert_eq!(told.thrown, 10 * EACH);
        let needed = told.needed.unwrap_or_default();
        // It takes the first round to find out how many go.
        assert!((400_000..550_000).contains(&needed), "{needed}");
    }
}
