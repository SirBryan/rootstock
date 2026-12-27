//! Which address space (`unit::SpaceId`) an ASID with the tables of a low half is.
//!
//! An ASID can be in use for several programs: on two vCPUs at once, or one after the other with a `TLBI`
//! between them. So each of the tables it is used for has a number among those of the ASID, for as long as
//! a vCPU is in that space or may come back. Nearly always there is one, with the number 0.
//!
//! A number is another's once nothing of the space can be reached any more: after a `TLBI` for all that
//! the ASID has, or a drop of the space that has waited for longest, to make room. Either is announced before the
//! code cache drops anything, by [`Spaces::leave`], and done after that, by [`Spaces::left`]. A space that a
//! vCPU has come to in between stays.
use alloc::collections::{BTreeMap, BTreeSet};
use core::ops::RangeInclusive;

use unit::SpaceId;

/// Past this many, spaces make room. macOS has 2048 at most.
const MOST: usize = 4096;

/// What translates the addresses of a program: its ASID and the first table of its low half.
pub(crate) type Program = (u16, u64);

pub(crate) struct Spaces {
    of: BTreeMap<Program, Space>,
    /// Those without a vCPU, the one used longest ago first, by [`Space::used`]. Linux gives nearly every program an ASID of its own,
    /// so once there have been [`MOST`], each new one takes the place of another. Only from then on: until then this is not asked for, and
    /// would be most of the work at a change of program.
    idle: Option<BTreeSet<(u64, Program)>>,
    /// How often a vCPU came to a space.
    times: u64,
    /// How often spaces were to be left.
    tickets: u64,
}

struct Space {
    number: u8,
    /// The vCPUs in it.
    vcpus: usize,
    /// When the last one came.
    used: u64,
    /// It goes if nobody comes before this drop is done.
    leaving: Option<u64>,
}

/// Spaces that are to go: those of the numbers that no vCPU has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub(crate) struct Ticket(u64);

impl Spaces {
    pub(crate) const fn new() -> Spaces {
        Spaces {
            of: BTreeMap::new(),
            idle: None,
            times: 0,
            tickets: 0,
        }
    }

    /// A vCPU goes from one space to another. `None`, and it stays where it is, if there is no room.
    pub(crate) fn go(&mut self, from: Option<Program>, to: Program) -> Option<SpaceId> {
        self.times += 1;
        let used = self.times;
        let number = match self.of.get_mut(&to) {
            Some(space) => {
                if let Some(idle) = &mut self.idle {
                    idle.remove(&(space.used, to));
                }
                space.vcpus += 1;
                (space.used, space.leaving) = (used, None);
                space.number
            }
            None => {
                let number = self.free(to.0)?;
                let space = Space {
                    number,
                    vcpus: 1,
                    used,
                    leaving: None,
                };
                self.of.insert(to, space);
                number
            }
        };
        if let Some(from) = from
            && let Some(space) = self.of.get_mut(&from)
        {
            space.vcpus -= 1;
            if let Some(idle) = &mut self.idle
                && space.vcpus == 0
            {
                idle.insert((space.used, from));
            }
        }
        if self.idle.is_none() && self.of.len() >= MOST {
            let idle = self.of.iter().filter(|(_, space)| space.vcpus == 0);
            self.idle = Some(
                idle.map(|(&program, space)| (space.used, program))
                    .collect(),
            );
        }
        Some(SpaceId::own(to.0, number))
    }

    /// The lowest number that an ASID has not given to any tables.
    fn free(&self, asid: u16) -> Option<u8> {
        if self.of.len() >= MOST {
            return None;
        }
        let mut taken = [0u64; 4];
        for (_, space) in self.of.range(programs(Some(asid))) {
            taken[usize::from(space.number / 64)] |= 1 << (space.number % 64);
        }
        (0..=u8::MAX).find(|n| taken[usize::from(n / 64)] >> (n % 64) & 1 == 0)
    }

    /// The cache is about to drop everything of an ASID, or of all of them.
    pub(crate) fn leave(&mut self, asid: Option<u16>) -> Ticket {
        self.tickets += 1;
        for (_, space) in self.of.range_mut(programs(asid)) {
            if space.vcpus == 0 {
                space.leaving = Some(self.tickets);
            }
        }
        Ticket(self.tickets)
    }

