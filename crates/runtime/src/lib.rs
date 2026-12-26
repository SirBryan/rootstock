//! The loop around translated code (docs/interfaces.md, sections 5 and 6): it finds or makes the unit
//! for an ARM address, enters it, and does what it asks for. The monitor and the test hosts share it.
#![no_std]
extern crate alloc;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod exchange;
mod host;
mod registers;
#[cfg(test)]
mod tests;

use alloc::boxed::Box;

use cache::store::{Digest, Kept};
use cache::{Addresses, Cache, ExitId, Found, Key, Moment, Origin, PlaceError, Table};
use state::{Plan, Ready, Vcpu, host::RETURNS};
use unit::{Ctx, FlagsAt, RegisterMap, SpaceId, Stub, Unit};

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub use exchange::exchange;
pub use host::{
    Access, AfterFault, CodePage, Exception, Fault, Frame, Host, Left, Memory, Next, PAGE_WORDS,
    Peek, Reach, SysReg, Translate, Undone,
};

/// Why a vCPU does not go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// The host said so ([`Next::Leave`]).
    Left,
    /// The code areas do not hold even one unit, or the tables' not one table.
    NoRoom,
    /// The translator made a unit that cannot be placed, or that has no entry where it was asked to.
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
    stale: bool,
    /// The moment of the last `quiet`, and what was current then.
    seen: Option<(Moment, SpaceId)>,
    /// The lookup tables of the current space last used in EL0 and EL1: nearly every system call goes
    /// from one to the other and back.
    tables: [Option<(Ctx, Table)>; 2],
    /// An interruption came at a place where it could not be taken.
    interrupted: bool,
    float_traps: u64,
}

