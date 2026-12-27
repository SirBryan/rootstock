//! Whether what a vCPU may enter is what ARM's tables lead to: the feature `checks`, for whoever changes how marks, spaces
//! or return stacks come and go. A vCPU that enters the wrong page is seen here at once, and not when a program goes astray
//! some time later.
//!
//! Before some of the entries into translated code, this looks at these things, and says in the log what is wrong and how
//! much it has compared:
//!
//! - **The space.** EL0 runs by the marks of the program whose tables are in use.
//! - **The marks**, as gates read them, of some pages at each look, and all of them in turn. ARM's tables lead to the same
//!   frame. An entry that is another needs a `TLBI` and its `dsb` before it, which take the mark away. An entry that is gone
//!   may have its `TLBI` still to come, so that is looked at again after some time. One exception: what EL0 has found by a
//!   global mapping counts for all programs, as in a TLB, also for one whose own tables don't have that part yet.
//! - **The return stack**, which leads behind the gates. Each pair's unit is of a page that the vCPU has the mark of, or is about to
//!   let go of, and ARM's tables lead to its frame. The code there goes on at the pair's ARM address.
//! - **Units**: the one to be entered, those of the return stack, and some of the pages with marks. Their code is what was
//!   placed, each way out leads to the unit of its ARM address and past no gate that it has to ask, each gate asks for its
//!   own page's mark, and the page still has the words that the unit was made from. If it hasn't, the `IC IVAU` may be still to
//!   come, so that is looked at again after some time.
//! - **The lookup table** of the context, some entries at each look.
//! - **Each translation**, which is made a second time by a translator that has made nothing before, from the same words and
//!   with the same answers from memory.
//!
//! What it does not see: registers and flags on the way in, a translation that is wrong each time, and what an earlier start has
//! left in the file, but for the words that it is of. The tests of `xlate` and the program `endings` of `bare` are for those.
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use cache::{Flaw, Key, Place, UnitId};
use mmu::{Access, Regime, Tables, Walker};
use runtime::{Hints, Host, PAGE_WORDS, Peek, Reach, Translate, Undone};
use state::{Cpu, Vcpu};
use unit::{Ctx, Unit};

use crate::codes::{Around, Codes, Shared, words};
use crate::log::log;
use crate::vcpus::{self, El};
use crate::x86;
use crate::{code, guest, host};

/// Every so many entries to EL0, and to EL1.
const EVERY: [u64; 2] = [4, 16];
/// Cycles, about 2 ms: longer than a `TLBI` is on its way.
const LONG: u64 = 1 << 23;
/// Pairs of the return stack at each look.
const PAIRS: u64 = 6;
const DOUBTS: usize = 64;
/// Units of the pages with marks at each look.
const UNITS: usize = 4;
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
    /// Units whose page had other words, and at which turn and time.
    old: Vec<(UnitId, usize, u64)>,
    /// A page's words.
    words: Vec<u32>,
    turn: usize,
    /// Pages, pairs, spaces and units that were compared.
    compared: [u64; 4],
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
            old: Vec::new(),
            words: Vec::new(),
            turn: 0,
            compared: [0; 4],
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

    /// Before vCPU `cpu` enters translated code of a level, at `rip` and with `rsp`.
    pub(crate) fn look(
        &mut self,
        (cpu, codes, shared): (usize, &Codes, &Shared),
        regime: &Regime,
        around: &mut impl Around,
        (ctx, rip, rsp): (Ctx, u64, u64),
    ) {
        let el = El::of(ctx);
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
        self.look_at_unit((cpu, shared), rip);
        self.turn = self.turn.wrapping_add(1);
        if let Some(flaw) = shared.cache.look_over_table(ctx, self.turn) {
            self.say(cpu, format_args!("the lookup table has {flaw:x?}"));
        }
        let all = self.compared.iter().sum::<u64>();
        if all >= self.told + self.told.clamp(1 << 12, 1 << 21) {
            self.told = all;
            let [pages, pairs, spaces, units] = self.compared;
            let (borrowed, wrong) = (self.borrowed, self.wrong);
            log!(
                "checks: cpu {cpu} compared {pages} pages, {borrowed} of them of a region that only others have mapped, {pairs} returns, {spaces} spaces and {units} units: {wrong} wrong"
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
        let pages = marked.iter().flat_map(|its| &its.pages);
        let from = self.turn % 32 / UNITS * UNITS;
        for key in pages.skip(from).take(UNITS) {
            self.compared[3] += 1;
            let words = &mut self.words;
            let flaw = cache.look_over_one_of(key, self.turn, code::get(), |key| read(key, words));
            if let Some(flaw) = flaw.filter(|&flaw| flaw != Flaw::Words) {
                self.say(cpu, format_args!("a unit of {key:x?} has {flaw:x?}"));
            }
        }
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
            let goes_on = [0, 4].map(|before| origin.pc.wrapping_add(before));
            let is_there = is_there && goes_on.contains(&pc);
            self.look_at_unit((cpu, shared), host);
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

    /// The unit that has a host address, where the vCPU is about to be.
    fn look_at_unit(&mut self, (cpu, shared): (usize, &Shared), at: u64) {
        let words = &mut self.words;
        let looked = (shared.cache).look_over(at, code::get(), |key| read(key, words));
        let Some((unit, key, flaw)) = looked else {
            return;
        };
        self.compared[3] += 1;
        // Without the mark it stands before a shut gate, or is about to let go of the unit.
        let flaw = flaw.filter(|&flaw| flaw != Flaw::Words || shared.cache.has_mark(cpu, &key));
        let now = x86::rdtsc();
        let before = self.old.iter().position(|&(old, ..)| old == unit);
        match (flaw, before) {
            (Some(Flaw::Words), None) if self.old.len() < DOUBTS => {
                self.old.push((unit, self.turn, now))
            }
            (Some(Flaw::Words), Some(n))
                if self.old[n].1 != self.turn && now.wrapping_sub(self.old[n].2) > LONG =>
            {
                self.old.swap_remove(n);
                let what = "is entered long after its words have changed";
                self.say(cpu, format_args!("the unit of {key:x?} at {at:#x} {what}"));
            }
            (None | Some(Flaw::Words), None) | (Some(Flaw::Words), Some(_)) => {}
            (None, Some(n)) => drop(self.old.swap_remove(n)),
            (Some(flaw), _) => {
                self.say(
                    cpu,
                    format_args!("the unit of {key:x?} at {at:#x} has {flaw:x?}"),
                );
            }
        }
    }
}

/// The words that a page has now. None, if it is not in the RAM.
fn read<'a>(key: &Key, to: &'a mut Vec<u32>) -> &'a [u32] {
    let words = if key.frame & 1 == 0 {
        PAGE_WORDS
    } else {
        PAGE_WORDS / 4
    };
    to.resize(words, 0);
    let ends = [key.at(0), key.at(words as u32 - 1)].map(guest::ram);
    let [Some(from), Some(_)] = ends else {
        return &[];
    };
    // SAFETY: the RAM is mapped for good, `to` is as long, and a page and words are aligned.
    unsafe { x86::copy_words(from.cast(), to.as_mut_ptr(), words) };
    to
}

