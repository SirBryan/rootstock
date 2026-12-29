//! Pages that came back after they had gone to make room, and are to go first again.
//!
//! The page that nobody has used for longest makes room first. That is right as long as what is used fits. A user who goes round
//! more programs than fit needs next what nobody has used for longest: it has just gone, and what comes for it takes the place of
//! what is needed after it. So a round that is a little too long would make all of its pages anew each time.
//!
//! Whoever comes back is asked when it was used last, before it went. If the page that would go now has been used since, then that
//! one is part of the same round, will be needed sooner, and stays: the one that came back is on trial, and of those only a few of
//! the last stay. If not, the one that would go is of no round any more: it goes, and who came back stays like any new page. So a
//! round keeps nearly all that fits, and a new one has the place of an old one from its second visit on.

use crate::Key;
use crate::queue::Queue;

/// One of so many that come back stays in any case, so that no round stays for ever that only seems to go on.
const STAYS: u32 = 16;

/// Of all pages, one of so many may be on trial before they go: those that somebody is still making units of.
const LAST: usize = 32;

/// Of one level.
#[derive(Default)]
pub(crate) struct Trial {
    pages: Queue<Tried>,
    count: usize,
    /// How many have come back.
    back: u32,
}

struct Tried {
    key: Key,
    /// The page's [`came`](crate::Page::came): there may be another of the same key by now.
    came: u64,
    /// If it is there until then, it has been there for as long as it had been away, and is like any other.
    until: u64,
}

impl Trial {
    pub(crate) fn bytes(&self) -> usize {
        self.pages.bytes()
    }

    /// A page comes back at `now`, that was used last at `used`, as pages' ages are counted. `oldest` is when the page was used last
    /// that goes next, or `None` if all that were looked at are in use.
    pub(crate) fn comes_back(&mut self, key: Key, now: u64, used: u64, oldest: Option<u64>) {
        self.back = self.back.wrapping_add(1);
        let is_round = oldest.is_none_or(|oldest| oldest > used);
        if is_round && !self.back.is_multiple_of(STAYS) {
            self.pages.push_back(Tried {
                key,
                came: now,
                until: now + (now - used),
            });
            self.count += 1;
        }
    }

    /// The one that goes, if there are more on trial than may stay of so many pages: the same until it has gone. `came` is that of the page
    /// there is.
    pub(crate) fn next(
        &mut self,
        pages: usize,
        now: u64,
        came: impl Fn(&Key) -> Option<u64>,
    ) -> Option<Key> {
        while self.count > pages / LAST {
            let first = self.pages.front()?;
            if first.until > now && came(&first.key) == Some(first.came) {
                return Some(first.key);
            }
            self.pages.pop_front();
            self.count -= 1;
        }
        None
    }
}
