//! For how long a vCPU has no ear for an interrupt: with the feature `counts`, for whoever asks why the ARM system stood still.
//!
//! A vCPU looks for interrupts while it runs translated code, while it rests, and between two pieces of the work that it does before a
//! rest. Whatever the monitor does in between, it does
//! in one piece, and what the ARM system had to do on that vCPU waits. Such a piece may be rare and take nearly nothing of the
//! whole time, so the sums of `counts` don't show it: of 7,000 `TLBI`s of all in 16 s of macOS 134 took 5 to 12 ms (2026-12-27).
//!
//! What the host had no CPU for doesn't count: that is not this program's doing.

/// A stretch without an ear, by what took most of it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deaf {
    /// When it began, or 0, and for how many ns the host had had no CPU for the vCPU by then.
    since: (u64, u64),
    /// The longest part so far, and what that was.
    most: (u64, u64),
}

impl Deaf {
    pub(crate) const NEW: Deaf = Deaf {
        since: (0, 0),
        most: (0, 0),
    };

    pub(crate) fn begins(&mut self, now: u64, stolen: u64) {
        *self = Deaf {
            since: (now, stolen),
            most: (0, 0),
        };
    }

    /// `cycles` of it went to a part, without what that had for parts.
    pub(crate) fn had(&mut self, part: u64, cycles: u64) {
        if cycles > self.most.0 {
            self.most = (cycles, part);
        }
    }

    /// It is over, and was about `all`. Gives its length in cycles and what it was, if there was one: the part that took at least
    /// half of it, or else `all`. `hz`: cycles in a second.
    pub(crate) fn ends(&mut self, now: u64, stolen: u64, all: u64, hz: u64) -> Option<(u64, u64)> {
        let Deaf {
            since: (since, before),
            most: (most, part),
        } = core::mem::replace(self, Deaf::NEW);
        if since == 0 {
            return None;
        }
        let without = stolen.saturating_sub(before) / 1000 * (hz / 1_000_000);
        let length = (now - since).saturating_sub(without);
        Some((length, if most * 2 >= length { part } else { all }))
    }
}

/// A wait of many turns, between which the vCPU looks whether it is over.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Wait {
    began: u64,
    /// When the last turn was over.
    last: u64,
}

impl Wait {
    pub(crate) const NEW: Wait = Wait { began: 0, last: 0 };

    /// One more turn is over, or the first of another wait. Gives when the wait began, and how long it is by now, in cycles.
    pub(crate) fn turn(&mut self, from: u64, now: u64) -> (u64, u64) {
        /// What two turns of one wait have at most between them.
        const BETWEEN: u64 = 20_000;
        if from - self.last >= BETWEEN {
            self.began = from;
        }
        self.last = now;
        (self.began, now - self.began)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ: u64 = 3_000_000_000;

    #[test]
    fn a_stretch_is_told_by_the_part_that_took_most_of_it() {
        let mut deaf = Deaf::NEW;
        deaf.begins(1000, 0);
        deaf.had(7, 100);
        deaf.had(8, 5000);
        deaf.had(9, 200);
        assert_eq!(deaf.ends(7000, 0, 1, HZ), Some((6000, 8)));
    }

    #[test]
    fn a_stretch_of_many_small_parts_is_told_by_what_it_was_about() {
        let mut deaf = Deaf::NEW;
        deaf.begins(1000, 0);
        (0..10).for_each(|part| deaf.had(part, 500));
        assert_eq!(deaf.ends(7000, 0, 77, HZ), Some((6000, 77)));
    }

    #[test]
    fn what_the_host_had_no_cpu_for_does_not_count() {
        let mut deaf = Deaf::NEW;
        deaf.begins(1000, 5000);
        // 10 us, of 40.
        let end = deaf.ends(1000 + 120_000, 15_000, 1, HZ);
        assert_eq!(end, Some((90_000, 1)));
    }

    #[test]
    fn turns_right_behind_each_other_are_one_wait() {
        let mut wait = Wait::NEW;
        assert_eq!(wait.turn(100_000, 103_000), (100_000, 3000));
        assert_eq!(wait.turn(103_500, 110_000), (100_000, 10_000));
        assert_eq!(wait.turn(200_000, 201_000), (200_000, 1000));
    }

    #[test]
    fn a_stretch_that_has_ended_has_nothing_for_the_next() {
        let mut deaf = Deaf::NEW;
        assert_eq!(deaf.ends(1000, 0, 1, HZ), None);
        deaf.begins(1000, 0);
        deaf.had(8, 5000);
        deaf.ends(7000, 0, 1, HZ);
        assert_eq!(deaf.ends(8000, 0, 1, HZ), None);
        deaf.begins(9000, 0);
        assert_eq!(deaf.ends(9100, 0, 1, HZ), Some((100, 1)));
    }
}
