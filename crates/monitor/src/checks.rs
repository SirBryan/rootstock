//! Whether what a vCPU may enter is what ARM's tables lead to: the feature `checks`, for whoever changes how marks, spaces
//! or return stacks come and go. A vCPU that enters the wrong page is seen here at once, and not when a program goes astray
//! some time later.
//!
//! Before some of the entries into translated code, this looks at three things, and says in the log what is wrong and how
//! much it has compared:
//!
//! - **The space.** EL0 runs by the marks of the program whose tables are in use.
//! - **The marks**, as gates read them, of some pages at each look, and all of them in turn. ARM's tables lead to the same
//!   frame. An entry that is another needs a `TLBI` and its `dsb` before it, which take the mark away. An entry that is gone
//!   may have its `TLBI` still to come, so that is looked at again after some time. One exception: what EL0 has found by a
//!   global mapping counts for all programs, as in a TLB, also for one whose own tables don't have that part yet.
//! - **The return stack**, which leads behind the gates. Each pair's unit is of a page that the vCPU has the mark of, or is about to
//!   let go of, and ARM's tables lead to its frame.
//!
//! What it does not see: registers and flags on the way in, wrong code in a unit of the right frame, and code that was
//! written and is run without an `IC IVAU`. For those there is the program `endings` of `bare`, among others.
use alloc::vec::Vec;
use cache::{Key, Place};
use mmu::{Access, Regime, Tables, Walker};

use crate::codes::{Around, Codes, Shared, words};
use crate::log::log;
use crate::vcpus::{self, El};
use crate::x86;

/// Every so many entries to EL0, and to EL1.
const EVERY: [u64; 2] = [4, 16];
/// Cycles, about 2 ms: longer than a `TLBI` is on its way.
const LONG: u64 = 1 << 23;
/// Pairs of the return stack at each look.
const PAIRS: u64 = 6;
const DOUBTS: usize = 64;
/// Lines about what is wrong, of each vCPU.
const LINES: u64 = 24;

/// What ARM's tables say of a page of code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Found {
    Same,
    /// No mapping, or one that may not be run.
    Nothing,
    /// The frame.
    Another(u64),
}

impl Found {
    /// Another program has found the page by a global mapping, and this one has nothing there.
    fn is_borrowed(self, is_common: bool) -> bool {
        self == Found::Nothing && is_common
    }
}

fn found(tables: &impl Tables, regime: &Regime, key: &Key, el0: bool) -> Found {
    let leaf = Walker::new(tables, regime).walk(key.va_page, el0).ok();
    let leaf = leaf.filter(|leaf| leaf.check(Access::Fetch, el0, false).is_ok());
    let frame = leaf.map(|leaf| cache::frame(leaf.at(key.va_page), words(regime, &leaf)));
    match frame {
        None => Found::Nothing,
        Some(frame) if frame == key.frame => Found::Same,
        Some(frame) => Found::Another(frame),
    }
}

/// A page with a mark that ARM's tables did not lead to.
struct Doubt {
    number: u32,
    key: Key,
    is_common: bool,
    el0: bool,
    /// ARM's ASID and table then.
    program: (u16, u64),
    since: u64,
}

pub(crate) struct Checks {
    entries: [u64; 2],
    places: [Place; 2],
    doubts: Vec<Doubt>,
    /// Pages, pairs and spaces that were compared.
    compared: [u64; 3],
    /// Pages that EL0 may enter by another program's global mapping, while its own tables don't lead there.
    borrowed: u64,
    wrong: u64,
    /// As many had been compared at the last line about that.
    told: u64,
}

impl Checks {
    pub(crate) const fn new() -> Checks {
        Checks {
            entries: [0; 2],
            places: [Place::FIRST; 2],
            doubts: Vec::new(),
            compared: [0; 3],
            borrowed: 0,
            wrong: 0,
            told: 0,
        }
    }

    fn say(&mut self, cpu: usize, what: core::fmt::Arguments) {
        self.wrong += 1;
        if self.wrong <= LINES {
            log!("checks: WRONG on cpu {cpu}: {what}");
        }
    }

