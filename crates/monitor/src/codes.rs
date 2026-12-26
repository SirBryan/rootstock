//! Which translated code a vCPU may run, and what a `TLBI` or other tables do to that.
//!
//! All that vCPUs share for it is in [`Shared`], and what is one vCPU's in [`Codes`]. The machine around them, with
//! the ARM tables to read and the other vCPUs to wait for, is [`Around`]: the monitor's own, or a test's that decides
//! in which order the vCPUs take their steps.
use alloc::vec;
use alloc::vec::Vec;
use core::ops::RangeInclusive;

use cache::{Cache, Moment};
use mmu::{Access, Fault, LastTable, Leaf, Op, Regime, Tables, Walker};
use runtime::{CodePage, PAGE_WORDS};
use state::{Parts, Ready};
use unit::{Ctx, SpaceId};

use crate::blocks::{Alone, Blocks};
use crate::lock::Lock;
use crate::regions::{self, Code, Member, REGIONS, Regions};
use crate::spaces::{Program, Spaces};

/// What the code cache itself sees as one page, in address bits.
const KNOWN: u32 = cache::PAGE.ilog2();

/// So many counts tell ASIDs apart.
const ASIDS: usize = 256;

/// What all vCPUs share.
pub(crate) struct Shared {
    pub(crate) cache: Cache,
    pub(crate) blocks: Blocks,
    alone: Alone,
    spaces: Lock<Spaces>,
    regions: Regions,
}

/// The machine around one vCPU.
pub(crate) trait Around {
    type Tables: Tables;
    /// Has `read` read ARM's tables. No `dsb` of another vCPU returns before it is done.
    fn by_hand<T>(&mut self, read: impl FnOnce(&Self::Tables) -> T) -> T;
    /// Interrupts the vCPUs that run translated code.
    fn call_others(&mut self);
    /// One turn of a wait for those vCPUs that are `behind`.
    fn pause_for(&mut self, behind: impl Fn(usize) -> bool);
}

/// Which of the spaces a vCPU has looked over since its last `TLBI` for itself alone.
struct Looks {
    /// How many it has done for all ASIDs, and for those with these last bits. Not in place, as this lies on a
    /// stack of 16 KiB when it is made.
    all: u64,
    of: Vec<u64>,
    /// The spaces it has looked over last, and how many there had been then.
    done: Vec<Option<(SpaceId, u64)>>,
}

impl Looks {
    fn new() -> Looks {
        Looks {
            all: 0,
            of: vec![0; ASIDS],
            done: vec![None; regions::KNOWN],
        }
    }

    /// It has done one.
    fn want(&mut self, asid: Option<u16>) {
        match asid {
            Some(asid) => self.of[usize::from(asid) % ASIDS] += 1,
            None => self.all += 1,
        }
    }

    /// Whether it has to look before it runs code of a space. It does so now.
    fn is_due(&mut self, own: SpaceId) -> bool {
        let count = self.all + self.of[usize::from(own.asid()) % ASIDS];
        let done = Some((own, count));
        let place = &mut self.done[regions::slot(own)];
        core::mem::replace(place, done) != done
    }
}

/// Has the vCPU, after a `TLBI` of its own, drop what its tables no longer lead to of the code of some spaces.
fn look_over(
    shared: &Shared,
    regime: &Regime,
    around: &mut impl Around,
    spaces: &RangeInclusive<SpaceId>,
) {
    around.by_hand(|tables| {
        let mut walker = Walker::new(tables, regime);
        shared.cache.look_over(spaces, |key| {
            let el0 = !key.ctx.has(Ctx::EL1);
            walker.walk(key.va_page, el0).is_ok_and(|leaf| {
                let page = (1 << leaf.bits.min(KNOWN)) - 1;
                leaf.at(key.va_page) & !page == key.frame
                    && leaf.check(Access::Fetch, el0, false).is_ok()
                    && (leaf.allows.global || key.space != SpaceId::GLOBAL)
            })
        });
    });
}

