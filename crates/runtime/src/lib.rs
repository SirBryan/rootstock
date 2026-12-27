//! The loop around translated code (docs/interfaces.md, sections 5 and 6): it finds or makes the unit
//! for an ARM address, enters it, and does what it asks for. The monitor and the test hosts share it.
#![no_std]
extern crate alloc;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod exchange;
mod host;
mod registers;
mod slots;
#[cfg(test)]
mod tests;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering::SeqCst, fence};

use cache::store::{Kept, PageDigest};
use cache::{Addresses, Cache, ExitId, Found, Image, Key, Moment, Origin, PlaceError, Table, Walk};
use state::{Plan, Ready, Vcpu, host::RETURNS};
use unit::{Ctx, FlagsAt, Malformed, RegisterMap, SpaceId, Stub, Unit, Words};

use slots::Slots;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub use exchange::exchange;
pub use host::{
    Access, AfterFault, CodePage, Exception, Fault, Frame, Hints, Host, Left, Memory, Next, NoPeek,
    PAGE_WORDS, Part, Peek, Reach, SysReg, Translate, Undone,
};
pub use registers::{give, take};

/// Why a vCPU does not go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// The host said so ([`Next::Leave`]).
    Left,
    /// The code areas do not hold even one unit, or the tables' not one table.
    NoRoom,
    /// The translator made what is no unit.
    Malformed(Malformed),
    /// It made a unit that cannot be placed, or that has no entry where it was asked to.
    Unit(Option<PlaceError>),
    /// Translated code left at a host address that is in no unit.
    Lost(u64),
}

/// One vCPU's way through translated code.
pub struct Runtime<'a> {
    cache: &'a Cache,
    addresses: &'a dyn Addresses,
    plan: &'a Plan,
    kept: Option<&'a Kept<'a>>,
    /// The vCPU's number.
    number: usize,
    frame: Box<Frame>,
    words: Box<[u32; PAGE_WORDS]>,
    unit: Unit,
    /// What the return stacks of the vCPU hold and [`Private::ready`](state::Private::ready) says is from
    /// before the last `quiet`.
    stale: [bool; 2],
    /// The moment of the last `quiet`, and what was current then.
    seen: Option<(Moment, SpaceId)>,
    /// The lookup tables of the current space last used in EL0 and EL1: nearly every system call goes
    /// from one to the other and back.
    tables: [Option<(Ctx, [Table; 2])>; 2],
    /// [`Cache::tables_dropped`], from before they were asked for.
    dropped: u64,
    /// Why the vCPU comes for the code of an address.
    asks: Asks,
    /// An interruption came at a place where it could not be taken.
    interrupted: bool,
    float_traps: u64,
    slots: Slots,
    /// The words of the page that is translated whose units take tags out.
    tagged: Vec<u16>,
    /// And those that end the unit.
    ends: Words,
}

/// How often a unit or a table finds the cache full, though room was just made, before there is none for
/// it. For a unit an eighth of the cache goes each time, so by then everything has gone several times.
/// Fewer would do for a single vCPU; others may fill the room first.
const TRIES: u32 = 32;

/// Who has the vCPU come for the code of an address.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asks {
    /// The host, a link, or an `ERET` to EL0 that the host did by itself.
    Host,
    /// Code that has not found it in its table.
    Code,
    /// A region's unit at that address, which is not for this program now.
    Gate,
}

/// Where translated code left for.
enum Way {
    /// An ARM address, through this exit if it is one that can be linked.
    To(u64, Option<ExitId>),
    Stop(Stopped),
}

