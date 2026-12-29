//! Which exits jump to which units.
//!
//! What is known of an exit is behind its stub, in the code area ([`write_exit`](crate::x86::write_exit)): whoever leaves by it
//! has just read that line. Only a linked one has more, a [`Link`], as fewer than half are.
//!
//! An exit is named by the place of its data in the area of its level.

use regret::Bound;

use crate::chunks::Chunks;
use crate::x86::{
    CAME, EXIT_BACK, EXIT_CALL, EXIT_LEN, EXIT_LINK, EXIT_WORD, LINKED, NO_LINK, displacement,
};
use crate::{Area, Found, Inner, Key, NONE, Placed, UnitId, level, slots_of};

/// Of an exit that jumps to another unit, or to its own. One that is free has only `after`: the next free one.
pub(crate) struct Link {
    pub(crate) exit: u32,
    /// The slot of the unit, and [`STRAIGHT`].
    to: u32,
    /// The exits that are linked to one slot are two lists, as thousands may be linked to one function: this one's neighbours in
    /// its list, or [`NONE`].
    before: u32,
    pub(crate) after: u32,
}

/// The exit jumps to the code itself, and not to the gate in front of it.
const STRAIGHT: u32 = 1 << 31;

impl Link {
    /// The slot of the unit.
    pub(crate) fn to(&self) -> u32 {
        self.to & !STRAIGHT
    }

    /// Whether it goes past the gate.
    pub(crate) fn is_straight(&self) -> bool {
        self.to & STRAIGHT != 0
    }

    /// Which of the slot's lists it is in.
    fn list(&self) -> usize {
        usize::from(self.is_straight())
    }
}

pub(crate) struct Links {
    all: Chunks<Link>,
    /// The first of those that are free, or [`NONE`].
    free: u32,
    /// How often one was looked at.
    #[cfg(test)]
    pub(crate) looks: core::cell::Cell<usize>,
}

/// Where [`Inner::straighten`] goes on. Thousands of links may stay as they are, so it doesn't begin at the first of them again.
#[derive(Clone, Copy)]
pub(crate) enum Straightened {
    /// With this link to the gates of a unit, or with those of the next unit if it is [`NONE`].
    To { slot: u32, link: u32 },
    /// Behind so many exits of a unit, and all links to the page.
    From { slot: u32, exits: usize },
}