/// How often a unit or a table finds the cache full, though room was just made, before there is none for
/// it. For a unit an eighth of the cache goes each time, so by then everything has gone several times.
/// Fewer would do for a single vCPU; others may fill the room first.
const TRIES: u32 = 32;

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
            stale: true,
            seen: None,
            tables: [None; 2],
            interrupted: false,
            float_traps: 0,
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
        self.stale = true;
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
        let space = host.space(vcpu);
        if self.settle(space) {
            exit = None;
        }
        let ctx = ctx(vcpu);
        let mut tries = 0;
        let (start, table) = loop {
            // Translated code would go there without asking, so the way back from a system call or an
            // exception takes no walk and no copy either. An exit is to be linked, which needs the unit.
            if exit.is_none()
                && let Some(table) = self.table(space, ctx)
                && let Some(start) = self.cache.look_up(table, pc)
            {
                break (start, table);
            }
            let found = match self.code(vcpu, host, translator, &mut exit) {
                Ok(Ok(found)) => found,
                Ok(Err(fault)) => {
                    return after(host.exception(vcpu, Exception::Fetch(fault)), pc);
                }
                Err(stopped) => return Way::Stop(stopped),
            };
            // Asked for again, as making room for the code lets go of it.
            if let Some(table) = self.table(space, ctx) {
                match exit {
                    Some(exit) => drop(self.cache.link(exit, found)),
                    None => drop(self.cache.enter(table, found)),
                }
                break (found.host, table);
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
            (vcpu.private.lookup, vcpu.private.lookup_mask) = (table.at, table.mask);
        } else {
            (vcpu.shown.lookup, vcpu.shown.lookup_mask) = (table.at, table.mask);
        }
        registers::enter(&mut self.frame, &mut vcpu.cpu, self.plan, start);
        if core::mem::take(&mut self.stale) {
            vcpu.private.ready = [Ready::NOT; 2];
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
        self.stale = true;
        self.tables = [None; 2];
        self.cache.quiet(self.number);
        self.seen = Some(now);
        true
    }

    /// The current lookup table.
    fn table(&mut self, space: SpaceId, ctx: Ctx) -> Option<Table> {
        let last = &mut self.tables[usize::from(ctx.has(Ctx::EL1))];
        if let Some((its_ctx, table)) = *last
            && its_ctx == ctx
        {
            return Some(table);
        }
        let table = self.cache.table(space, ctx)?;
        *last = Some((ctx, table));
        Some(table)
    }

    /// Finds the code of `vcpu.cpu.pc`, or has it made. `exit` is forgotten if that took a `quiet`.
    fn code(
        &mut self,
        vcpu: &Vcpu,
        host: &mut impl Host,
        translator: &mut impl Translate,
        exit: &mut Option<ExitId>,
    ) -> Result<Result<Found, Fault>, Stopped> {
        let mut tries = 0;
        loop {
            let since = self.cache.now();
            let page = match host.code_page(vcpu, vcpu.cpu.pc) {
                Ok(page) => page,
                Err(fault) => return Ok(Err(fault)),
            };
            let offset = vcpu.cpu.pc % (page.words as u64 * 4);
            let (va_page, word) = (vcpu.cpu.pc - offset, (offset / 4) as u32);
            let (frame, space) = (page.frame, page.space);
            let key = Key {
                frame,
                va_page,
                ctx: ctx(vcpu),
                space,
            };
            if let Some(found) = self.cache.find(&key, word) {
                return Ok(Ok(found));
            }
            // A change after the walk is one after `since` as well, so `place` refuses what is made of
            // the wrong words.
            if let Err(fault) = host.copy_code(vcpu, &page, &mut self.words) {
                return Ok(Err(fault));
            }
            let words = &self.words[..page.words];
            let digest = match self.kept {
                Some(kept) => self.recall(kept, &key, word, since, words).map(Some),
                None => Ok(None),
            };
            let placed = match digest {
                Ok(digest) => {
                    if digest.is_some()
                        && let Some(found) = self.cache.find(&key, word)
                    {
                        return Ok(Ok(found));
                    }
                    clear(&mut self.unit);
                    let mut peek = |offset: i64, to: &mut [u8]| {
                        host.peek(vcpu, va_page.wrapping_add_signed(offset), to)
                    };
                    if !translator.translate(words, word, key.ctx, &mut peek, &mut self.unit) {
                        return Err(Stopped::NoRoom);
                    }
                    if !self.unit.entries.iter().any(|entry| entry.word == word) {
                        return Err(Stopped::Unit(None));
                    }
                    let placed = self
                        .cache
                        .place(key, since, words, &self.unit, self.addresses);
                    if let (Ok(_), Some(kept), Some(digest)) = (placed, self.kept, digest) {
                        self.cache.set_digest(&key, digest);
                        kept.add(digest, key.ctx, word, &self.unit, words);
                    }
                    placed
                }
                Err(error) => Err(error),
            };
            match placed {
                Ok(_) => {
                    if let Some(found) = self.cache.find(&key, word) {
                        return Ok(Ok(found));
                    }
                    // Another vCPU has dropped it already.
                }
                Err(PlaceError::Overtaken) => {}
                Err(PlaceError::Full) if tries < TRIES => {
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

    /// Places the units the file has for a page, when the page is first met: the one for `word` first,
    /// then as many as there is room for. Returns the page's digest.
    ///
    /// The file's units of a page come all together, which pays as long as most are wanted. A page that
    /// is back after it had to make room still has its digest, and those that are wanted are translated
    /// one by one. Reading them all for each would cost far more, and drive others out in turn.
    fn recall(
        &self,
        kept: &Kept<'_>,
        key: &Key,
        word: u32,
        since: Moment,
        words: &[u32],
    ) -> Result<Digest, PlaceError> {
        if let Some(digest) = self.cache.digest(key) {
            return Ok(digest);
        }
        let digest = kept.digest(words);
        let is_for_word = |unit: &Unit| unit.entries.iter().any(|entry| entry.word == word);
        let mut units = kept.units(&digest, key.ctx, words);
        units.sort_by_key(|unit| !is_for_word(unit));
        for unit in &units {
            // Units overlap, and another vCPU may be placing the same ones.
            let mut entries = unit.entries.iter();
            if entries.all(|entry| self.cache.find(key, entry.word).is_some()) {
                continue;
            }
            match self.cache.place(*key, since, words, unit, self.addresses) {
                // What the file has wrong is translated again.
                Ok(_) | Err(PlaceError::Malformed(_) | PlaceError::OutOfReach) => {}
                Err(PlaceError::Full) if !is_for_word(unit) => break,
                Err(error) => return Err(error),
            }
        }
        self.cache.set_digest(key, digest);
        Ok(digest)
    }

    /// Waits until the memory of what was dropped at `moment` can be used again.
    fn wait_for(&mut self, moment: Moment, vcpu: &Vcpu, host: &mut impl Host) {
        self.settle(host.space(vcpu));
        host.call_others();
        while !self.cache.passed(moment) {
            // Another vCPU may be waiting for this one, for what it dropped a little later. It need not
            // wait until this one is done waiting.
            self.cache.quiet(self.number);
            core::hint::spin_loop();
        }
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
            // SAFETY: `go` made the frame for an entry of a unit just found, and set the table and `rsp`.
            // After that only what a stub or a fault was to change did, and this vCPU has not been quiet.
            let left = unsafe { host.enter(vcpu, &mut self.frame) };
            // Of the level that it is at now: the host may have gone from one to the other.
            let level = usize::from(vcpu.private.ctx.has(Ctx::EL1));
            vcpu.private.ready[level].returns = self.frame.gpr[usize::from(RETURNS)];
            let rip = self.frame.rip;
            let way = match left {
                Left::Stub(Stub::Lookup) => {
                    self.store(vcpu, None, FlagsAt::Saved);
                    Some(Way::To(self.frame.gpr[0], None))
                }
                Left::Stub(Stub::Link) => {
                    self.store(vcpu, None, FlagsAt::Saved);
                    let exit = ExitId(self.frame.gpr[0] as u32);
                    let Some(pc) = self.cache.target(exit) else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    Some(Way::To(pc, Some(exit)))
                }
                Left::Stub(stub) => {
                    // The call is in the instruction's row; what follows it may not be.
                    let Some(origin) = self.cache.origin(rip.wrapping_sub(1)) else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    self.take(vcpu, &origin);
                    self.stub(vcpu, host, translator, stub, &origin)
                }
                Left::Fault(access) => {
                    let Some(origin) = self.cache.origin(rip) else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    self.take(vcpu, &origin);
                    let answer = if let Some(access) = access {
                        let reach = translator.reach(vcpu, origin.instruction);
                        let Access { va, write } = as_arm_has_it(access, reach);
                        host.data_fault(vcpu, va, write)
                    } else {
                        let Some(reach) = translator.reach(vcpu, origin.instruction) else {
                            return Way::Stop(Stopped::Lost(rip));
                        };
                        without_address(vcpu, host, reach)
                    };
                    match answer {
                        AfterFault::Next(Next::Resume) => {
                            // From its start, as LDTR first opens the pages of programs, which no entry
                            // does. Behind a store there is nothing that needs it.
                            if rip - origin.start < origin.row.commit.into() {
                                self.frame.rip = origin.start;
                            }
                            None
                        }
                        AfterFault::Next(next) => onwards(next),
                        AfterFault::ByHand => {
                            by_hand(vcpu, host, translator, 0, origin.instruction)
                                .or_else(|| self.past(vcpu, &origin))
                        }
                    }
                }
                Left::Float => {
                    let Some(origin) = self.cache.origin(rip) else {
                        return Way::Stop(Stopped::Lost(rip));
                    };
                    self.take(vcpu, &origin);
                    self.float_traps += 1;
                    translator.operate(0, &mut vcpu.cpu, origin.instruction);
                    self.past(vcpu, &origin)
                }
                Left::Interrupted => match self.cache.origin(rip) {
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

    /// Goes on in the unit behind the instruction `origin`, which was done here and not by its code.
    fn past(&mut self, vcpu: &mut Vcpu, origin: &Origin) -> Option<Way> {
        let pc = origin.pc.wrapping_add(4);
        // Others were done together with it, and they are still to do.
        let alone = origin.row.len == 1;
        let behind = alone.then(|| self.cache.behind(origin)).flatten();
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
        let word = origin.instruction;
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
                if (ctx(vcpu), host.space(vcpu)) != before {
                    // The rest of the unit is for what was there before.
                    return Some(Way::To(origin.pc.wrapping_add(4), None));
                }
                self.load(vcpu, origin.map.as_ref());
                return None;
            }
            Stub::Op(number) => {
                translator.operate(number, &mut vcpu.cpu, word);
                self.load(vcpu, origin.map.as_ref());
                return None;
            }
            Stub::Mem(number) => {
                let way = by_hand(vcpu, host, translator, number, word);
                if way.is_none() {
                    self.load(vcpu, origin.map.as_ref());
                }
                return way;
            }
            Stub::Tlbi | Stub::Ic | Stub::Dc | Stub::At => host.maintain(vcpu, word, value),
            Stub::DsbIsh | Stub::Isb => host.synchronize(vcpu, word),
            Stub::Wfi | Stub::Wfe | Stub::Sev | Stub::Yield => host.wait(vcpu, word),
            Stub::Lookup | Stub::Link => return Some(Way::Stop(Stopped::Lost(self.frame.rip))),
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
            Err(Undone::Fault(Access { va, write })) => host.data_fault(vcpu, va, write),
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

/// A fault of the host's instruction as one of ARM's. An atomic may read before it writes, and an
/// instruction that clears a block may have an address inside of it.
fn as_arm_has_it(Access { va, write }: Access, reach: Option<Reach>) -> Access {
    reach.map_or(Access { va, write }, |reach| Access {
        va: va.max(reach.va),
        write: write || reach.write,
    })
}

/// What a fault was for that the CPU told no address of.
fn without_address(vcpu: &mut Vcpu, host: &mut impl Host, reach: Reach) -> AfterFault {
    let Reach {
        va, read, write, ..
    } = reach;
    if let Some(end) = not_canonical(reach) {
        // x86 looks at all addresses of an access before the tables. ARM goes by the first that fails,
        // and that may be one before the end of the low half.
        let before = end != va && host.read(vcpu, va, &mut [0]).is_err();
        host.data_fault(vcpu, if before { va } else { end }, write)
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