impl<'a> Runtime<'a> {
    #[must_use]
    pub fn new(
        cache: &'a Cache,
        addresses: &'a dyn Addresses,
        plan: &'a Plan,
        number: usize,
    ) -> Runtime<'a> {
        Runtime {
            cache,
            addresses,
            plan,
            kept: None,
            number,
            frame: Box::new(Frame::RESET),
            words: Box::new([0; PAGE_WORDS]),
            unit: Unit::default(),
            stale: [true; 2],
            seen: None,
            tables: [None; 2],
            dropped: 0,
            asks: Asks::Host,
            interrupted: false,
            float_traps: 0,
            slots: Slots::NONE,
            tagged: Vec::new(),
            ends: Words::NONE,
        }
    }

    /// Takes units from the translation file, and gives it the new ones.
    #[must_use]
    pub fn keeping(mut self, kept: &'a Kept<'a>) -> Runtime<'a> {
        self.kept = Some(kept);
        self
    }

    /// How often the CPU left a floating-point instruction to [`Translate::operate`]. Each time costs
    /// hundreds of instructions, so a program that does it in a loop needs other code.
    #[must_use]
    pub const fn float_traps(&self) -> u64 {
        self.float_traps
    }

    /// Runs from `vcpu.cpu.pc` until the host lets the vCPU leave. All ARM registers are in `vcpu`
    /// before and after.
    pub fn run(
        &mut self,
        vcpu: &mut Vcpu,
        host: &mut impl Host,
        translator: &mut impl Translate,
    ) -> Stopped {
        let mut way = Way::To(vcpu.cpu.pc, None);
        let stopped = loop {
            way = match way {
                Way::To(pc, exit) => {
                    let pc = host.target(vcpu, pc);
                    vcpu.cpu.pc = pc;
                    if self.interrupted {
                        self.interrupted = false;
                        after(host.interrupted(vcpu), pc)
                    } else {
                        self.go(vcpu, host, translator, exit)
                    }
                }
                Way::Stop(stopped) => break stopped,
            };
        };
        self.stale = [true; 2];
        self.seen = None;
        self.tables = [None; 2];
        self.cache.away(self.number);
        stopped
    }

    /// Runs from `pc` until translated code goes to an address it does not know the code of.
    fn go(
        &mut self,
        vcpu: &mut Vcpu,
        host: &mut impl Host,
        translator: &mut impl Translate,
        mut exit: Option<ExitId>,
    ) -> Way {
        let pc = vcpu.cpu.pc;
        if !pc.is_multiple_of(4) {
            return after(host.exception(vcpu, Exception::Misaligned), pc);
        }
        // An exit's number means nothing after a `quiet`.
        let mut space = host.space(vcpu);
        if self.settle(space) {
            exit = None;
            // It is in no unit now, and the return stacks are empty.
            let own = self.tables[1].is_some_and(|(_, [_, own])| own.space() != SpaceId::GLOBAL);
            vcpu.private.own_code &= own;
        }
        let ctx = ctx(vcpu);
        let asks = core::mem::replace(&mut self.asks, Asks::Host);
        // It may go on in the middle of what one unit has already.
        let returns = exit.is_none() && asks == Asks::Host;
        let mut tries = 0;
        let (start, [first, second]) = loop {
            // Translated code would go there without asking, so the way back from a system call or an
            // exception takes no walk and no copy either. An exit is to be linked, which needs the unit. And behind a
            // gate that was shut there is another.
            if exit.is_none()
                && asks != Asks::Gate
                && let Some(tables) = self.tables(space, ctx)
                && let Some(start) = self.look_up(vcpu, tables, pc, asks)
            {
                break (start, tables);
            }
            let (found, of) = match self.code(vcpu, host, translator, returns, &mut exit) {
                Ok(Ok(found)) => found,
                Ok(Err(fault)) => {
                    return after(host.exception(vcpu, Exception::Fetch(fault)), pc);
                }
                Err(stopped) => return Way::Stop(stopped),
            };
            if ctx.has(Ctx::EL1) && of != SpaceId::GLOBAL {
                // The table and what is on the return stack are for the space that EL1 was in last.
                let elsewhere = of != space;
                if elsewhere {
                    self.settle(of);
                    (space, exit) = (of, None);
                }
                vcpu.private.own_code = true;
                if elsewhere {
                    continue;
                }
            }
            // Asked for again, as making room for the code lets go of it.
            if let Some(tables) = self.tables(space, ctx)
                && let Some(tables) = self.reach((tables, asks), exit, found, of)
            {
                break (found.host, tables);
            }
            if tries == TRIES {
                return Way::Stop(Stopped::NoRoom);
            }
            tries += 1;
            exit = None;
            let moment = self.cache.drop_tables();
            self.wait_for(moment, vcpu, host);
        };
        let el1 = ctx.has(Ctx::EL1);
        if el1 {
            let to = &mut vcpu.private;
            (to.lookup, to.lookup_mask) = (first.at, first.mask);
            (to.second, to.second_mask) = (second.at, second.mask);
        } else {
            let to = &mut vcpu.shown;
            (to.lookup, to.lookup_mask) = (first.at, first.mask);
            (to.second, to.second_mask) = (second.at, second.mask);
        }
        registers::enter(&mut self.frame, &mut vcpu.cpu, self.plan, start);
        // Before the vCPU runs anything: `jump` goes by `ready` alone, and may be asked before the runtime has settled
        // in this level again.
        for (ready, stale) in vcpu.private.ready.iter_mut().zip(&mut self.stale) {
            if core::mem::take(stale) {
                *ready = Ready::NOT;
            }
        }
        let ready = &mut vcpu.private.ready[usize::from(el1)];
        if ready.ctx != ctx || ready.returns == 0 {
            // Code of another context is on it.
            let returns = host.empty_returns(el1);
            *ready = Ready { ctx, returns };
        }
        self.frame.gpr[usize::from(RETURNS)] = ready.returns;
        self.inside(vcpu, host, translator)
    }

    /// Lets go of everything dropped, if anything was since the last time or the space changed. True
    /// if so: nothing taken from the cache before means anything now.
    fn settle(&mut self, space: SpaceId) -> bool {
        let now = (self.cache.now(), space);
        if self.seen == Some(now) {
            return false;
        }
        self.stale = [true; 2];
        self.cache.quiet(self.number);
        // Most drops leave the tables alone, and asking for them takes the cache's lock.
        let dropped = self.cache.tables_dropped();
        if self.seen.is_none_or(|(_, before)| before != space) || self.dropped != dropped {
            self.tables = [None; 2];
            self.dropped = dropped;
        }
        self.seen = Some(now);
        true
    }

    /// Has translated code get to `found`, which is of the space `of`, by itself next time. Returns the tables it goes
    /// on with, which are others if those of the kernel are not for this unit; `None`: there is no room for that.
    fn reach(
        &mut self,
        (tables, asks): ([Table; 2], Asks),
        exit: Option<ExitId>,
        found: Found,
        of: SpaceId,
    ) -> Option<[Table; 2]> {
        let [first, _] = tables;
        if let Some(exit) = exit {
            self.cache.link(exit, found);
        } else if let Some(&table) = tables.iter().find(|table| table.space() == of) {
            // It refuses what another vCPU has just dropped.
            self.cache.enter(table, found);
            // The program's own unit that asks looks into its own table alone.
            if table != first && asks != Asks::Host && of.as_region().is_some() {
                self.cache.enter(first, found);
            }
        } else if first.space() != SpaceId::GLOBAL {
            // Everybody's, met by a program that is in a region.
            self.cache.enter(first, found);
        } else {
            let own = self.cache.table(self.number, of, first.ctx())?;
            self.cache.enter(own, found);
            self.tables[1] = Some((first.ctx(), [first, own]));
            return Some([first, own]);
        }
        Some(tables)
    }

    /// What the lookup tables have for `pc`: of those of its region only what the vCPU may run now.
    fn look_up(&self, vcpu: &Vcpu, tables: [Table; 2], pc: u64, asks: Asks) -> Option<u64> {
        let [first, second] = tables;
        self.cache.look_up(first, pc).or_else(|| {
            let is_regions = second.space().as_region().is_some();
            let may = !is_regions || vcpu.shown.parts.has(pc);
            let start = self.cache.look_up(second, pc).filter(|_| may)?;
            if is_regions && asks != Asks::Host {
                self.cache.enter_shared(tables, pc);
            }
            Some(start)
        })
    }

    /// The current lookup tables. In EL0 the first is the program's own, for its own units, and the second that of its
    /// region, for the region's. In EL1 it is the one all spaces share, twice until a unit is met that is not for all.
    fn tables(&mut self, space: SpaceId, ctx: Ctx) -> Option<[Table; 2]> {
        let el1 = ctx.has(Ctx::EL1);
        let last = &mut self.tables[usize::from(el1)];
        if let Some((its_ctx, tables)) = *last
            && its_ctx == ctx
        {
            return Some(tables);
        }
        let tables = if el1 && space != SpaceId::FLAT {
            [self.cache.table(self.number, SpaceId::GLOBAL, ctx)?; 2]
        } else {
            self.cache.tables(self.number, space, ctx)?
        };
        // The cache keeps only the last one right. So whatever comes of this, no way into this level that asks nobody
        // is to lead to the one before.
        self.stale[usize::from(el1)] = true;
        *last = Some((ctx, tables));
        Some(tables)
    }

    /// Finds the code of `vcpu.cpu.pc` and the space it is of, or has it made. `exit` is forgotten if that took a `quiet`.
    ///
    /// The vCPU `returns` if no code went there. Then it was mostly stopped there by an interrupt or a fault, which can be
    /// at any instruction, and what follows is in some unit already. Nobody keeps the one for the way back to that, as the
    /// place is another one each time.
    fn code(
        &mut self,
        vcpu: &Vcpu,
        host: &mut impl Host,
        translator: &mut impl Translate,
        returns: bool,
        exit: &mut Option<ExitId>,
    ) -> Result<Result<(Found, SpaceId), Fault>, Stopped> {
        let (mut tries, mut gave) = (0, false);
        loop {
            let since = self.cache.now();
            let page = match host.code_page(vcpu, vcpu.cpu.pc) {
                Ok(page) => page,
                Err(fault) => return Ok(Err(fault)),
            };
            let offset = vcpu.cpu.pc % (page.words as u64 * 4);
            let (va_page, word) = (vcpu.cpu.pc - offset, (offset / 4) as u32);
            let (frame, space) = (cache::frame(page.frame, page.words), page.space);
            let key = Key {
                frame,
                va_page,
                ctx: ctx(vcpu),
                space,
            };
            let walk = Walk {
                since,
                for_all: page.for_all,
            };
            if let Some(found) = self.cache.find(&key, word, walk) {
                return Ok(Ok((found, space)));
            }
            // A change after the walk is one after `since` as well, so `place` refuses what is made of
            // the wrong words.
            if let Err(fault) = host.copy_code(vcpu, &page, &mut self.words) {
                return Ok(Err(fault));
            }
            let words = &self.words[..page.words];
            if self.cache.compare(frame, since, words)
                && let Some(found) = self.cache.find(&key, word, walk)
            {
                return Ok(Ok((found, space)));
            }
            // Nothing that follows can do with less than it asks for. Once is enough: what has gone by then is more
            // than one unit takes.
            if !gave && self.kept.is_some_and(|kept| !kept.has_room()) {
                gave = true;
                *exit = None;
                let moment = self.cache.give_back();
                self.wait_for(moment, vcpu, host);
                continue;
            }
            let kept = self.kept.map(|kept| {
                let digest = || {
                    let known = self.cache.digest(&key);
                    known.unwrap_or_else(|| PageDigest::of(words))
                };
                (kept, host.part(Part::Find, digest))
            });
            let place = |unit: &Image| {
                let (cache, addresses) = (self.cache, self.addresses);
                let digest = kept.map(|(_, digest)| digest);
                let (id, start) = cache.place(key, walk, digest, unit, addresses)?;
                Ok(unit.entry(word).map(|entry| Found {
                    unit: id,
                    pc: vcpu.cpu.pc,
                    host: start + u64::from(entry),
                }))
            };
            let is_new = kept.is_some() && self.cache.is_new(&key);
            // Those of the file are larger than what is translated now, and there may be too little room for one.
            let served = kept.filter(|_| tries < TRIES);
            let unit = served.and_then(|(kept, digest)| {
                host.part(Part::Find, || kept.unit(digest, key.ctx, word, words))
            });
            let placed = unit
                .as_ref()
                .map(|unit| host.part(Part::Place, || place(unit)));
            let placed = match placed {
                // What the file has wrong is translated again.
                None | Some(Err(PlaceError::OutOfReach)) => {
                    clear(&mut self.unit);
                    let mut peek = Peeks {
                        host,
                        vcpu,
                        va_page,
                    };
                    self.cache.tagged(frame, &mut self.tagged);
                    let before = word.checked_sub(1).map(|before| words[before as usize]);
                    self.ends = Words::NONE;
                    match kept {
                        Some((kept, digest)) => kept.known(digest, key.ctx, &mut self.ends),
                        None => self.cache.known(&key, &mut self.ends),
                    }
                    let is_copy = returns
                        && self.ends != Words::NONE
                        && before.is_some_and(|before| translator.goes_on(before, key.ctx));
                    let hints = Hints {
                        tagged: &self.tagged,
                        ends: &self.ends,
                    };
                    let unit = &mut self.unit;
                    if !translator.translate(words, word, key.ctx, &hints, &mut peek, unit) {
                        return Err(Stopped::NoRoom);
                    }
                    if !self.unit.entries.iter().any(|entry| entry.word == word) {
                        return Err(Stopped::Unit(None));
                    }
                    let made = host.part(Part::Place, || Image::new(&self.unit, words));
                    let made = made.map_err(Stopped::Malformed)?;
                    let placed = host.part(Part::Place, || place(&made));
                    // Where it had no room, or came too late, it is wanted again.
                    if placed != Err(PlaceError::OutOfReach)
                        && !is_copy
                        && let Some((kept, digest)) = served
                    {
                        host.part(Part::Keep, || {
                            kept.add(digest, key.ctx, word, &made);
                        });
                    }
                    placed
                }
                Some(placed) => placed,
            };
            match placed {
                // If another vCPU has dropped it already, it is not linked or entered, and this one leaves it when it
                // is asked to.
                Ok(Some(found)) => {
                    if is_new && let Some((kept, digest)) = kept {
                        self.place_all(host, (key, walk), kept, (digest, words), unit.as_ref());
                    }
                    return Ok(Ok((found, space)));
                }
                Ok(None) => return Err(Stopped::Unit(None)),
                Err(PlaceError::Overtaken) => {}
                Err(PlaceError::Full) if tries < 2 * TRIES => {
                    tries += 1;
                    *exit = None;
                    let moment = self.cache.make_room(key.ctx);
                    self.wait_for(moment, vcpu, host);
                }
                Err(PlaceError::Full) => return Err(Stopped::NoRoom),
                Err(error) => return Err(Stopped::Unit(Some(error))),
            }
        }
    }

    /// Has all the units of a page at once that an earlier start made, or this one before the page's had to go. One by one,
    /// each would cost its first jump a walk, a copy of the page and a search. They are linked to one another as well.
    fn place_all(
        &self,
        host: &mut impl Host,
        (key, walk): (Key, Walk),
        kept: &Kept<'_>,
        (digest, words): (PageDigest, &[u32]),
        placed: Option<&Image>,
    ) {
        let mut all = host.part(Part::Find, || kept.all(digest, key.ctx, placed));
        loop {
            let units = host.part(Part::Find, || all.some(words));
            if units.is_empty() {
                break;
            }
            let place = || self.cache.place_more(key, walk, &units, self.addresses);
            if !host.part(Part::Place, place) {
                return;
            }
        }
        host.part(Part::Place, || self.cache.link_page(&key));
    }

    /// Waits until the memory of what was dropped at `moment` can be used again.
    fn wait_for(&mut self, moment: Moment, vcpu: &Vcpu, host: &mut impl Host) {
        self.settle(host.space(vcpu));
        host.call_others();
        while !self.cache.passed(moment) {
            // Another vCPU may be waiting for this one, for what it dropped a little later. It need not
            // wait until this one is done waiting.
            self.cache.quiet(self.number);
            self.cache.pause();
        }
        // They may have gone since `settle`.
        self.tables = [None; 2];
    }

    /// Enters the frame, and does what units ask for as long as they go on where they were.
    fn inside(
        &mut self,
        vcpu: &mut Vcpu,
        host: &mut impl Host,
        translator: &mut impl Translate,
    ) -> Way {
        loop {
            if self.interrupted {
                self.frame.eflags |= Frame::TRAP;
            }
            if cfg!(debug_assertions) {
                let origin = self.origin(self.frame.rip);
                let (slots, frame) = (&self.slots, &self.frame);
                slots.spoil(&mut vcpu.cpu, frame, self.plan, origin.as_ref());
            }
            let was_el1 = vcpu.private.ctx.has(Ctx::EL1);
            // SAFETY: `go` made the frame for an entry of a unit just found, and set the table and `rsp`.
            // After that only what a stub or a fault was to change did, and this vCPU has not been quiet.
            let left = unsafe { host.enter(vcpu, &mut self.frame) };
            if cfg!(debug_assertions) {
                self.slots.note(&vcpu.cpu);
            }
            // Of the level that it is at now: the host may have gone from one to the other.
            let level = usize::from(vcpu.private.ctx.has(Ctx::EL1));
            vcpu.private.ready[level].returns = self.frame.gpr[usize::from(RETURNS)];
            let rip = self.frame.rip;
            let way = match left {
                Left::Stub(stub @ (Stub::Lookup | Stub::Walk)) => {
                    let pc = self.frame.gpr[0];
                    let shut = stub == Stub::Walk;
                    let known = (!shut).then(|| self.jump(vcpu, host, pc));
                    if let Some(found) = known.flatten() {
                        self.go_straight(found);
                        None
                    } else {
                        self.asks = if shut {
                            Asks::Gate
                        } else if was_el1 && level == 0 {
                            Asks::Host
                        } else {
                            Asks::Code
                        };
                        self.store(vcpu, None, FlagsAt::Saved);
                        Some(Way::To(pc, None))
                    }
                }
                Left::Stub(Stub::Link) => {
                    let exit = ExitId(self.frame.gpr[0] as u32);
                    // SAFETY: the vCPU left by it just now.
                    let Some((pc, found)) =
                        (unsafe { self.cache.follow(exit, |pc| vcpu.shown.parts.has(pc)) })
                    else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    if let Some(found) = found
                        && !self.interrupted
                    {
                        self.go_straight(found);
                        None
                    } else {
                        self.store(vcpu, None, FlagsAt::Saved);
                        Some(Way::To(pc, Some(exit)))
                    }
                }
                Left::Stub(stub) => {
                    // The call is in the instruction's row; what follows it may not be.
                    let Some(origin) = self.origin(rip.wrapping_sub(1)) else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    self.take(vcpu, &origin);
                    self.stub(vcpu, host, translator, stub, &origin)
                }
                Left::Fault(access) => {
                    let Some(origin) = self.origin(rip) else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    self.take(vcpu, &origin);
                    // What has none is arithmetic or a branch, which reach no memory of the guest's.
                    let Some(word) = origin.instruction else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    let reach = translator.reach(vcpu, word);
                    let mut tag = false;
                    let answer = if let Some(access) = access {
                        let Access { va, write } = as_arm_has_it(access, reach);
                        host.data_fault(vcpu, word, va, write)
                    } else {
                        let Some(reach) = reach else {
                            return Way::Stop(Stopped::Lost(rip));
                        };
                        tag = is_tagged(vcpu, reach);
                        without_address(vcpu, host, word, reach)
                    };
                    match answer {
                        AfterFault::Next(Next::Resume) => {
                            // From its start, as the frame has not all of what the row made before the
                            // access: the upper halves of `ymm` are lost. Behind a store nothing needs it.
                            if rip - origin.start < origin.row.commit.into() {
                                self.frame.rip = origin.start;
                            }
                            None
                        }
                        AfterFault::Next(next) => onwards(next),
                        AfterFault::ByHand => by_hand(vcpu, host, translator, 0, word)
                            .or_else(|| self.met(tag, &origin))
                            .or_else(|| self.past(vcpu, &origin)),
                    }
                }
                Left::Float => {
                    let Some(origin) = self.origin(rip) else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    let Some(word) = origin.instruction else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    self.take(vcpu, &origin);
                    self.float_traps += 1;
                    translator.operate(0, &mut vcpu.cpu, word);
                    // Not behind it in the same unit: the code there may count on it that this did not trap,
                    // and so that none of its registers was a NaN. A new unit knows nothing of them.
                    Some(Way::To(origin.pc.wrapping_add(4), None))
                }
                Left::Interrupted => match self.origin(rip) {
                    // Rule 2: nothing of the instruction has been done that cannot be done again. A row
                    // may begin behind something that has, with a `commit` of 0.
                    Some(origin) if rip - origin.start < origin.row.commit.into() => {
                        self.interrupted = false;
                        self.take(vcpu, &origin);
                        Some(after(host.interrupted(vcpu), origin.pc))
                    }
                    // Inside an instruction, or in the stub of an exit: go on step by step.
                    _ => {
                        self.interrupted = true;
                        None
                    }
                },
            };
            if let Some(way) = way {
                return way;
            }
        }
    }

    /// The code of an address that a unit jumped to and that was not in the lookup table, if the vCPU can go there
    /// with its registers where they are: it is still where the runtime last was, and nobody has to walk.
    fn jump(&mut self, vcpu: &Vcpu, host: &mut impl Host, pc: u64) -> Option<Found> {
        let (pc, ctx, space) = (host.target(vcpu, pc), ctx(vcpu), host.space(vcpu));
        let level = usize::from(ctx.has(Ctx::EL1));
        // The host may have gone to another level by itself, or to another space, with a return stack or a table that
        // is not set up yet.
        let ready = vcpu.private.ready[level];
        let there = ready.ctx == ctx && ready.returns != 0;
        let same = self.seen.is_some_and(|(_, seen)| seen == space);
        if self.interrupted || !there || !same || !pc.is_multiple_of(4) {
            return None;
        }
        let (its_ctx, tables) = self.tables[level]?;
        let (shown, private) = (&vcpu.shown, &vcpu.private);
        let at = [
            [shown.lookup, shown.second],
            [private.lookup, private.second],
        ][level];
        if its_ctx != ctx || at != tables.map(|table| table.at) {
            return None;
        }
        // SAFETY: the vCPU has been quiet last in `settle`, and goes there now.
        unsafe { self.cache.follow_in(tables, pc, |pc| shown.parts.has(pc)) }
    }

    /// Goes on at the start of a unit, as an exit of the last one would.
    fn go_straight(&mut self, to: Found) {
        self.frame.eflags = Frame::RESET.eflags;
        self.frame.rip = to.host;
    }

    /// What the code was made from that this vCPU just left at `host`.
    fn origin(&self, host: u64) -> Option<Origin> {
        // SAFETY: an address in the cache's memory is that of the unit the vCPU was in. It has not been quiet since:
        // `settle` and `Host::synchronize` come after the last use of what the unit was made from.
        unsafe { self.cache.origin(host) }
    }

    /// Notes that `origin` was done by hand, for a tag alone if `tag`. If other code is to do it from now on,
    /// the vCPU leaves the unit.
    fn met(&self, tag: bool, origin: &Origin) -> Option<Way> {
        (tag && self.is_outdated(origin)).then(|| Way::To(origin.pc.wrapping_add(4), None))
    }

    /// Notes that the code of `origin` was made for another address than it has met. True: other code is to do it from
    /// now on, and the unit is gone.
    fn is_outdated(&self, origin: &Origin) -> bool {
        if !self.cache.met(origin) {
            return false;
        }
        if let Some(kept) = self.kept
            && let Some(digest) = self.cache.digest(&origin.key)
        {
            kept.outdate(digest, origin.key.ctx, origin.row.word);
        }
        true
    }

    /// Goes on in the unit behind the instruction `origin`, which was done here and not by its code.
    fn past(&mut self, vcpu: &mut Vcpu, origin: &Origin) -> Option<Way> {
        let pc = origin.pc.wrapping_add(4);
        // Others were done together with it, and they are still to do.
        let alone = origin.row.len == 1;
        let behind = alone.then(|| {
            // SAFETY: as in `origin`, which found this one since the vCPU left.
            unsafe { self.cache.behind(origin) }
        });
        // What is left of this instruction, or the next one. Other code may lie behind the last of a unit's part.
        let follows =
            |behind: &Origin| behind.pc == pc || behind.pc == origin.pc && behind.row.commit == 0;
        let behind = behind.flatten().filter(follows);
        let behind =
            behind.filter(|to| registers::load_flags(&mut self.frame, &vcpu.cpu, to.row.flags));
        let Some(behind) = behind else {
            return Some(Way::To(pc, None));
        };
        self.load(vcpu, behind.map.as_ref());
        self.frame.rip = behind.start;
        None
    }

    /// Does what a stub is for. `None`: go on behind the call.
    fn stub(
        &mut self,
        vcpu: &mut Vcpu,
        host: &mut impl Host,
        translator: &mut impl Translate,
        stub: Stub,
        origin: &Origin,
    ) -> Option<Way> {
        let Some(word) = origin.instruction else {
            return Some(Way::Stop(Stopped::Lost(self.frame.rip)));
        };
        let immediate = (word >> 5) as u16;
        let value = self.frame.gpr[0];
        let raise = |vcpu: &mut Vcpu, host: &mut dyn Host, exception| {
            Some(after(
                host.exception(vcpu, exception),
                origin.pc.wrapping_add(4),
            ))
        };
        let next = match stub {
            Stub::Svc => return raise(vcpu, host, Exception::Svc(immediate)),
            Stub::Hvc => return raise(vcpu, host, Exception::Hvc(immediate)),
            Stub::Brk => return raise(vcpu, host, Exception::Brk(immediate)),
            Stub::Undefined => return raise(vcpu, host, Exception::Undefined(word)),
            Stub::Eret => return raise(vcpu, host, Exception::Eret),
            Stub::FloatTrapped => return raise(vcpu, host, Exception::FloatTrapped),
            Stub::SysRead if SysReg(immediate) == SysReg::FPCR => {
                self.frame.gpr[0] = vcpu.cpu.fpcr.into();
                return None;
            }
            Stub::SysRead if SysReg(immediate) == SysReg::FPSR => {
                self.frame.gpr[0] = vcpu.cpu.fpsr().into();
                return None;
            }
            Stub::SysWrite if SysReg(immediate) == SysReg::FPSR => {
                vcpu.cpu.set_fpsr(value as u32);
                return None;
            }
            Stub::SysRead => {
                return match host.sys_read(vcpu, SysReg(immediate)) {
                    Some(value) => {
                        self.frame.gpr[0] = value;
                        None
                    }
                    None => raise(vcpu, host, Exception::Undefined(word)),
                };
            }
            Stub::SysWrite => {
                let before = (ctx(vcpu), host.space(vcpu));
                if SysReg(immediate) == SysReg::FPCR {
                    vcpu.cpu.set_fpcr(value as u32);
                } else {
                    match host.sys_write(vcpu, SysReg(immediate), value) {
                        Some(Next::Resume) => {}
                        Some(next) => return Some(after(next, 0)),
                        None => return raise(vcpu, host, Exception::Undefined(word)),
                    }
                }
                // PAN means nothing while the MMU is off, and does once it is on.
                self.frame.eflags &= !Frame::OPEN;
                if (ctx(vcpu), host.space(vcpu)) != before {
                    // The rest of the unit is for what was there before.
                    return Some(Way::To(origin.pc.wrapping_add(4), None));
                }
                self.load(vcpu, origin.map.as_ref());
                return None;
            }
            Stub::Tables => {
                // The host has seen to them as the vCPU left the unit.
                self.load(vcpu, origin.map.as_ref());
                return None;
            }
            Stub::Op(number) => {
                translator.operate(number, &mut vcpu.cpu, word);
                self.load(vcpu, origin.map.as_ref());
                return None;
            }
            Stub::Mem(number) => {
                let reach = translator.reach(vcpu, word);
                let tag = reach.is_some_and(|reach| is_here_for_tag(vcpu, reach));
                let way =
                    by_hand(vcpu, host, translator, number, word).or_else(|| self.met(tag, origin));
                if way.is_none() {
                    self.load(vcpu, origin.map.as_ref());
                }
                return way;
            }
            Stub::Moved => {
                self.is_outdated(origin);
                return Some(Way::To(value, None));
            }
            Stub::Tlbi | Stub::Ic | Stub::Dc | Stub::At => host.maintain(vcpu, word, value),
            Stub::DsbIsh => {
                // No access before it may still be on its way. A host may come here by `syscall` and go back
                // by `sysret`, and neither waits for one.
                fence(SeqCst);
                host.synchronize(vcpu, word)
            }
            Stub::Wfi | Stub::Wfe | Stub::Sev | Stub::Yield => host.wait(vcpu, word),
            Stub::Lookup | Stub::Walk | Stub::Link => {
                return Some(Way::Stop(Stopped::Lost(self.frame.rip)));
            }
        };
        // These may have dropped the unit, and waited for this vCPU to let go of it.
        Some(after(next, origin.pc.wrapping_add(4)))
    }

    /// The ARM CPU's state at the start of the instruction `origin`.
    fn take(&mut self, vcpu: &mut Vcpu, origin: &Origin) {
        self.store(vcpu, origin.map.as_ref(), origin.row.flags);
        vcpu.cpu.pc = origin.pc;
    }

    fn store(&mut self, vcpu: &mut Vcpu, map: Option<&RegisterMap>, flags: FlagsAt) {
        let map = map.unwrap_or(&self.plan.map);
        registers::store(&mut vcpu.cpu, &mut self.frame, map, flags);
    }

    fn load(&mut self, vcpu: &mut Vcpu, map: Option<&RegisterMap>) {
        registers::load(
            &mut self.frame,
            &mut vcpu.cpu,
            map.unwrap_or(&self.plan.map),
        );
    }
}

