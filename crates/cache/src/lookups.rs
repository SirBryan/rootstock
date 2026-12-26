//! Which lookup tables there are. A [`Table`](crate::Table) has the number of its record here, as every lookup that
//! translated code can't do by itself ends with a write to one.
//!
//! Units that spaces share are entered in the tables of hundreds of programs, most of which run on no vCPU. So a drop
//! clears only the tables in use, and notes in [`Gone`] what the others are to be cleared of when a vCPU comes to them.
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::RangeInclusive;

use unit::{Ctx, SpaceId};

use crate::moments::Moment;

/// Whose units a table leads to.
pub(crate) type Whose = (SpaceId, Ctx);

pub(crate) struct Lookup {
    pub(crate) whose: Whose,
    /// Offset in the area.
    pub(crate) at: u32,
    /// Units that are not its own have been written to it, so it may hold something when its space has no units.
    pub(crate) shared: bool,
    /// The last drop of its space that began, if nobody has asked for it or written to it since.
    pub(crate) unused_since: Option<Moment>,
    /// Which of all the times that a table was asked for was the last one for it.
    pub(crate) asked: u64,
    /// Its space was dropped then, and it has not been used since. So no vCPU that has been quiet after
    /// that has it.
    pub(crate) idle: Option<Moment>,
    /// How much of [`Gone`] it has been cleared of, if no vCPU uses it.
    pub(crate) clear_to: u64,
}

/// The starts of units that spaces share, of one level, that were dropped last.
pub(crate) struct Gone {
    /// The start's [offset](crate::entry_offset) in the largest of tables, and that of its code in the area.
    last: Box<[(u32, u32)]>,
    /// How many there have been.
    count: u64,
}

impl Gone {
    /// More than that, and it is quicker to empty a table than to clear it.
    const LAST: usize = 4096;

    fn new() -> Gone {
        Gone {
            last: vec![(0, 0); Gone::LAST].into(),
            count: 0,
        }
    }

    pub(crate) const fn count(&self) -> u64 {
        self.count
    }

    pub(crate) fn note(&mut self, start: (u32, u32)) {
        self.last[self.count as usize % Gone::LAST] = start;
        self.count += 1;
    }

    /// Those from one on. `None`: there have been too many since.
    pub(crate) fn since(&self, from: u64) -> Option<impl Iterator<Item = (u32, u32)>> {
        let known = self.count - from <= Gone::LAST as u64;
        known.then(|| (from..self.count).map(|n| self.last[n as usize % Gone::LAST]))
    }
}

pub(crate) struct Lookups {
    numbers: BTreeMap<Whose, u32>,
    all: Vec<Option<Lookup>>,
    free: Vec<u32>,
    /// For each vCPU, the number of the table that it asked for last in EL0 and in EL1: those in use.
    used: Box<[[Option<u32>; 2]]>,
    /// For EL0 and EL1.
    pub(crate) gone: [Gone; 2],
}

impl Lookups {
    pub(crate) fn new(cpus: usize) -> Lookups {
        Lookups {
            numbers: BTreeMap::new(),
            all: Vec::new(),
            free: Vec::new(),
            used: vec![[None; 2]; cpus].into(),
            gone: [Gone::new(), Gone::new()],
        }
    }

    /// A vCPU goes to a table, and leaves the last one of that level. Returns how much of [`Gone`] the new one has been
    /// cleared of, if anything is missing.
    pub(crate) fn go(&mut self, cpu: usize, level: usize, number: u32) -> Option<u64> {
        let count = self.gone[level].count();
        let is_used = self.used.iter().any(|used| used[level] == Some(number));
        if let Some(last) = self.used[cpu][level].replace(number)
            && let Some(Some(last)) = self.all.get_mut(last as usize)
        {
            last.clear_to = count;
        }
        let next = self.all.get_mut(number as usize)?.as_mut()?;
        let clear_to = core::mem::replace(&mut next.clear_to, count);
        (!is_used && clear_to != count).then_some(clear_to)
    }

    /// The tables that vCPUs use at a level, each once.
    pub(crate) fn used(&self, level: usize) -> impl Iterator<Item = &Lookup> {
        let numbers = self.used.iter().map(move |used| used[level]);
        let numbers = numbers.enumerate().filter_map(move |(cpu, number)| {
            let before = &self.used[..cpu];
            let first = before.iter().all(|used| used[level] != number);
            number.filter(|_| first)
        });
        numbers.filter_map(|number| self.all.get(number as usize)?.as_ref())
    }

    pub(crate) fn number(&self, whose: Whose) -> Option<u32> {
        self.numbers.get(&whose).copied()
    }

    /// The table with this number, if it is still theirs: when one goes, another may get its number.
    pub(crate) fn get(&mut self, number: u32, whose: Whose) -> Option<&mut Lookup> {
        let lookup = self.all.get_mut(number as usize)?.as_mut();
        lookup.filter(|lookup| lookup.whose == whose)
    }

    /// Adds one for whom there is none.
    pub(crate) fn add(&mut self, lookup: Lookup) -> u32 {
        let number = self.free.pop().unwrap_or(self.all.len() as u32);
        let before = self.numbers.insert(lookup.whose, number);
        assert!(before.is_none(), "two lookup tables for one space");
        if number as usize == self.all.len() {
            self.all.push(None);
        }
        self.all[number as usize] = Some(lookup);
        number
    }

    pub(crate) fn remove(&mut self, whose: Whose) -> Option<Lookup> {
        let number = self.numbers.remove(&whose)?;
        self.free.push(number);
        self.all[number as usize].take()
    }

    pub(crate) fn of(&self, whose: Whose) -> Option<&Lookup> {
        self.all[self.number(whose)? as usize].as_ref()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Lookup> {
        self.all.iter().flatten()
    }

    pub(crate) fn for_each_of(
        &mut self,
        spaces: &RangeInclusive<SpaceId>,
        mut each: impl FnMut(&mut Lookup),
    ) {
        for (_, &number) in self.numbers.range(whose(spaces)) {
            self.all[number as usize].as_mut().map(&mut each);
        }
    }
}

fn whose(spaces: &RangeInclusive<SpaceId>) -> RangeInclusive<Whose> {
    (*spaces.start(), Ctx(0))..=(*spaces.end(), Ctx(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_number_of_a_table_that_went_finds_nothing_until_its_space_has_it_again() {
        let of = |space| (SpaceId(space), Ctx(0));
        let lookup = |space, at| Lookup {
            whose: of(space),
            at,
            shared: false,
            unused_since: None,
            asked: 0,
            idle: None,
            clear_to: 0,
        };
        let mut all = Lookups::new(2);
        let [one, two] = [1, 2].map(|n| all.add(lookup(n, n * 64)));
        assert_eq!(all.get(one, of(1)).unwrap().at, 64);
        assert!(all.get(one, of(2)).is_none());
        assert_eq!(all.remove(of(1)).unwrap().at, 64);
        assert!(all.get(one, of(1)).is_none());
        assert_eq!(all.add(lookup(3, 64)), one);
        assert!(all.get(one, of(1)).is_none(), "it is another's");
        assert_eq!(all.get(one, of(3)).unwrap().at, 64);
        assert_eq!(all.get(two, of(2)).unwrap().at, 128);
        assert!(all.get(9, of(2)).is_none());
        let mut spaces = Vec::new();
        all.for_each_of(&(SpaceId(0)..=SpaceId(2)), |its| spaces.push(its.whose));
        assert_eq!(spaces, [of(2)]);
    }
}