/// What one vCPU may run.
pub(crate) struct Codes {
    /// The vCPU's number.
    number: usize,
    /// The space it is in, as far as code goes, and what for. EL1 may use other tables meanwhile: see
    /// [`Codes::space`].
    own: Option<(Program, SpaceId)>,
    /// Which code of other programs its programs run.
    member: Member,
    looks: Looks,
    /// The last drop of this vCPU from the code cache that no `dsb` has waited for.
    queued: Option<Moment>,
}

/// What the tables and the ASID of a regime are for.
pub(crate) fn program(regime: &Regime) -> Program {
    let table = if regime.on {
        regime.low.map_or(0, |half| half.table)
    } else {
        u64::MAX
    };
    (regime.asid, table)
}

/// Whether an address is in the half that programs have.
pub(crate) const fn is_low(va: u64) -> bool {
    va >> 55 & 1 == 0
}

impl Shared {
    pub(crate) fn new(cache: Cache) -> Shared {
        Shared {
            cache,
            blocks: Blocks::new(),
            alone: Alone::new(),
            spaces: Lock::new(Spaces::new()),
            regions: Regions::new(REGIONS),
        }
    }
}

impl Code for Cache {
    fn drop(&self, region: u8, va: RangeInclusive<u64>) -> Moment {
        let region = SpaceId::region(region);
        self.drop_mapping(Some(region..=region), va)
    }

    fn moment(&self) -> Moment {
        Cache::moment(self)
    }
}

impl Codes {
    /// `parts` is what the vCPU's translated code asks.
    pub(crate) fn new(number: usize, parts: &'static Parts) -> Codes {
        Codes {
            number,
            own: None,
            member: Member::new(number, parts),
            looks: Looks::new(),
            queued: None,
        }
    }

    /// The space of the vCPU, whose programs' code [`Codes::share`] has looked at. Unless `exact`, the last one will do.
    ///
    /// While EL1 runs nothing but what all spaces share, the last space is as good as its own. Kernels go
    /// through others: at a switch between programs, they load the new ASID and the new tables one after the other,
    /// with empty tables in between.
    pub(crate) fn space(
        &mut self,
        shared: &Shared,
        regime: &Regime,
        around: &mut impl Around,
        exact: bool,
    ) -> SpaceId {
        if !regime.on {
            return SpaceId::FLAT;
        }
        let own = match self.own {
            Some((_, own)) if !exact => own,
            _ => self.enter_own(shared, regime, around),
        };
        own.within(self.member.region())
    }

    /// Before EL0 runs: goes to the region of the code that its tables have.
    pub(crate) fn share(&mut self, shared: &Shared, regime: &Regime, around: &mut impl Around) {
        if !regime.on {
            return;
        }
        let own = self.enter_own(shared, regime, around);
        let member = &mut self.member;
        around.by_hand(|tables| {
            let code = &shared.cache;
            shared.regions.enter(member, own, regime, tables, code);
        });
    }