/// What the vCPU can read, for a translation of the page at `va_page`.
struct Peeks<'a, H> {
    host: &'a mut H,
    vcpu: &'a Vcpu,
    va_page: u64,
}

impl<H: Host> Peek for Peeks<'_, H> {
    fn read(&mut self, at: i64, to: &mut [u8]) -> bool {
        self.host
            .peek(self.vcpu, self.va_page.wrapping_add_signed(at), to)
    }

    fn pointer(&mut self, at: i64) -> Option<i64> {
        let mut pointer = [0; 8];
        let read = self.read(at, &mut pointer);
        let pointer = u64::from_le_bytes(pointer);
        read.then(|| pointer.wrapping_sub(self.va_page).cast_signed())
    }
}

/// What the code to run now depends on.
fn ctx(vcpu: &Vcpu) -> Ctx {
    vcpu.private.ctx.with(vcpu.cpu.float_ctx())
}

/// Where to go after something that ended the stay in a unit.
fn after(next: Next, resume: u64) -> Way {
    match next {
        Next::Resume => Way::To(resume, None),
        Next::Goto(pc) => Way::To(pc, None),
        Next::Leave => Way::Stop(Stopped::Left),
    }
}

/// The same for what lets the unit go on: `None`.
fn onwards(next: Next) -> Option<Way> {
    (next != Next::Resume).then(|| after(next, 0))
}

