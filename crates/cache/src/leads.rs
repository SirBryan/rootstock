//! Where vCPUs have gone on from a page's code to other units, for whoever follows its way without running it.

use alloc::vec::Vec;

use unit::Ctx;

use crate::links::displacement_of;
use crate::{Cache, Inner, Key, level};

/// A vCPU, or several, went on from a word of a page to a unit's start: by a branch, a call, a return, or as the code went on there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lead {
    pub from: u16,
    pub to: Key,
    pub word: u16,
}

impl Cache {
    /// Those of all units of a page that are linked now, by the word that they are from. Of a branch by a register these are the places
    /// that it went to most at first. `breathe` is called every few microseconds, with no lock held.
    #[must_use]
    pub fn leads(&self, key: &Key, breathe: &mut impl FnMut()) -> Vec<Lead> {
        let mut leads = Vec::new();
        for slot in self.slots_of(key) {
            breathe();
            self.inner.lock().leads_of(key, slot, &mut leads);
        }
        leads.sort_by_key(|lead| lead.from);
        leads.dedup();
        leads
    }

    /// The page that a context has at an address, if the lower half of its [digest](Cache::digest) is this one: it has units now, or
    /// they sleep.
    #[must_use]
    pub fn page_at(&self, ctx: Ctx, va_page: u64, digest: u32) -> Option<Key> {
        let mut found = None;
        self.records.with_address(ctx, va_page, |code, life, key| {
            if key.va_page == va_page
                && code
                    .digest_in(life)
                    .is_some_and(|its| its.0 as u32 == digest)
            {
                found = Some(*key);
            }
        });
        found
    }

    /// The page and the word of the call that put this pair on a return stack: the host address to return to, and the ARM one.
    /// `None`: no unit has that word's code there now. It may be of one that
    /// was dropped a moment ago. Any two numbers do, as the lock is held.
    #[must_use]
    pub fn call(&self, [host, pc]: [u64; 2]) -> Option<(Key, u16)> {
        let (key, its) = self
            .inner
            .lock()
            .placed
            .last_word_at(host.checked_sub(1)?)?;
        let word = its.wrapping_sub(key.va_page) / 4;
        (its.wrapping_add(4) == pc).then_some((key, word as u16))
    }

    /// The word where a vCPU came into the quick unit that has this host address: of several entries the last one in front of it. `None`: none
    /// is there now, or it can't be entered any more. Any number does, as in [`Cache::call`].
    #[must_use]
    pub fn entered(&self, host: u64) -> Option<(Key, u16)> {
        let inner = self.inner.lock();
        let slot = inner.placed.find_host(host)?.0.slot;
        let key = inner.placed.of(slot).key();
        let (unit, area) = (inner.placed.of(slot), &inner.code[level(key.ctx)].area);
        let its = unit
            .entries()
            .all()
            .filter(|_| inner.placed[slot].is_live());
        let before = its.filter_map(|entry| {
            let behind = host.checked_sub(area.run(unit.at + entry.host))?;
            Some((behind, entry.word as u16))
        });
        before.min().map(|(_, word)| (key, word))
    }
}

impl Inner {
    fn leads_of(&self, key: &Key, slot: u32, to: &mut Vec<Lead>) {
        let Some(unit) = self.found(key, slot) else {
            return;
        };
        let level = level(key.ctx);
        let area = &self.code[level].area;
        let notes = unit.notes();
        let own = self.own_exits(slot).filter_map(|exit| {
            let (_, _, pc) = self.exit(level, exit)?;
            Some((displacement_of(area, exit) - unit.at, exit, pc))
        });
        for (place, exit, pc) in own.chain(self.guessed(slot)) {
            let (Some(row), Some(link)) = (notes.side.locate(place), self.link_of(level, exit))
            else {
                continue;
            };
            let its = self.placed.of(link.to()).key();
            // Of instructions that are one row, the last is the branch.
            let from = row.word + u32::from(row.len) - 1;
            to.push(Lead {
                from: from as u16,
                to: its,
                word: (pc.wrapping_sub(its.va_page) / 4 % 4096) as u16,
            });
        }
    }
}