/// A translator whose units are made twice, and compared.
pub(crate) struct Twice<'a, T>(pub(crate) &'a mut T);

/// What a translator has read of memory.
enum Peeked {
    Bytes(i64, bool, Vec<u8>),
    Pointer(i64, Option<i64>),
}

/// Writes down what memory answers.
struct Notes<'a> {
    peek: &'a mut dyn Peek,
    all: Vec<Peeked>,
}

impl Peek for Notes<'_> {
    fn read(&mut self, at: i64, to: &mut [u8]) -> bool {
        let read = self.peek.read(at, to);
        self.all.push(Peeked::Bytes(at, read, to.to_vec()));
        read
    }

    fn pointer(&mut self, at: i64) -> Option<i64> {
        let pointer = self.peek.pointer(at);
        self.all.push(Peeked::Pointer(at, pointer));
        pointer
    }
}

/// Answers the same again.
struct Again(alloc::vec::IntoIter<Peeked>);

impl Peek for Again {
    fn read(&mut self, at: i64, to: &mut [u8]) -> bool {
        match self.0.next() {
            Some(Peeked::Bytes(its, read, bytes)) if its == at && bytes.len() == to.len() => {
                to.copy_from_slice(&bytes);
                read
            }
            _ => false,
        }
    }

    fn pointer(&mut self, at: i64) -> Option<i64> {
        match self.0.next() {
            Some(Peeked::Pointer(its, pointer)) if its == at => pointer,
            _ => None,
        }
    }
}

/// Units that came out otherwise the second time.
static OTHERWISE: AtomicU64 = AtomicU64::new(0);

impl<T: Translate> Translate for Twice<'_, T> {
    fn translate(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        hints: &Hints<'_>,
        peek: &mut dyn Peek,
        out: &mut Unit,
    ) -> bool {
        let mut notes = Notes {
            peek,
            all: Vec::new(),
        };
        if !self.0.translate(words, entry, ctx, hints, &mut notes, out) {
            return false;
        }
        let mut again = Again(notes.all.into_iter());
        let mut unit = Unit::default();
        host::translator().translate(words, entry, ctx, hints, &mut again, &mut unit);
        if unit != *out && OTHERWISE.fetch_add(1, Ordering::Relaxed) < LINES {
            let at = out.code.iter().zip(&unit.code).position(|(a, b)| a != b);
            log!(
                "checks: WRONG: the unit of word {entry} for {ctx:x?} is another the second time, from byte {at:?} on"
            );
        }
        true
    }

    fn goes_on(&self, word: u32, ctx: Ctx) -> bool {
        self.0.goes_on(word, ctx)
    }

    fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32) {
        self.0.operate(number, cpu, word);
    }

    fn access(
        &mut self,
        number: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), Undone> {
        self.0.access(number, vcpu, word, host)
    }

    fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
        self.0.reach(vcpu, word)
    }
}