/// Has the translator do the instruction `word` at `pc`, or a part of it, again and again as long as
/// the host sees to it that a failing access would work. `None`: it is done.
fn by_hand(
    vcpu: &mut Vcpu,
    host: &mut impl Host,
    translator: &mut impl Translate,
    number: u16,
    word: u32,
) -> Option<Way> {
    loop {
        let answer = match translator.access(number, vcpu, word, host) {
            Ok(()) => return None,
            Err(Undone::Fault(Access { va, write })) => host.data_fault(vcpu, word, va, write),
            Err(Undone::Unaligned(access)) => {
                host.exception(vcpu, Exception::Unaligned(access)).into()
            }
            Err(Undone::Unknown) => {
                let resume = vcpu.cpu.pc.wrapping_add(4);
                return Some(after(
                    host.exception(vcpu, Exception::Undefined(word)),
                    resume,
                ));
            }
        };
        if let AfterFault::Next(next) = answer
            && let Some(way) = onwards(next)
        {
            return Some(way);
        }
    }
}

/// A fault of the host's instruction as one of ARM's, whose instruction has this [`Translate::reach`]. An atomic may read before it writes, an instruction
/// that clears a block may have an address inside of it, and the unit may have taken a tag out.
#[must_use]
pub fn as_arm_has_it(Access { va, write }: Access, reach: Option<Reach>) -> Access {
    reach.map_or(Access { va, write }, |reach| {
        let tag = if is_low(reach.va) {
            reach.va & !without_tag(u64::MAX)
        } else {
            0
        };
        Access {
            va: (va | tag).max(reach.va),
            write: write || reach.write,
        }
    })
}

