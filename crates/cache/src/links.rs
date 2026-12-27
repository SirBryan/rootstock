//! Which exits jump to which units.
//!
//! What is known of an exit is behind its stub, in the code area ([`write_exit`](crate::x86::write_exit)): whoever leaves by it
//! has just read that line. Only a linked one has more, a [`Link`], as fewer than half are.
//!
//! An exit is named by the place of its data in the area of its level.

use alloc::vec::Vec;

use regret::Bound;

use crate::chunks::Chunks;
use crate::x86::{CAME, EXIT_BACK, EXIT_CALL, EXIT_LEN, EXIT_LINK, EXIT_WORD, LINKED, NO_LINK};
use crate::{Area, Inner, Key, NONE, Placed, level, slots_of};

/// Of an exit that jumps to another unit, or to its own. One that is free has only `after`: the next free one.
pub(crate) struct Link {
    pub(crate) exit: u32,
    /// The slot of the unit.
    pub(crate) to: u32,
    /// The exits that are linked to one slot are a list, as thousands may be linked to one function: this one's neighbours in
    /// it, or [`NONE`].
    before: u32,
    pub(crate) after: u32,
}

pub(crate) struct Links {
    all: Chunks<Link>,
    /// The first of those that are free, or [`NONE`].
    free: u32,
}

impl Links {
    pub(crate) const fn new() -> Links {
        Links {
            all: Chunks::new(),
            free: NONE,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.all.bytes()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.all.len()
    }

    pub(crate) fn get(&self, link: u32) -> &Link {
        &self.all[link]
    }

    fn add(&mut self, link: Link) -> u32 {
        let index = self.free;
        if index == NONE {
            return self.all.push(link);
        }
        self.free = core::mem::replace(&mut self.all[index], link).after;
        index
    }
}

/// Where the displacement of an exit's jump is in the area.
pub(crate) fn displacement_of(area: &Area, exit: u32) -> u32 {
    exit - area.load(exit + EXIT_BACK)
}

/// The words from the start of its unit's page to where it goes.
pub(crate) fn word_of(area: &Area, exit: u32) -> i32 {
    area.load(exit + EXIT_WORD).cast_signed()
}

impl Inner {
    /// The exits of a unit, those of its [guesses](crate::guesses) included.
    pub(crate) fn exits_of(&self, slot: u32) -> impl Iterator<Item = u32> + use<> {
        self.own_exits(slot).chain(self.guessed_exits(slot))
    }

    /// Those that the translator made, in the order of its list.
    pub(crate) fn own_exits(&self, slot: u32) -> impl Iterator<Item = u32> + Clone + use<> {
        let unit = self.placed.of(slot);
        let first = unit.at + unit.code_len;
        (first..first + self.slots[slot].exits)
            .step_by(EXIT_LEN as usize)
            .map(|stub| stub + EXIT_CALL)
    }

    /// The slot of an exit's unit, that unit, and the address that the exit goes to. `None` if there is no exit.
    pub(crate) fn exit(&self, level: usize, exit: u32) -> Option<(u32, &Placed, u64)> {
        let (slot, unit) = self.placed.whose_exit(level, exit)?;
        let own = exit.wrapping_sub(unit.at + unit.code_len) < self.slots[slot].exits;
        if !own && !self.guessed_exits(slot).any(|guessed| guessed == exit) {
            return None;
        }
        Some((
            slot,
            unit,
            unit.address(word_of(&self.code[level].area, exit)),
        ))
    }

    /// Its link, if it has one.
    pub(crate) fn link_of(&self, level: usize, exit: u32) -> Option<&Link> {
        self.link_at(level, exit).map(|link| self.links.get(link))
    }

    fn link_at(&self, level: usize, exit: u32) -> Option<u32> {
        let link = self.code[level].area.load(exit + EXIT_LINK) & NO_LINK;
        (link != NO_LINK).then_some(link)
    }

    /// Whether a vCPU has come to it. `None`: that is not known.
    pub(crate) fn has_come(&self, level: usize, exit: u32) -> Option<bool> {
        let data = self.code[level].area.load(exit + EXIT_LINK);
        (data & (CAME | LINKED) != LINKED).then_some(data & CAME != 0)
    }

    /// Notes that an exit is linked to a unit now, and whether as a vCPU came to it.
    pub(crate) fn add_link(&mut self, level: usize, exit: u32, to: u32, came: bool) {
        self.unlink(level, exit);
        let after = self.slots[to].linked_here;
        let link = self.links.add(Link {
            exit,
            to,
            before: NONE,
            after,
        });
        self.slots[to].linked_here = link;
        if after != NONE {
            self.links.all[after].before = link;
        }
        self.name_link(level, exit, link, if came { CAME } else { LINKED });
    }

    /// Only who has the lock reads that. `who` is added to what is known of who came.
    fn name_link(&mut self, level: usize, exit: u32, link: u32, who: u32) {
        let area = &mut self.code[level].area;
        let data = link | who | area.load(exit + EXIT_LINK) & !NO_LINK;
        area.copy(exit + EXIT_LINK, &data.to_le_bytes());
    }

