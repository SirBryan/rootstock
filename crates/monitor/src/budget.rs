//! For how long the monitor's [own vCPU](crate::own) may work, in cycles: a part of the time, and what it has not used of that is saved.

/// It works for one of so many parts of the time.
const PART: u64 = 4;
/// So many seconds of work are saved at most, and there from the start: a login has them all at once.
const SAVED: u64 = 10;
/// It doesn't begin to work for less than one of so many parts of a second.
const PIECE: u64 = 100;

pub(crate) struct Budget {
    second: u64,
    left: u64,
    since: u64,
}

impl Budget {
    pub(crate) const fn new(now: u64, second: u64) -> Budget {
        Budget {
            second,
            left: SAVED * second,
            since: now,
        }
    }

    /// Adds what the time up to `now` has brought. If that isn't enough to work with: when it will be.
    pub(crate) fn at(&mut self, now: u64) -> Result<(), u64> {
        let parts = now.saturating_sub(self.since) / PART;
        self.since += parts * PART;
        self.left = (self.left + parts).min(SAVED * self.second);
        match (self.second / PIECE).checked_sub(self.left) {
            None | Some(0) => Ok(()),
            Some(lacks) => Err(now + lacks * PART),
        }
    }

    /// The cycles for which it may work now.
    pub(crate) const fn left(&self) -> u64 {
        self.left
    }

    /// It has worked for so many.
    pub(crate) fn use_up(&mut self, cycles: u64) {
        self.left = self.left.saturating_sub(cycles);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 4_000_000_000;

    /// How long it worked in so many seconds, if there was always something to do and it did it for `piece` at a time at most.
    fn works(seconds: u64, piece: u64) -> u64 {
        let (mut budget, mut now, mut worked) = (Budget::new(7, SECOND), 7, 0);
        while now < seconds * SECOND {
            match budget.at(now) {
                Err(until) => {
                    assert!(until > now);
                    now = until;
                }
                Ok(()) => {
                    let took = budget.left().min(piece).min(seconds * SECOND - now);
                    budget.use_up(took);
                    (now, worked) = (now + took, worked + took);
                }
            }
        }
        worked / (SECOND / 100)
    }

    #[test]
    fn it_works_all_the_time_at_first_and_a_quarter_of_it_later() {
        for piece in [SECOND / 5000, SECOND, u64::MAX] {
            assert!((1295..=1300).contains(&works(13, piece)), "{piece}");
            assert!((2475..=2501).contains(&works(60, piece)), "{piece}");
        }
    }

    #[test]
    fn a_rest_brings_no_more_than_a_login_needs() {
        let mut budget = Budget::new(0, SECOND);
        budget.use_up(u64::MAX);
        assert_eq!(budget.at(0), Err(SECOND / 100 * 4));
        assert_eq!(budget.at(SECOND / 100 * 4), Ok(()));
        assert_eq!(budget.at(1000 * SECOND), Ok(()));
        assert_eq!(budget.left(), 10 * SECOND);
    }
}
