//! Which translated code a vCPU may run, and what a `TLBI` or other tables do to that.
//!
//! All that vCPUs share for it is in [`Shared`], and what is one vCPU's in [`Codes`]. The machine around them, with
//! the ARM tables to read and the other vCPUs to wait for, is [`Around`]: the monitor's own, or a test's that decides
//! in which order the vCPUs take their steps.
use core::ops::RangeInclusive;

use cache::{Cache, Moment};
use mmu::{Fault, LastTable, Leaf, Op, Regime, Tables, Walker};
use runtime::{CodePage, PAGE_WORDS};
use state::Ready;
use unit::SpaceId;

use crate::blocks::Blocks;
use crate::lock::Lock;
use crate::regions::{Member, Regions};
use crate::spaces::{Program, Spaces};

/// What all vCPUs share.
pub(crate) struct Shared {
    pub(crate) cache: Cache,
    pub(crate) blocks: Blocks,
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

/// What one vCPU may run.
pub(crate) struct Codes {
    /// The vCPU's number.
    number: usize,
    /// The space it is in, as far as code goes, and what for. EL1 may use other tables meanwhile: see
    /// [`Codes::space`].
    own: Option<(Program, SpaceId)>,
    /// EL1 has met code that belongs to `own`.
    own_kernel: bool,
    /// Which code of other programs its programs run.
    member: Member,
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
            spaces: Lock::new(Spaces::new()),
            regions: Regions::new(),
        }
    }

    /// Drops the code of a region at some addresses.
    fn drop_shared(&self) -> impl Fn(u8, RangeInclusive<u64>) -> Moment {
        |region, va| {
            let region = SpaceId::region(region);
            self.cache.drop_mapping(Some(region..=region), va)
        }
    }
}

impl Codes {
    pub(crate) fn new(number: usize) -> Codes {
        Codes {
            number,
            own: None,
            own_kernel: false,
            member: Member::new(number),
            queued: None,
        }
    }

    /// The space of the vCPU, whose programs' code [`Codes::share`] has looked at.
    ///
    /// While EL1 runs nothing but what all spaces share, the last space is as good as its own. Kernels go
    /// through others: at a switch between programs, they load the new ASID and the new tables one after the other,
    /// with empty tables in between.
    pub(crate) fn space(&mut self, shared: &Shared, regime: &Regime, el1: bool) -> SpaceId {
        if !regime.on {
            return SpaceId::FLAT;
        }
        let own = match self.own {
            Some((_, own)) if el1 && !self.own_kernel => own,
            _ => self.enter_own(shared, regime),
        };
        own.within(self.member.region())
    }

    /// Whether EL1 runs nothing but what all spaces share, whichever tables there are.
    #[cfg(target_os = "none")]
    pub(crate) const fn serve_every_space(&self) -> bool {
        !self.own_kernel
    }

    /// Before EL0 runs: goes to the region of the code that its tables have.
    pub(crate) fn share(&mut self, shared: &Shared, regime: &Regime, around: &mut impl Around) {
        if !regime.on {
            return;
        }
        let own = self.enter_own(shared, regime);
        let member = &mut self.member;
        around.by_hand(|tables| {
            let drop = &shared.drop_shared();
            shared.regions.enter(member, own, regime, tables, drop);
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
        /// What the code cache itself sees as one page.
        const KNOWN: u32 = cache::PAGE.ilog2();
        let member = &self.member;
        let mut page = around.by_hand(|tables| {
            let walk = || loop {
                let (leaf, place) = Walker::new(tables, regime)
                    .walk_in_last(at, el0)
                    .and_then(|found| check(&found.0).map(|()| found))?;
                if leaf.bits <= KNOWN || shared.blocks.note(at, leaf.bits) {
                    return Ok::<(Leaf, Option<(LastTable, u64)>), Fault>((leaf, place));
                }
            };
            let (leaf, is_shared) = if el0 && regime.on && is_low(at) {
                let drop = &shared.drop_shared();
                shared.regions.find(member, at, tables, walk, drop)?
            } else {
                (walk()?.0, false)
            };
            // With the MMU off, a walk speaks of 4 KiB only because nothing says more.
            let words = if leaf.bits < KNOWN && regime.on {
                PAGE_WORDS / 4
            } else {
                PAGE_WORDS
            };
            Ok(CodePage {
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
            })
        })?;
        if page.space == OWN {
            page.space = self.enter_own(shared, regime).within(self.member.region());
            self.own_kernel |= !el0;
        }
        Ok(page)
    }

    /// Goes to the space of the tables that are used now, if it is not there.
    fn enter_own(&mut self, shared: &Shared, regime: &Regime) -> SpaceId {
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
            shared.regions.renewed(None);
            spaces.lock().left(None, ticket);
        };
        (self.own, self.own_kernel) = (Some((to, own)), false);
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
    /// one's.
    fn unshare(
        &mut self,
        shared: &Shared,
        around: &mut impl Around,
        (va, all): (&RangeInclusive<u64>, bool),
        ready: &mut Ready,
    ) {
        if !all {
            self.member.dropped(va);
            *ready = Ready::NOT;
            return;
        }
        let member = &mut self.member;
        let dropped = around.by_hand(|tables| {
            let drop = &shared.drop_shared();
            shared.regions.look(member, va, tables, drop)
        });
        if !self.member.is_in() {
            *ready = Ready::NOT;
        }
        if let Some(moment) = dropped {
            self.queue(moment);
        }
    }

    /// Mappings were dropped, `all` vCPUs' or this one's: so is the code that was reached by them.
    pub(crate) fn unmap(
        &mut self,
        shared: &Shared,
        around: &mut impl Around,
        (op, all): (Op, bool),
        ready: &mut Ready,
    ) {
        let cache = &shared.cache;
        // Of `asid`, or of all.
        let leave = |asid, drop: &dyn Fn() -> Moment| {
            let ticket = shared.spaces.lock().leave(asid);
            // Before the numbers are given to other tables.
            shared.regions.renewed(asid);
            let moment = drop();
            shared.spaces.lock().left(asid, ticket);
            moment
        };
        // Translated code is every vCPU's, so it goes for all. An ASID's goes in all of its spaces: the kernel
        // says nothing of tables.
        let dropped = match op {
            Op::All => {
                self.unshare(shared, around, (&(0..=u64::MAX), all), ready);
                leave(None, &|| cache.drop_mapping(None, 0..=u64::MAX))
            }
            Op::Space(asid) => leave(Some(asid), &|| cache.drop_spaces(SpaceId::all_of(asid))),
            Op::Range { asid, va, len } => {
                let last = va.saturating_add(len - 1);
                let (first, last) = shared.blocks.around(va, last);
                if is_low(first) {
                    self.unshare(shared, around, (&(first..=last), all), ready);
                }
                cache.drop_mapping(asid.map(SpaceId::all_of), first..=last)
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