    /// Forgets where an exit is linked to. The jump itself stays.
    pub(crate) fn unlink(&mut self, level: usize, exit: u32) {
        let Some(link) = self.link_at(level, exit) else {
            return;
        };
        self.name_link(level, exit, NO_LINK, 0);
        let its = &mut self.links.all[link];
        let (to, before) = (its.to, its.before);
        let after = core::mem::replace(&mut its.after, self.links.free);
        self.links.free = link;
        if after != NONE {
            self.links.all[after].before = before;
        }
        if before == NONE {
            self.slots[to].linked_here = after;
        } else {
            self.links.all[before].after = after;
        }
    }

    /// Cuts one link: the exit jumps to its stub.
    pub(crate) fn ask_again(&mut self, level: usize, exit: u32, why: Bound) {
        self.tell_cut(level, exit, why);
        self.unlink(level, exit);
        let area = &mut self.code[level].area;
        let at = displacement_of(area, exit);
        // Both are in one area, less than 2 GiB long.
        area.store(at, (exit - EXIT_CALL).wrapping_sub(at + 4));
    }

    /// Tells that a link is about to go, if there is one and that is counted.
    pub(crate) fn tell_cut(&self, level: usize, exit: u32, why: Bound) {
        if regret::ON
            && self.link_of(level, exit).is_some()
            && let Some(name) = self.name_of(level, exit)
        {
            regret::thrown(why, name);
        }
    }

    /// Tells that a link is there, which took from `since` on, by [`regret::now`]. Whether it went before, for each of the reasons.
    pub(crate) fn tell_made(&self, level: usize, exit: u32, since: u64) -> [bool; 3] {
        let name = if regret::ON {
            self.name_of(level, exit)
        } else {
            None
        };
        [Bound::LinkGone, Bound::LinkAsleep, Bound::LinkRun].map(|why| {
            name.is_some_and(|name| {
                let again = regret::needed(why, name);
                let is_known = again.is_known();
                again.took(since);
                is_known
            })
        })
    }

    /// A hash of where an exit is in the ARM code and where it goes, which is the same for a unit that is made again.
    fn name_of(&self, level: usize, exit: u32) -> Option<u64> {
        let (_, unit, pc) = self.exit(level, exit)?;
        let at = displacement_of(&self.code[level].area, exit) - unit.at;
        let word = unit.notes().side.locate(at)?.word;
        Some(regret::hash(&[
            unit.key.va_page + 4 * u64::from(word),
            unit.key.ctx.0.into(),
            pc,
        ]))
    }

    /// The exits that are linked to a unit.
    pub(crate) fn linked_to(&self, slot: u32) -> Vec<u32> {
        let mut exits = Vec::new();
        let mut linked = self.slots[slot].linked_here;
        while linked != NONE {
            let Link { exit, after, .. } = *self.links.get(linked);
            exits.push(exit);
            linked = after;
        }
        exits
    }

    /// Has the exits of a unit ask again that are linked to other pages than its own.
    pub(crate) fn cut_own(&mut self, slot: u32, key: &Key) {
        let level = level(key.ctx);
        for exit in self.exits_of(slot) {
            let link = self.link_of(level, exit);
            if link.is_some_and(|link| self.placed.of(link.to).key != *key) {
                self.ask_again(level, exit, Bound::LinkAsleep);
            }
        }
    }

    /// Cuts links from other pages to one, as when it falls asleep or leaves its run, but no more than so many. Whether there may be more.
    pub(crate) fn thin(&mut self, key: &Key, most: usize, why: Bound) -> bool {
        let Some(page) = self.pages.get(key) else {
            return false;
        };
        let (level, slots, mut cut) = (level(key.ctx), slots_of(&page.starts), 0);
        for slot in slots {
            let mut linked = self.slots[slot].linked_here;
            while linked != NONE {
                let Link { exit, after, .. } = *self.links.get(linked);
                let from = self.placed.whose_exit(level, exit);
                if from.is_none_or(|(_, unit)| unit.key != *key) {
                    if cut == most {
                        return true;
                    }
                    self.ask_again(level, exit, why);
                    cut += 1;
                }
                linked = after;
            }
        }
        false
    }

    /// Has the exits that are linked to a unit ask again, but for those of the page `but`: that falls asleep, and without it the
    /// unit goes.
    pub(crate) fn cut_links(&mut self, level: usize, slot: u32, but: Option<&Key>) {
        let why = but.map_or(Bound::LinkGone, |_| Bound::LinkAsleep);
        let mut linked = self.slots[slot].linked_here;
        while linked != NONE {
            let Link { exit, after, .. } = *self.links.get(linked);
            let stays = but.is_some_and(|but| {
                let from = self.placed.whose_exit(level, exit);
                from.is_some_and(|(_, unit)| unit.key == *but)
            });
            if !stays {
                self.ask_again(level, exit, why);
            }
            linked = after;
        }
    }
}
