//! What the high half's x86 tables were made from, in one list, so that a `TLBI` of all for one vCPU need not go through
//! them all to find that nothing has changed.
//!
//! A kernel's x86 tables are many hundred, and so are the entries for its blocks. All are made from some hundred
//! **pieces** of 4 KiB of ARM's tables, and of each the [word](super::watch) of its page says whether it was written. So a look at that word
//! does for up to four x86 tables of the last level, and one at a piece further up for all blocks that it has.
//!
//! - **Of the last level** there is a [`Place`] for each part of the addresses in which there is an x86 table. It is made with the
//!   first one there, and stays until the high half is dropped, as the tables do. If its piece was written, those tables are compared.
//! - **Of the levels above** there is one for each piece that a walk to anything in the high half goes by. If one of them
//!   was written, all those walks are made anew: the blocks are compared, and each part of the last level says which piece it is made from
//!   now. Nobody finds that out for less, but a kernel seldom writes there.
//!
//! Tables that a register leads to are the kernel's too. If it leads to others, or something in the high half goes by a piece that no
//! place is for yet, **nothing is known** until the next look, which then goes through all.
use alloc::vec::Vec;

use regret::Bound;

use super::watch::Watch;
use super::{HIGH, Hardware, LARGE, SPLIT, Shadow, TOP, What};
use crate::regime::{Half, Regime};
use crate::walk::{Noted, Walker};

/// So many places are 32 KB. macOS 27 had 606 x86 tables in the high half, up to four of which have one place.
const MOST: usize = 1000;
/// To begin with. With pages of 16 KiB one piece leads to 16 GiB.
const MOST_UPPER: usize = 64;

/// A part of the addresses, and the piece of ARM's table of the last level that it is made from.
#[derive(Clone, Copy, Debug)]
struct Place {
    /// The first address.
    va: u64,
    /// [`LastTable::packed`](crate::walk::LastTable::packed) of the table, or 0 if there was none.
    of: u64,
    /// The piece's page, or `usize::MAX`, and its word as it was before the x86 tables were compared, or 0.
    page: usize,
    state: u64,
}

/// A piece further up, of which no more than its page is of interest.
#[derive(Clone, Copy, Debug)]
struct Upper {
    page: usize,
    state: u64,
}

#[derive(Debug)]
pub(super) struct Places {
    /// The registers' word on the high half when it was looked at last.
    half: Option<Half>,
    /// By their addresses.
    last: Vec<Place>,
    upper: Vec<Upper>,
    /// Something is there that these don't speak for.
    is_new: bool,
    /// There are more than there is room for: all is gone through each time.
    is_full: bool,
}

/// The address bits of the part that one piece of ARM's last level is for.
fn bits(half: &Half) -> u32 {
    half.granule.bits() + 9
}

impl Places {
    pub(super) fn new() -> Places {
        Places {
            half: None,
            last: Vec::with_capacity(MOST),
            upper: Vec::with_capacity(MOST_UPPER),
            is_new: true,
            is_full: false,
        }
    }

    /// The high half is empty.
    pub(super) fn clear(&mut self) {
        self.last.clear();
        self.is_new = true;
        self.is_full = false;
    }

    /// The registers say this now.
    pub(super) fn follow(&mut self, regime: &Regime) {
        if self.half != regime.high {
            self.half = regime.high;
            // The parts may have another size.
            self.is_new = true;
        }
    }

    /// Where the place for `va` is, or belongs.
    fn find(&self, va: u64) -> Result<usize, usize> {
        self.last.binary_search_by_key(&va, |place| place.va)
    }

    /// An x86 table of the last level is about to come for `va`.
    pub(super) fn add_table(&mut self, va: u64) {
        let Some(half) = self.half else {
            return;
        };
        let va = va >> bits(&half) << bits(&half);
        if let Err(at) = self.find(va) {
            regret::filled(Bound::Parts, self.last.len() as u64 + 1, MOST as u64);
            if self.last.len() == MOST {
                self.is_full = true;
                regret::thrown(Bound::Parts, regret::hash(&[va]));
                return;
            }
            self.last.insert(
                at,
                Place {
                    va,
                    of: 0,
                    page: usize::MAX,
                    state: 0,
                },
            );
            self.is_new = true;
        }
    }

    /// A block comes that may go by a piece that isn't here.
    pub(super) fn add_block(&mut self) {
        self.is_new = true;
    }

    /// What is there for `va`, or comes, is made from ARM's table `of`, packed, and not all beside it was until now. If the place names another one, that
    /// one's page says nothing of it, even if the place is right again later.
    pub(super) fn doubt(&mut self, va: u64, of: u64) {
        let Some(half) = self.half else {
            return;
        };
        if let Ok(at) = self.find(va >> bits(&half) << bits(&half))
            && self.last[at].of != of
        {
            self.last[at].state = 0;
        }
    }
}

