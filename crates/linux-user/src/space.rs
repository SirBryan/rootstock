//! Which addresses a program has mapped, and with which rights.
//!
//! Kept here and not asked of [`Memory`](crate::Memory), so that an address is chosen, and a bad
//! buffer noticed before a file has moved on, in one way whatever the host.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::memory::Rights;

/// The mapped areas, by start. They don't overlap, and neighbours differ in their rights.
#[derive(Debug, Default)]
pub struct Space {
    areas: BTreeMap<u64, Area>,
}

#[derive(Clone, Copy, Debug)]
struct Area {
    end: u64,
    rights: Rights,
}

impl Space {
    /// Notes that `range` has these rights now, or, without any, that it is no longer mapped.
    pub fn set(&mut self, range: Range<u64>, rights: Option<Rights>) {
        self.split(range.start);
        self.split(range.end);
        self.areas.retain(|start, _| !range.contains(start));
        let Some(rights) = rights else { return };
        let mut joined = range;
        if let Some((&start, before)) = self.areas.range(..joined.start).next_back()
            && before.end == joined.start
            && before.rights == rights
        {
            joined.start = start;
        }
        if let Some(&after) = self.areas.get(&joined.end)
            && after.rights == rights
        {
            self.areas.remove(&joined.end);
            joined.end = after.end;
        }
        self.areas.insert(
            joined.start,
            Area {
                end: joined.end,
                rights,
            },
        );
    }

    /// Makes `at` a border between areas, if it is inside one.
    fn split(&mut self, at: u64) {
        if let Some((_, area)) = self.areas.range_mut(..at).next_back()
            && area.end > at
        {
            let rest = *area;
            area.end = at;
            self.areas.insert(at, rest);
        }
    }

    /// The mapped parts of `range`.
    #[must_use]
    pub fn mapped(&self, range: &Range<u64>) -> Vec<Range<u64>> {
        let first = self
            .areas
            .range(..=range.start)
            .next_back()
            .map_or(0, |(&start, _)| start);
        self.areas
            .range(first..range.end)
            .map(|(&start, area)| start.max(range.start)..area.end.min(range.end))
            .filter(|part| !part.is_empty())
            .collect()
    }

    /// How many of the `length` bytes from `address` on can be used before the first that can't.
    #[must_use]
    pub fn usable(&self, address: u64, length: u64, allowed: impl Fn(Rights) -> bool) -> u64 {
        let end = address.saturating_add(length);
        let mut at = address;
        while at < end
            && let Some((_, area)) = self.areas.range(..=at).next_back()
            && area.end > at
            && allowed(area.rights)
        {
            at = area.end.min(end);
        }
        at - address
    }

    /// The rights to `range`, if all of it is mapped and has the same ones.
    #[must_use]
    pub fn rights(&self, range: &Range<u64>) -> Option<Rights> {
        let (_, area) = self.areas.range(..=range.start).next_back()?;
        (area.end >= range.end).then_some(area.rights)
    }

    /// The highest free `length` bytes inside `within`.
    pub(crate) fn gap(&self, within: &Range<u64>, length: u64) -> Option<u64> {
        let mut end = within.end;
        for (&start, area) in self.areas.range(..within.end).rev() {
            if end.saturating_sub(area.end.max(within.start)) >= length {
                break;
            }
            end = end.min(start);
        }
        end.checked_sub(length)
            .filter(|&start| start >= within.start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RW: Rights = Rights::READ_WRITE;
    const R: Rights = Rights::new(true, false, false);

    fn any(_: Rights) -> bool {
        true
    }

    /// Every operation, against an array with one element for each address.
    #[test]
    fn equals_a_plain_model_under_random_changes() {
        const SIZE: u64 = 64;
        let mut space = Space::default();
        let mut model = [None; SIZE as usize];
        let mut seed = 1u64;
        let mut random = |below: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963);
            (seed >> 33) % below
        };
        for _ in 0..20_000 {
            let start = random(SIZE);
            let end = start + 1 + random(SIZE - start);
            let rights = [None, None, Some(RW), Some(R)][random(4) as usize];
            space.set(start..end, rights);
            model[start as usize..end as usize].fill(rights);

            let (at, length) = (random(SIZE), 1 + random(12));
            let from = &model[at as usize..];
            let writable = from
                .iter()
                .take(length as usize)
                .take_while(|r| **r == Some(RW));
            assert_eq!(
                space.usable(at, length, |r| r.write),
                writable.count() as u64
            );

            let stop = SIZE.min(at + length);
            let mapped: u64 = space
                .mapped(&(at..stop))
                .iter()
                .map(|r| r.end - r.start)
                .sum();
            let expected = model[at as usize..stop as usize].iter().flatten().count();
            assert_eq!(mapped, expected as u64);

            let gap = (at..SIZE).rev().find(|&start| {
                model
                    .get(start as usize..(start + length) as usize)
                    .is_some_and(|free| free.iter().all(Option::is_none))
            });
            assert_eq!(space.gap(&(at..SIZE), length), gap);
        }
    }

    #[test]
    fn neighbours_with_the_same_rights_are_one_area() {
        let mut space = Space::default();
        space.set(0..10, Some(RW));
        space.set(20..30, Some(RW));
        space.set(10..20, Some(RW));
        assert_eq!(space.areas.len(), 1);
        assert_eq!(space.usable(0, 100, any), 30);
    }

    #[test]
    fn a_length_past_the_last_address_ends_at_the_mapping() {
        let mut space = Space::default();
        space.set(0..10, Some(RW));
        assert_eq!(space.usable(4, u64::MAX, any), 6);
        assert_eq!(space.usable(u64::MAX, u64::MAX, any), 0);
    }
}