/// Whether an address is of the low half, by the bit below the tag.
fn is_low(va: u64) -> bool {
    va >> 55 & 1 == 0
}

fn without_tag(va: u64) -> u64 {
    va & ((1 << 56) - 1)
}

/// Whether an access starts at an address of the low half with a tag, which a unit could take out.
fn is_tagged(vcpu: &Vcpu, reach: Reach) -> bool {
    vcpu.private.ctx.has(Ctx::TBI) && is_low(reach.va) && without_tag(reach.va) != reach.va
}

/// Whether the unit would have done an access itself, which it leaves to [`Stub::Mem`], had there been no tag.
/// Not so another one than LDTR and STTR: that is done by hand because PAN has a say in it, and always will be.
fn is_here_for_tag(vcpu: &Vcpu, reach: Reach) -> bool {
    reach.user && is_tagged(vcpu, reach) && without_tag(reach.va) < vcpu.private.low_end
}

/// What a fault was for that the CPU told no address of.
fn without_address(vcpu: &mut Vcpu, host: &mut impl Host, word: u32, reach: Reach) -> AfterFault {
    let Reach {
        va, read, write, ..
    } = reach;
    if let Some(end) = not_canonical(reach) {
        // x86 looks at all addresses of an access before the tables. ARM goes by the first that fails,
        // and that may be one before the end of the low half.
        let before = end != va && host.read(vcpu, va, &mut [0]).is_err();
        match host.data_fault(vcpu, word, if before { va } else { end }, write) {
            // It would work, but not for the CPU: the address has a tag.
            AfterFault::Next(Next::Resume) => AfterFault::ByHand,
            answer => answer,
        }
    } else {
        let write = write && !read;
        host.exception(vcpu, Exception::Unaligned(Access { va, write }))
            .into()
    }
}

/// The first of the addresses that x86 has no page for whatever the tables say: bits 63 to 47 differ.
fn not_canonical(reach: Reach) -> Option<u64> {
    const LOW_END: u64 = 1 << 47;
    const HIGH_START: u64 = !(LOW_END - 1);
    if (LOW_END..HIGH_START).contains(&reach.va) {
        return Some(reach.va);
    }
    (reach.va < LOW_END && LOW_END - reach.va < reach.bytes).then_some(LOW_END)
}

fn clear(unit: &mut Unit) {
    unit.code.clear();
    unit.used.clear();
    unit.entries.clear();
    unit.side.clear();
    unit.maps.clear();
    unit.exits.clear();
    unit.relocs.clear();
}