impl Shadow {
    /// A `TLBI` of all for this vCPU alone, in the high half.
    pub(super) fn compare_high<H: Hardware>(&mut self, h: &H, regime: &Regime) {
        let half = self.places.half.filter(|_| !self.places.is_full);
        let Some(half) = half else {
            self.compare(h, regime, None, HIGH, (true, What::All));
            return;
        };
        let watch = &self.watch;
        let upper = &self.places.upper;
        let is_known = |upper: &Upper| watch.is_unwritten(h, upper.page, upper.state);
        if self.places.is_new || !upper.iter().all(is_known) {
            self.walk_anew(h, regime, &half);
        }
        // Each place's last address.
        let last = (1 << bits(&half)) - 1;
        for n in 0..self.places.last.len() {
            let place = self.places.last[n];
            if self.watch.is_unwritten(h, place.page, place.state) {
                continue;
            }
            // Before anything of the piece is read.
            let state = self.watch.state(h, place.page);
            let part = (place.va, place.va + last);
            // All that is still there afterwards says what the piece did after that. Before the comparison, as that doubts it again if there is another
            // table by now.
            self.places.last[n].state = state;
            self.compare(h, regime, None, part, (true, What::All));
        }
    }

    /// Goes by ARM's upper tables to all that the high half has: compares the blocks, and finds the pieces that the others are
    /// made from.
    fn walk_anew<H: Hardware>(&mut self, h: &H, regime: &Regime, half: &Half) {
        let before = core::mem::take(&mut self.places.upper);
        let mut upper = Vec::with_capacity(MOST_UPPER);
        // One piece of the level above the last leads to so much. Whatever lies there is found by the same pieces.
        let bits = half.granule.bits() + half.granule.stride() + 9;
        let mut last = None;
        let watch = &self.watch;
        let mut go_by = |va: u64| {
            if last != Some(va >> bits) {
                last = Some(va >> bits);
                note(h, watch, (regime, va), &mut upper);
            }
        };
        let (mut walker, mut same) = (Walker::new(h, regime), true);
        for place in &mut self.places.last {
            go_by(place.va);
            let of = walker.last_table(place.va, false);
            let page = of.and_then(|of| watch.page_of(h, &of, place.va));
            let (of, page) = (of.map_or(0, |of| of.packed()), page.unwrap_or(usize::MAX));
            if (place.of, place.page) != (of, page) {
                (place.of, place.page, place.state) = (of, page, 0);
                same = false;
            }
        }
        let root = (self.high_root, TOP);
        self.view(h).visit(h, root, 2, HIGH, &mut |_, entry, at| {
            if entry & (LARGE | SPLIT) != 0 {
                go_by(at);
            }
        });
        same &= !self.compare(h, regime, None, HIGH, (true, What::Blocks));
        for upper in &mut upper {
            let old = before.iter().find(|old| old.page == upper.page);
            let old = old.map_or(0, |old| old.state);
            upper.state = self.watch.found(h, upper.page, (upper.state, old), same);
        }
        self.places.upper = upper;
        self.places.is_new = false;
    }
}

/// Has `upper` have each piece that a walk to `va` goes by, but for one of the last level, with its page's word as it was before
/// this returns, and before anything of the piece is read that counts.
fn note<H: Hardware>(h: &H, watch: &Watch, (regime, va): (&Regime, u64), upper: &mut Vec<Upper>) {
    loop {
        let tables = Noted::new(h);
        let _ = Walker::new(&tables, regime).last_table(va, false);
        let count = upper.len();
        for at in tables.places() {
            let page = h.page(h.guest_physical(at)).unwrap_or(usize::MAX);
            if !upper.iter().any(|upper| upper.page == page) {
                let state = watch.state(h, page);
                upper.push(Upper { page, state });
            }
        }
        // Else it was read before its page's word was. A walk to the same is then no other one.
        if upper.len() == count || tables.is_same() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Registers;

    #[test]
    fn with_more_parts_than_there_is_room_for_all_is_gone_through() {
        let registers = Registers {
            sctlr: 1,
            tcr: 17 | 17 << 16 | 2 << 14 | 1 << 30 | 1 << 36,
            ttbr0: 0,
            ttbr1: 1 << 14,
            mair: 0xff,
            pa_bits: 40,
        };
        let regime = Regime::new(&registers).unwrap();
        let mut places = Places::new();
        places.follow(&regime);
        // From the last one down, each two times: 8 MiB have one place.
        for n in (0..2 * MOST as u64).rev() {
            places.add_table((!0 << 47) + (n << 22));
            assert!(!places.is_full);
        }
        assert!(places.last.is_sorted_by_key(|place| place.va));
        places.add_table((!0 << 47) + (MOST as u64) * (2 << 22));
        assert!(places.is_full);
        assert_eq!(places.last.len(), places.last.capacity());
        places.clear();
        assert!(!places.is_full);
    }
}