    /// The cache has dropped it.
    pub(crate) fn left(&mut self, asid: Option<u16>, Ticket(ticket): Ticket) {
        let gone = |_: &Program, space: &mut Space| space.leaving == Some(ticket);
        for (program, space) in self.of.extract_if(programs(asid), gone) {
            if let Some(idle) = &mut self.idle {
                idle.remove(&(space.used, program));
            }
        }
    }

    /// To make room for a space of this ASID, the cache is to drop the one that this gives: without a
    /// vCPU, and used last before all others. `None` if there is a vCPU in every one.
    pub(crate) fn oldest(&mut self, asid: u16) -> Option<(SpaceId, Ticket)> {
        self.tickets += 1;
        // Either there are too many, or this one's numbers are all taken.
        let program = if self.of.len() < MOST {
            let its = self.of.range(programs(Some(asid)));
            let waiting = its.filter(|(_, space)| space.vcpus == 0);
            *waiting.min_by_key(|(_, space)| space.used)?.0
        } else {
            self.idle.as_ref()?.first()?.1
        };
        let space = self.of.get_mut(&program)?;
        space.leaving = Some(self.tickets);
        Some((SpaceId::own(program.0, space.number), Ticket(self.tickets)))
    }
}

/// All that an ASID is used for, or all there are.
fn programs(asid: Option<u16>) -> RangeInclusive<Program> {
    let (first, last) = asid.map_or((0, u16::MAX), |asid| (asid, asid));
    (first, 0)..=(last, u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Program = (7, 0x1000);
    const OTHER: Program = (7, 0x2000);

    fn own(number: u8) -> Option<SpaceId> {
        Some(SpaceId::own(7, number))
    }

    #[test]
    fn an_asid_has_a_space_for_each_of_its_tables() {
        let mut spaces = Spaces::new();
        assert_eq!(spaces.go(None, ONE), own(0));
        assert_eq!(spaces.go(None, OTHER), own(1));
        assert_eq!(spaces.go(None, ONE), own(0), "a third vCPU");
        assert_eq!(spaces.go(Some(OTHER), ONE), own(0));
        assert_eq!(spaces.go(Some(ONE), OTHER), own(1), "nothing was dropped");
        assert_eq!(spaces.go(Some(OTHER), (8, ONE.1)), Some(SpaceId::own(8, 0)));
    }

    #[test]
    fn a_number_is_given_again_after_a_drop_of_all_of_the_asid() {
        for asid in [Some(ONE.0), None] {
            let mut spaces = Spaces::new();
            spaces.go(None, ONE);
            // Another program with the same ASID: the kernel drops it, before or after it changes the tables.
            spaces.go(Some(ONE), OTHER);
            let ticket = spaces.leave(asid);
            let third = (7, 0x3000);
            assert_eq!(spaces.go(None, third), own(2), "not dropped yet");
            spaces.left(asid, ticket);
            let fourth = (7, 0x4000);
            assert_eq!(spaces.go(None, fourth), own(0));
            assert_eq!(spaces.go(None, OTHER), own(1), "a vCPU was in it");
            let ticket = spaces.leave(Some(8));
            spaces.left(Some(8), ticket);
            assert_eq!(spaces.go(None, ONE), own(3), "another ASID was dropped");
        }
    }

    #[test]
    fn a_space_that_someone_comes_to_during_the_drop_stays() {
        let mut spaces = Spaces::new();
        spaces.go(None, ONE);
        spaces.go(Some(ONE), OTHER);
        let first = spaces.leave(Some(7));
        assert_eq!(spaces.go(None, ONE), own(0));
        // What it made there meanwhile the first drop may have passed by, and the second is not done.
        spaces.go(Some(ONE), OTHER);
        let second = spaces.leave(Some(7));
        spaces.left(Some(7), first);
        assert_eq!(spaces.go(None, (7, 0x3000)), own(2));
        spaces.left(Some(7), second);
        assert_eq!(spaces.go(None, (7, 0x4000)), own(0));
    }

    #[test]
    fn the_space_used_longest_ago_makes_room() {
        let mut spaces = Spaces::new();
        let tables = |n: usize| (7, n as u64 * 0x1000);
        for n in 0..256 {
            assert_eq!(spaces.go(None, tables(n)), own(n as u8));
        }
        assert_eq!(spaces.go(None, tables(256)), None);
        assert_eq!(spaces.oldest(7), None, "a vCPU is in every one");
        // Their vCPUs leave them.
        let mut here = Some(tables(20));
        for n in [30, 40] {
            spaces.go(Some(tables(n)), tables(0));
        }
        for n in [30, 40, 30, 50] {
            spaces.go(here, tables(n));
            here = Some(tables(n));
        }
        // 40 was used before 30, but after 20.
        for n in [20, 40] {
            assert_eq!(spaces.go(here, tables(256 + n)), None);
            let (space, ticket) = spaces.oldest(7).unwrap();
            assert_eq!(Some(space), own(n as u8));
            spaces.left(Some(7), ticket);
            assert_eq!(spaces.go(None, tables(256 + n)), own(n as u8));
        }
    }

    #[test]
    fn there_are_never_too_many_spaces() {
        let mut spaces = Spaces::new();
        let mut here = None;
        for n in 0..3 * MOST {
            let to = (n as u16, 0x1000);
            while spaces.go(here, to).is_none() {
                let (space, ticket) = spaces.oldest(to.0).unwrap();
                assert_eq!(space, SpaceId::own((n - MOST) as u16, 0));
                spaces.left(Some(space.asid()), ticket);
            }
            here = Some(to);
            assert!(spaces.of.len() <= MOST);
            let idle = spaces.idle.as_ref().map(BTreeSet::len);
            assert_eq!(idle, (n + 1 >= MOST).then_some(spaces.of.len() - 1));
        }
    }

    /// The order of the spaces without a vCPU begins as there are [`MOST`], whoever is where then, and holds from then on: also once
    /// there are fewer again.
    #[test]
    fn the_spaces_without_a_vcpu_are_known_from_the_first_time_that_there_is_no_room() {
        let mut spaces = Spaces::new();
        let program = |n: usize| (n as u16, 0x1000);
        let idle = |spaces: &Spaces| {
            let its = spaces.of.iter().filter(|(_, space)| space.vcpus == 0);
            its.map(|(&program, space)| (space.used, program)).collect()
        };
        // Three vCPUs, two of which are in the same one.
        let mut here = [None; 3];
        let mut go = |spaces: &mut Spaces, cpu: usize, n| {
            let gone = spaces.go(here[cpu], program(n)).is_some();
            if gone {
                here[cpu] = Some(program(n));
            }
            gone
        };
        assert!(go(&mut spaces, 1, 7) && go(&mut spaces, 2, 7));
        for n in 0..MOST - 1 {
            assert!(go(&mut spaces, 0, n));
        }
        // Back and forth with one fewer than there may be, and then the last.
        assert!(go(&mut spaces, 0, 3) && spaces.idle.is_none());
        assert!(go(&mut spaces, 0, MOST - 1));
        assert_eq!(spaces.idle, Some(idle(&spaces)));
        assert!(!go(&mut spaces, 0, MOST));
        for (cpu, n) in [(0, 5), (1, 9), (0, 7), (2, 5), (0, 9), (1, 7)] {
            assert!(go(&mut spaces, cpu, n));
            assert_eq!(spaces.idle, Some(idle(&spaces)), "vCPU {cpu} in {n}");
        }
        let (space, ticket) = spaces.oldest(MOST as u16).unwrap();
        assert_eq!(space, SpaceId::own(0, 0), "nobody has come back to it");
        spaces.left(Some(0), ticket);
        assert!(go(&mut spaces, 0, MOST));
        assert_eq!(spaces.idle, Some(idle(&spaces)));
        // All that no vCPU is in go at once.
        let ticket = spaces.leave(None);
        spaces.left(None, ticket);
        assert_eq!((spaces.of.len(), &spaces.idle), (3, &Some(BTreeSet::new())));
        assert!(go(&mut spaces, 0, 2));
        assert_eq!(spaces.idle, Some(idle(&spaces)));
    }
}
