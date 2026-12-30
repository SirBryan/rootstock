//! Which general registers hold what the vCPU has in the place of an ARM register.
//!
//! A register without a home is loaded from its place and stored there, by a scratch register mostly. While that holds the value, whoever
//! reads the place takes the register: a load for nothing at best, and at worst one that waits for the store in front of it.
//!
//! Nothing but the unit's own code writes the places while it runs, as no address of the guest's leads there, so what is known holds until
//! the unit writes the register or the place. It is forgotten wherever another way than straight on leads: at a place that is jumped to, and
//! behind a call, a jump, or an instruction that has a way through other code. The place is always written as well, so the ARM CPU's
//! state is what it was without this. A row that counts on it is none that a vCPU may enter: see `Row::enter`.
//!
//! Hot path: whoever translates calls this for each register and place that is written, so it looks only at registers that have something.

use core::mem::offset_of;

use state::Cpu;

use super::{Gpr, Mem, RAX, RBP};

/// Nothing was counted on.
const NEVER: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub(super) struct Kept {
    /// The registers that have what is in some place, a bit for each. The rest is good for these alone.
    held: u16,
    /// The ARM register whose place that is.
    places: [u8; 16],
    /// The other way round: for each ARM register, a bit for every register that has it in `places`, held or not.
    of: [u16; 32],
    /// Where the code ends that made it so.
    since: [u32; 16],
    /// The same, but of a copy where the copy was made.
    made: [u32; 16],
    /// The registers that the row counts on since before its start, a bit for each.
    needed: u16,
    /// The least of these for what was counted on.
    counted: u32,
    is_on: bool,
    /// Up to the next [`super::Asm::begin`] nothing is known, as other code may come between.
    is_shut: bool,
}

impl Kept {
    pub(super) const NONE: Kept = Kept {
        held: 0,
        places: [0; 16],
        // All have the first one in `places`.
        of: {
            let mut of = [0; 32];
            of[0] = !0;
            of
        },
        since: [0; 16],
        made: [0; 16],
        needed: 0,
        counted: NEVER,
        is_on: false,
        is_shut: false,
    };

    /// The ARM register whose place this is.
    fn place(memory: Mem) -> Option<u8> {
        let first = Mem::state(offset_of!(Cpu, x)).disp;
        let from = memory.disp - first;
        let is_one = memory.base == RBP && memory.index.is_none() && from % 8 == 0;
        u8::try_from(from / 8)
            .ok()
            .filter(|&at| is_one && from >= 0 && at < 32)
    }

    pub(super) fn turn_on(&mut self) {
        self.is_on = true;
    }

    pub(super) fn forget_all(&mut self) {
        self.held = 0;
    }

    pub(super) fn forget(&mut self, register: Gpr) {
        self.held &= !(1 << register.0);
    }

    /// So many words of 8 bytes were written there, or fewer.
    #[inline]
    pub(super) fn wrote(&mut self, memory: Mem, words: u32) {
        if memory.base == RBP && self.held != 0 {
            self.wrote_state(memory, words);
        }
    }

    fn wrote_state(&mut self, memory: Mem, words: u32) {
        if memory.index.is_some() {
            return self.forget_all();
        }
        let from = memory.disp - Mem::state(offset_of!(Cpu, x)).disp;
        let last = from + 8 * words as i32 - 1;
        for place in (from >> 3).max(0)..=(last >> 3).min(31) {
            self.held &= !self.of[place as usize];
        }
    }

    /// All 64 bits are the same in both, by code that ends at `end`.
    pub(super) fn is_same(&mut self, register: Gpr, memory: Mem, end: u32) {
        if self.is_on
            && !self.is_shut
            && let Some(place) = Self::place(memory)
        {
            self.has(usize::from(register.0), place, [end; 2]);
        }
    }

    /// `to` was made a copy of all of `from`, by code that ends at `end`.
    pub(super) fn is_copy(&mut self, to: Gpr, from: Gpr, end: u32) {
        let [to, from] = [to, from].map(|register| usize::from(register.0));
        if self.held >> from & 1 != 0 {
            self.has(to, self.places[from], [self.since[from], end]);
        }
    }

    fn has(&mut self, at: usize, place: u8, [since, made]: [u32; 2]) {
        self.of[usize::from(self.places[at])] &= !(1 << at);
        self.of[usize::from(place)] |= 1 << at;
        (self.places[at], self.since[at], self.made[at]) = (place, since, made);
        self.held |= 1 << at;
    }

    /// A register with what is there, `wanted` if that is one of them. From here on the code of the row that began at `started` counts on it.
    #[inline]
    pub(super) fn find(&mut self, memory: Mem, wanted: Option<Gpr>, started: u32) -> Option<Gpr> {
        if memory.base != RBP || self.held == 0 {
            return None;
        }
        let all = self.of[usize::from(Self::place(memory)?)] & self.held;
        if all == 0 {
            return None;
        }
        let wanted = wanted.filter(|register| all >> register.0 & 1 != 0);
        let register = wanted.unwrap_or(Gpr(all.trailing_zeros() as u8));
        let at = usize::from(register.0);
        self.counted = self.counted.min(self.since[at]);
        if self.made[at] <= started {
            self.needed |= 1 << at;
        }
        Some(register)
    }

    /// Until the next ARM instruction other code may come between, or the same code once more.
    pub(super) fn shut(&mut self) {
        self.forget_all();
        self.is_shut = true;
    }

    /// What was emitted since [`Kept::begin`] is taken back. What was known then isn't kept for that, as it happens seldom.
    pub(super) fn rewind(&mut self) {
        self.forget_all();
        self.counted = NEVER;
        self.needed = 0;
        self.is_shut = false;
    }

    /// The next ARM instruction begins.
    pub(super) fn begin(&mut self) {
        self.is_shut = false;
        self.needed = 0;
    }

    /// Whether the row counts on what this register held at its start.
    pub(super) fn is_needed(&self, register: Gpr) -> bool {
        self.needed >> register.0 & 1 != 0
    }

    /// Somebody may have done the instruction in place of its code, once that had come to `reached`: then the registers have what they had
    /// there. But `rax` has what is in the place of `loaded`, and nobody knows what if there is no such one.
    pub(super) fn done_by_hand(&mut self, reached: u32, loaded: Option<u8>) {
        for at in members(self.held) {
            let holds = if at == usize::from(RAX.0) {
                loaded == Some(self.places[at])
            } else {
                self.made[at] <= reached
            };
            if !holds {
                self.held &= !(1 << at);
            }
        }
    }

    pub(super) fn is_none(&self) -> bool {
        self.held == 0
    }

    pub(super) fn is_shut(&self) -> bool {
        self.is_shut
    }

    #[cfg(debug_assertions)]
    pub(super) fn is_on(&self) -> bool {
        self.is_on
    }

    /// Where the oldest code ends that was counted on since this was last asked.
    pub(super) fn counted(&mut self) -> Option<u32> {
        let since = core::mem::replace(&mut self.counted, NEVER);
        (since != NEVER).then_some(since)
    }
}

/// The bits that are set.
fn members(mut set: u16) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let at = set.trailing_zeros() as usize;
        set &= set.wrapping_sub(1);
        (at < 16).then_some(at)
    })
}
