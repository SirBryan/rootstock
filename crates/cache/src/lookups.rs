//! Which lookup tables there are. A [`Table`](crate::Table) has the number of its record here, as every lookup that
//! translated code can't do by itself ends with a write to one.
use alloc::collections::BTreeMap;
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
}

pub(crate) struct Lookups {
    numbers: BTreeMap<Whose, u32>,
    all: Vec<Option<Lookup>>,
    free: Vec<u32>,
}

impl Lookups {
    pub(crate) const fn new() -> Lookups {
        Lookups {
            numbers: BTreeMap::new(),
            all: Vec::new(),
            free: Vec::new(),
        }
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

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Lookup> {
        self.all.iter().flatten()
    }

    /// Those of some spaces, in order.
    pub(crate) fn of(&self, spaces: &RangeInclusive<SpaceId>) -> impl Iterator<Item = &Lookup> {
        let numbers = self.numbers.range(whose(spaces));
        numbers.filter_map(|(_, &number)| self.all[number as usize].as_ref())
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
        };
        let mut all = Lookups::new();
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
        let whose = |spaces| all.of(&spaces).map(|its| its.whose).collect::<Vec<_>>();
        assert_eq!(whose(SpaceId(2)..=SpaceId(3)), [of(2), of(3)]);
        assert_eq!(whose(SpaceId(0)..=SpaceId(1)), []);
    }
}