    /// The page of code at `at`, an address without a tag. `check` says whether it may be run.
    pub(crate) fn page(
        &mut self,
        shared: &Shared,
        regime: &Regime,
        around: &mut impl Around,
        (at, el0): (u64, bool),
        check: impl Fn(&Leaf) -> Result<(), Fault>,
    ) -> Result<CodePage, Fault> {
        /// Stands for the space that the vCPU is in.
        const OWN: SpaceId = SpaceId::own(0, 0);
        let member = &self.member;
        let mut page = loop {
            let (page, is_alone) = around.by_hand(|tables| {
                let walk = || loop {
                    let (leaf, place) = Walker::new(tables, regime)
                        .walk_in_last(at, el0)
                        .and_then(|found| check(&found.0).map(|()| found))?;
                    if leaf.bits <= KNOWN || shared.blocks.note(at, leaf.bits) {
                        return Ok::<(Leaf, Option<(LastTable, u64)>), Fault>((leaf, place));
                    }
                };
                let (leaf, is_shared) = if el0 && regime.on && is_low(at) {
                    let code = &shared.cache;
                    shared.regions.find(member, at, tables, walk, code)?
                } else {
                    (walk()?.0, false)
                };
                let is_alone = leaf.allows.global && is_low(at) && regime.on && !is_shared;
                // With the MMU off, a walk speaks of 4 KiB only because nothing says more.
                let words = if leaf.bits < KNOWN && regime.on {
                    PAGE_WORDS / 4
                } else {
                    PAGE_WORDS
                };
                let page = CodePage {
                    words,
                    frame: leaf.at(at) & !(words as u64 * 4 - 1),
                    space: if !regime.on {
                        SpaceId::FLAT
                    } else if is_shared {
                        SpaceId::region(member.region())
                    } else if leaf.allows.global && !is_low(at) {
                        SpaceId::GLOBAL
                    } else {
                        OWN
                    },
                };
                Ok((page, is_alone))
            })?;
            if !is_alone || shared.alone.note(at) {
                break page;
            }
        };
        if page.space == OWN {
            let own = self.enter_own(shared, regime, around);
            page.space = own.within(self.member.region());
        }
        Ok(page)
    }

    /// Goes to the space of the tables that are used now, if it is not there, and looks over the code there if this
    /// vCPU has done a `TLBI` for itself alone since it last did.
    fn enter_own(&mut self, shared: &Shared, regime: &Regime, around: &mut impl Around) -> SpaceId {
        let own = self.go_to_own(shared, regime);
        if self.looks.is_due(own) {
            look_over(shared, regime, around, &own.in_any());
        }
        own
    }

    fn go_to_own(&mut self, shared: &Shared, regime: &Regime) -> SpaceId {
        let to = program(regime);
        if let Some((program, own)) = self.own
            && program == to
        {
            return own;
        }
        let spaces = &shared.spaces;
        let from = self.own.map(|(program, _)| program);
        let own = loop {
            let mut spaces_now = spaces.lock();
            if let Some(own) = spaces_now.go(from, to) {
                break own;
            }
            let oldest = spaces_now.oldest(to.0);
            drop(spaces_now);
            assert!(oldest.is_some(), "a vCPU is in every address space");
            let Some((space, ticket)) = oldest else {
                continue;
            };
            // No vCPU is in it, so nobody is to let go of anything before the number is given again.
            let _: Moment = shared.cache.drop_spaces(space.in_any());
            spaces.lock().left(None, ticket);
        };
        self.own = Some((to, own));
        own
    }

    /// The regime has changed. `ready` is what an ERET to EL0 goes on with.
    pub(crate) fn follow(
        &mut self,
        shared: &Shared,
        (before, now): (&Regime, &Regime),
        ready: &mut Ready,
    ) {
        // Whatever says where EL0's code is.
        let low = |regime: &Regime| Regime {
            high: None,
            ..*regime
        };
        if low(before) != low(now) {
            shared.regions.leave(&mut self.member);
            // EL0's return stack and lookup table are another program's now, and an ERET may go on with them
            // without asking for the space. This has it ask.
            *ready = Ready::NOT;
        }
    }

    /// Sees to the code that programs share, when mappings of these addresses are dropped, `all` vCPUs' or this
    /// one's: those of an ASID, which has none of a global page, or of every one.
    fn unshare(
        &mut self,
        shared: &Shared,
        around: &mut impl Around,
        (va, asid, all): (&RangeInclusive<u64>, Option<u16>, bool),
        ready: &mut Ready,
    ) {
        let (regions, member) = (&shared.regions, &mut self.member);
        if !all {
            if asid.is_some() {
                member.look_again();
            } else {
                regions.dropped(member, va);
            }
            *ready = Ready::NOT;
            return;
        }
        let (last, own) =
            around.by_hand(|tables| regions.look(member, va, asid, tables, &shared.cache));
        if own {
            *ready = Ready::NOT;
        }
        if let Some(moment) = last {
            self.queue(moment);
        }
    }