impl Links {
    pub(crate) const fn new() -> Links {
        Links {
            all: Chunks::new(),
            free: NONE,
            #[cfg(test)]
            looks: core::cell::Cell::new(0),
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
        #[cfg(test)]
        self.looks.set(self.looks.get() + 1);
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

    /// Notes that an exit is linked to a unit now, whether past its gate, and whether as a vCPU came to it.
    pub(crate) fn add_link(
        &mut self,
        level: usize,
        exit: u32,
        to: u32,
        is_straight: bool,
        came: bool,
    ) {
        self.unlink(level, exit);
        let link = self.links.add(Link {
            exit,
            to: if is_straight { to | STRAIGHT } else { to },
            before: NONE,
            after: NONE,
        });
        self.attach(link);
        self.name_link(level, exit, link, if came { CAME } else { LINKED });
    }

    /// Puts a link into its list.
    fn attach(&mut self, link: u32) {
        let (to, list) = (self.links.get(link).to(), self.links.get(link).list());
        let after = core::mem::replace(&mut self.slots[to].linked_here[list], link);
        let its = &mut self.links.all[link];
        (its.before, its.after) = (NONE, after);
        if after != NONE {
            self.links.all[after].before = link;
        }
    }

    /// Takes a link out of its list.
    fn detach(&mut self, link: u32) {
        let its = self.links.get(link);
        let (to, list, before, after) = (its.to(), its.list(), its.before, its.after);
        if let Some(Straightened::To { link: next, .. }) = &mut self.straightened
            && *next == link
        {
            *next = after;
        }
        if after != NONE {
            self.links.all[after].before = before;
        }
        if before == NONE {
            self.slots[to].linked_here[list] = after;
        } else {
            self.links.all[before].after = after;
        }
    }

    /// Has a link go to where its unit is entered from now on, `host`: the code itself, or the gate in front of it. False, and nothing
    /// changes, if that is too far.
    pub(crate) fn turn_link(
        &mut self,
        level: usize,
        exit: u32,
        host: u64,
        is_straight: bool,
    ) -> bool {
        let area = &mut self.code[level].area;
        let at = displacement_of(area, exit);
        let Some((distance, link)) =
            displacement(area.run(at), host).zip(self.link_at(level, exit))
        else {
            return false;
        };
        if self.links.get(link).is_straight() != is_straight {
            self.detach(link);
            self.links.all[link].to ^= STRAIGHT;
            self.attach(link);
        }
        self.code[level].area.store(at, distance);
        if !is_straight {
            // From straight to a gate, which nobody may pass by any more. The other way round both are right.
            self.fresh.wrote();
        }
        true
    }

    /// Has a straight link go to the gate, as whoever is where it comes from need not have found where it goes any more. If there can be no
    /// gate it is cut.
    pub(crate) fn bend(&mut self, level: usize, exit: u32) {
        let to = self.link_of(level, exit).map(Link::to);
        let gate = to
            .zip(self.exit(level, exit).map(|(.., pc)| pc))
            .and_then(|(slot, pc)| {
                let key = self.placed.of(slot).key();
                let host = self.host_of(level, self.start_of(slot, pc)?);
                let generation = self.placed.generation(slot);
                let unit = UnitId { slot, generation };
                self.way_to(&key, Found { unit, pc, host })
            });
        if !gate.is_some_and(|gate| self.turn_link(level, exit, gate, false)) {
            self.ask_again(level, exit, Bound::LinkRun);
        }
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
        self.detach(link);
        self.links.all[link].after = self.links.free;
        self.links.free = link;
    }

    /// Cuts one link: the exit jumps to its stub.
    pub(crate) fn ask_again(&mut self, level: usize, exit: u32, why: Bound) {
        self.tell_cut(level, exit, why);
        self.unlink(level, exit);
        let area = &mut self.code[level].area;
        let at = displacement_of(area, exit);
        // Both are in one area, less than 2 GiB long.
        area.store(at, (exit - EXIT_CALL).wrapping_sub(at + 4));
        self.fresh.wrote();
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
            unit.va_page + 4 * u64::from(word),
            unit.ctx.0.into(),
            pc,
        ]))
    }

    /// The links to a unit, for [`Inner::next_linked`]. There can be tens of thousands, and nobody could refuse the memory for a list of
    /// them.
    pub(crate) fn linked_to(&self, slot: u32) -> [u32; 2] {
        self.slots[slot].linked_here
    }

    /// The exit of the next one. Until the one after that is asked for, its link may be cut, or go elsewhere or straight, but no other one.
    pub(crate) fn next_linked(&self, links: &mut [u32; 2]) -> Option<u32> {
        let first = links.iter_mut().find(|link| **link != NONE)?;
        let Link { exit, after, .. } = *self.links.get(*first);
        *first = after;
        Some(exit)
    }

    /// Has the exits of a unit ask again that are linked to other pages than its own.
    pub(crate) fn cut_own(&mut self, slot: u32, key: &Key) {
        let level = level(key.ctx);
        for exit in self.exits_of(slot) {
            if self.is_out(level, exit, key) {
                self.ask_again(level, exit, Bound::LinkAsleep);
            }
        }
    }

    /// Whether an exit is linked to another page than this.
    fn is_out(&self, level: usize, exit: u32, key: &Key) -> bool {
        let link = self.link_of(level, exit);
        link.is_some_and(|link| self.placed.of(link.to()).key() != *key)
    }

    /// Whether some exit of a page's unit is linked to another page.
    pub(crate) fn leads_out(&self, slot: u32, key: &Key) -> bool {
        self.exits_of(slot)
            .any(|exit| self.is_out(level(key.ctx), exit, key))
    }

    /// Cuts links from other pages to one, as when it falls asleep, or, if it `parts` with its run, has the straight ones [go to
    /// gates](Inner::bend), but no more than so many. Whether there may be more.
    pub(crate) fn thin(&mut self, key: &Key, most: usize, parts: bool) -> bool {
        let Some(page) = self.pages.get(key) else {
            return false;
        };
        let (level, slots, mut done) = (level(key.ctx), slots_of(&page.starts), 0);
        for slot in slots {
            for mut linked in self.slots[slot]
                .linked_here
                .into_iter()
                .skip(usize::from(parts))
            {
                while linked != NONE {
                    let Link { exit, after, .. } = *self.links.get(linked);
                    let from = self.placed.whose_exit(level, exit);
                    if from.is_none_or(|(_, unit)| unit.key() != *key) {
                        if done == most {
                            return true;
                        }
                        if parts {
                            self.bend(level, exit);
                        } else {
                            self.ask_again(level, exit, Bound::LinkAsleep);
                        }
                        done += 1;
                    }
                    linked = after;
                }
            }
        }
        false
    }

    /// Has the exits that are linked to a unit ask again, but for those of the page `but`: that falls asleep, and without it the
    /// unit goes.
    pub(crate) fn cut_links(&mut self, level: usize, slot: u32, but: Option<&Key>) {
        let why = but.map_or(Bound::LinkGone, |_| Bound::LinkAsleep);
        let mut links = self.linked_to(slot);
        while let Some(exit) = self.next_linked(&mut links) {
            let stays = but.is_some_and(|but| {
                let from = self.placed.whose_exit(level, exit);
                from.is_some_and(|(_, unit)| unit.key() == *but)
            });
            if !stays {
                self.ask_again(level, exit, why);
            }
        }
    }
}