    /// Before vCPU `cpu` enters translated code of a level, with `rsp`.
    pub(crate) fn look(
        &mut self,
        (cpu, codes, shared): (usize, &Codes, &Shared),
        regime: &Regime,
        around: &mut impl Around,
        (el, rsp): (El, u64),
    ) {
        let el0 = el == El::El0;
        let level = usize::from(!el0);
        self.entries[level] += 1;
        if !self.entries[level].is_multiple_of(EVERY[level]) || !regime.on {
            return;
        }
        if el0 {
            self.compared[2] += 1;
            if !codes.is_in(regime) {
                self.say(
                    cpu,
                    format_args!("EL0 goes by the marks of another program"),
                );
                return;
            }
        }
        self.look_at_marks((cpu, shared), regime, around, el0);
        self.look_at_returns((cpu, shared), regime, around, (el, rsp));
        let all = self.compared.iter().sum::<u64>();
        if all >= self.told + self.told.clamp(1 << 12, 1 << 21) {
            self.told = all;
            let [pages, pairs, spaces] = self.compared;
            let (borrowed, wrong) = (self.borrowed, self.wrong);
            log!(
                "checks: cpu {cpu} compared {pages} pages, {borrowed} of them of a region that only others have mapped, {pairs} returns and {spaces} spaces: {wrong} wrong"
            );
        }
    }

    fn look_at_marks(
        &mut self,
        (cpu, shared): (usize, &Shared),
        regime: &Regime,
        around: &mut impl Around,
        el0: bool,
    ) {
        let (cache, now) = (&shared.cache, x86::rdtsc());
        let program = crate::codes::program(regime);
        let place = &mut self.places[usize::from(!el0)];
        let marked = cache.marked(cpu, !el0, place);
        for (number, is_common, key) in marked.iter().flat_map(|its| {
            its.pages
                .iter()
                .map(|&key| (its.number, its.is_common, key))
        }) {
            // What EL1 finds in the low half may be of the space before.
            if !el0 && crate::codes::is_low(key.va_page) {
                continue;
            }
            self.compared[0] += 1;
            let is = around.by_hand(|tables| found(tables, regime, &key, el0));
            self.borrowed += u64::from(is.is_borrowed(is_common));
            let is_right = is == Found::Same || is.is_borrowed(is_common);
            let is_new = !self.doubts.iter().any(|doubt| doubt.key == key);
            if !is_right && is_new && self.doubts.len() < DOUBTS && cache.lets_in(cpu, number, &key)
            {
                self.doubts.push(Doubt {
                    number,
                    key,
                    is_common,
                    el0,
                    program,
                    since: now,
                });
            }
        }
        let doubts = core::mem::take(&mut self.doubts);
        for doubt in doubts {
            let Doubt {
                number,
                key,
                is_common,
                since,
                ..
            } = doubt;
            if !cache.lets_in(cpu, number, &key) {
                continue;
            }
            let is_here = doubt.el0 == el0 && (!el0 || doubt.program == program);
            if now.wrapping_sub(since) < LONG || !is_here {
                self.doubts.push(doubt);
                continue;
            }
            let is = around.by_hand(|tables| found(tables, regime, &key, el0));
            let is_right = is == Found::Same || is.is_borrowed(is_common);
            if !is_right && cache.lets_in(cpu, number, &key) {
                self.say(
                    cpu,
                    format_args!("the mark of {key:x?} stays, where the tables have {is:x?}"),
                );
            }
        }
    }

    fn look_at_returns(
        &mut self,
        (cpu, shared): (usize, &Shared),
        regime: &Regime,
        around: &mut impl Around,
        (el, rsp): (El, u64),
    ) {
        let cache = &shared.cache;
        for above in 0..PAIRS {
            let Some([host, pc]) = vcpus::pair(cpu as u32, el, rsp, above) else {
                return;
            };
            // SAFETY: the vCPU may return there now, so the unit's memory is still its own.
            let Some(origin) = (unsafe { cache.origin(host) }) else {
                // The end of the stack.
                return;
            };
            let key = origin.key;
            self.compared[1] += 1;
            let is = around.by_hand(|tables| found(tables, regime, &key, el == El::El0));
            // A call may be the last word of its page. Its unit goes on from there to the next page as any other does.
            let is_there = pc.wrapping_sub(key.va_page) <= cache::PAGE;
            let has_lost = cache.has_lost(cpu, &key);
            // With another frame there the `dsb` of the change is done, unless the vCPU is to look before it goes in.
            let is_another = matches!(is, Found::Another(_)) && cache.is_quiet_since_all(cpu);
            if !is_there || is_another || has_lost {
                self.say(
                    cpu,
                    format_args!(
                        "{el:?} may return to {pc:#x} by {key:x?}, its mark is lost: {has_lost}, and the tables have {is:x?}"
                    ),
                );
            }
        }
    }
}