    /// This vCPU has dropped its mappings of an ASID, or all it has. Kernels do so at switches between programs, and
    /// for the others nothing has changed. So its code stays, but this vCPU looks whether its own tables lead there
    /// still: now for the kernel's, and for a program's before it next runs that.
    fn look_again(
        &mut self,
        shared: &Shared,
        regime: &Regime,
        around: &mut impl Around,
        asid: Option<u16>,
        ready: &mut Ready,
    ) {
        self.looks.want(asid);
        // Of the code that programs share, what this one's tables lead to.
        self.unshare(shared, around, (&(0..=u64::MAX), asid, false), ready);
        if asid.is_none() && regime.on {
            look_over(shared, regime, around, &(SpaceId::GLOBAL..=SpaceId::GLOBAL));
        }
    }

    /// Mappings were dropped, `all` vCPUs' or this one's: so is the code that was reached by them.
    pub(crate) fn unmap(
        &mut self,
        shared: &Shared,
        regime: &Regime,
        around: &mut impl Around,
        (op, all): (Op, bool),
        ready: &mut Ready,
    ) {
        match op {
            Op::All if !all => return self.look_again(shared, regime, around, None, ready),
            Op::Space(asid) if !all => {
                return self.look_again(shared, regime, around, Some(asid), ready);
            }
            _ => {}
        }
        let cache = &shared.cache;
        // Of `asid`, or of all.
        let leave = |asid, drop: &dyn Fn() -> Moment| {
            let ticket = shared.spaces.lock().leave(asid);
            let moment = drop();
            shared.spaces.lock().left(asid, ticket);
            moment
        };
        // Translated code is every vCPU's, so it goes for all. An ASID's goes in all of its spaces: the kernel
        // says nothing of tables.
        let dropped = match op {
            Op::All => {
                self.unshare(shared, around, (&(0..=u64::MAX), None, all), ready);
                leave(None, &|| cache.drop_mapping(None, 0..=u64::MAX))
            }
            Op::Space(asid) => {
                let whose = (&(0..=u64::MAX), Some(asid), all);
                self.unshare(shared, around, whose, ready);
                leave(Some(asid), &|| cache.drop_spaces(SpaceId::all_of(asid)))
            }
            Op::Range { asid, va, len } => {
                let last = va.saturating_add(len - 1);
                let (first, last) = shared.blocks.around(va, last);
                let mut spaces = asid.map(SpaceId::all_of);
                if is_low(first) {
                    self.unshare(shared, around, (&(first..=last), None, all), ready);
                    // It is for what is global there too.
                    if spaces.is_some() && shared.alone.is_any(first, last) {
                        spaces = None;
                    }
                }
                cache.drop_mapping(spaces, first..=last)
            }
        };
        self.queue(dropped);
    }

    /// The next `dsb` is to wait until nobody runs what was dropped at `moment`.
    pub(crate) fn queue(&mut self, moment: Moment) {
        self.queued = self.queued.max(Some(moment));
    }

    pub(crate) const fn unfinished(&self) -> bool {
        self.queued.is_some()
    }

    /// [`Codes::finish`] if there is nobody to wait for. Whether it is done.
    pub(crate) fn finish_alone(&mut self, shared: &Shared) -> bool {
        if let Some(moment) = self.queued {
            shared.cache.quiet(self.number);
            if !shared.cache.passed(moment) {
                return false;
            }
            self.queued = None;
        }
        true
    }

    /// At a `dsb`: waits until every vCPU has let go of what this one has dropped. This one is out of
    /// translated code. It goes on answering, so two that wait for each other both get on.
    pub(crate) fn finish(&mut self, shared: &Shared, around: &mut impl Around) {
        let (cache, number) = (&shared.cache, self.number);
        let Some(moment) = self.queued.take() else {
            return;
        };
        cache.quiet(number);
        if cache.passed(moment) {
            return;
        }
        around.call_others();
        while !cache.passed(moment) {
            around.pause_for(|cpu| cache.is_behind(cpu, moment));
            cache.quiet(number);
        }
    }
}
