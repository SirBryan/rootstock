//! The machine around translated code: what the runtime asks of the monitor, for one vCPU.
//!
//! Memory, through the ARM page tables, is here. What a kernel sees of its CPU is
//! [`system`](crate::system)'s.
use core::cell::Cell;
use core::ops::RangeInclusive;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use a64::{Inst, SysOp};
use cache::store::Kept;
use cache::{Cache, Moment};
use el1::psci::{self, Call};
use el1::{Effect, Place, Trap};
use mmu::{
    Access, Failed, Filled, Half, Key, LastTable, Leaf, Op, Refused, Regime, Registers, Shadow,
    Walker,
};
use runtime::{
    AfterFault, CodePage, Exception, Fault, Frame, Host, Left, Memory, Next, PAGE_WORDS, Runtime,
    Stopped, SysReg, Translate, Undone,
};
use state::{Plan, Private, Ready, Vcpu};
use unit::SpaceId;
use xlate::Translator;

use crate::blocks::Blocks;
use crate::counts::{Target, What};
use crate::guest::Piece;
use crate::lock::{Lock, Once};
use crate::regions::{Member, Regions};
use crate::spaces::{Program, Spaces};
use crate::system::{self, Said, System};
use crate::tables::{self, Here};
use crate::vcpus::{self, El};
use crate::{apic, code, counts, guest, heap, log, patience, percpu, start, store, way, x86};

/// What all vCPUs share.
struct Machine {
    cache: Cache,
    plan: Plan,
    blocks: Blocks,
    spaces: Lock<Spaces>,
    regions: Regions,
    /// The translation file, where the VMM keeps one.
    kept: Kept<'static>,
}

static MACHINE: Once<Machine> = Once::new();

/// The units at hand, and those of earlier starts.
#[cfg(feature = "counts")]
pub(crate) fn kept() -> &'static Kept<'static> {
    &MACHINE.get().kept
}

#[cfg(feature = "counts")]
pub(crate) fn cache_tally() -> cache::Tally {
    cache().tally()
}

/// Entries of a lookup table: 64 KiB for each address space, and for EL1.
const LOOKUP_ENTRIES: u32 = 4096;

/// The walk led to where there is no memory: ARM's code for an external abort.
const NO_MEMORY: Fault = Fault(0b01_0000);
/// An x86 page.
const PAGE: u64 = 4096;

/// How often a vCPU has done `sev`.
static EVENTS: AtomicU32 = AtomicU32::new(0);

/// Makes the shared part. The first vCPU calls it once, on the monitor's own tables.
pub(crate) fn make() {
    // SAFETY: the machine's one cache.
    let Some([user, kernel]) = (unsafe { code::levels() }) else {
        log::crash(format_args!("the code cache's memory is of no use"))
    };
    let cpus = start::boot().cpus as usize;
    tables::make(cpus);
    system::make();
    let plan = Plan::new(percpu::features());
    assert!(plan.map.x[31] == way::SP_HOME, "SP is not in r11");
    // Half of what the page tables have left. The units at hand get no more than the other half.
    let notes = (heap::left() * PAGE / 2) as usize;
    MACHINE.set(Machine {
        cache: Cache::new(user, kernel, cpus, LOOKUP_ENTRIES)
            .taking(notes)
            .waiting_by(patience::pause_for_unknown),
        kept: store::open(&plan),
        plan,
        blocks: Blocks::new(),
        spaces: Lock::new(Spaces::new()),
        regions: Regions::new(),
    });
}

pub(crate) fn cache() -> &'static Cache {
    &MACHINE.get().cache
}

/// A translator for the machine's register plan.
pub(crate) fn translator() -> Translator {
    Translator::new(MACHINE.get().plan.clone())
}

/// Runs ARM code on this vCPU from the state in `vcpu`, until it stops.
pub(crate) fn run(host: &mut Monitor, vcpu: &mut Vcpu, translator: &mut impl Translate) -> Stopped {
    let (number, machine) = (host.here.number, MACHINE.get());
    host.shadow.wake(&host.here);
    percpu::me().way.take_short(!host.is_alone());
    let mut runtime = Runtime::new(&machine.cache, code::get(), &machine.plan, number);
    if !host.is_alone() {
        runtime = runtime.keeping(&machine.kept);
    }
    #[cfg(feature = "counts")]
    let translator = &mut counts::Timed(translator);
    let stopped = runtime.run(vcpu, host, translator);
    host.shadow.sleep(&host.here);
    stopped
}

/// The ARM system from its first instruction, on the first vCPU. The others wait to be switched on.
pub(crate) fn boot(number: u32) -> ! {
    let (pc, x0) = if number == 0 {
        make();
        (start::boot().arm_entry, start::boot().arm_x0)
    } else {
        // Nothing is made yet, so this is not `Monitor::sleep`.
        loop {
            if let Some(orders) = system::power()[number as usize].orders() {
                break orders;
            }
            if system::parks() {
                park(number, None);
            }
            patience::sleep();
        }
    };
    // SAFETY: this vCPU's own, and the only reference to it.
    let vcpu = unsafe { &mut *vcpus::vcpu(number, El::El1) };
    let mut host = Monitor::new();
    host.system.start(vcpu, pc, x0);
    let stopped = run(&mut host, vcpu, &mut translator());
    log::crash(format_args!("the ARM system stopped: {stopped:x?}"))
}

/// Shows the VMM this vCPU's registers, none if it is switched off, and stops until it has seen them.
/// Nobody waits for this vCPU meanwhile: the caller has let go of the page tables and the code cache.
fn park(number: u32, vcpu: Option<&Vcpu>) {
    // SAFETY: this vCPU's own, before the call.
    unsafe { vcpus::show(number, vcpu) };
    x86::call_vmm(abi::Call::Parked);
}

/// One vCPU's side of [`Host`].
pub(crate) struct Monitor {
    here: Here,
    shadow: Shadow,
    /// How ARM addresses are translated now.
    regime: Regime,
    /// The space it is in, as far as code goes, and what for. EL1 may use other tables meanwhile: see `space`.
    own: Option<(Program, SpaceId)>,
    /// EL1 has met code that belongs to `own`.
    own_kernel: bool,
    /// Which code of other programs its programs run.
    member: Member,
    /// The last drop of this vCPU from the code cache that no `dsb` has waited for.
    queued: Option<Moment>,
    /// The last access that the ARM system was told it may not do, until that comes again.
    aborted: Option<Aborted>,
    system: System,
    /// How many of [`EVENTS`] this vCPU knows of. Another number: its event register is set.
    events: u32,
    /// There is no ARM kernel: an exception ends [`run`], and any interrupt ends a `wfi`.
    #[cfg(feature = "selftest")]
    pub(crate) alone: bool,
}

/// An access that raised a data abort.
#[derive(Clone, Copy)]
struct Aborted {
    pc: u64,
    va: u64,
    access: Access,
    user: bool,
}

/// The registers that say how addresses are translated, as an ARM CPU starts: the MMU is off.
pub(crate) fn reset() -> Registers {
    Registers {
        pa_bits: start::boot().pa_bits,
        ..Registers::default()
    }
}

/// The address space that a regime's tables are for.
fn key(regime: &Regime) -> Key {
    Key {
        asid: regime.asid,
        table: if regime.on {
            regime.low.map_or(0, |half| half.table)
        } else {
            u64::MAX
        },
    }
}

/// What must not change under the mappings that a vCPU keeps. For a table's address, ARM asks for a new
/// ASID or a TLBI.
fn common(regime: &Regime) -> Regime {
    let of = |half: Option<Half>| half.map(|half| Half { table: 0, ..half });
    Regime {
        asid: 0,
        low: of(regime.low),
        high: of(regime.high),
        ..*regime
    }
}

impl Monitor {
    /// This vCPU's, with the ARM MMU off. There is one for each vCPU, for good, as its page tables
    /// are.
    pub(crate) fn new() -> Monitor {
        let number = percpu::me().number;
        let regime = Regime::new(&reset()).unwrap_or_else(refused);
        let mut monitor = Monitor {
            here: Here {
                number: number as usize,
                lets_go: false,
            },
            shadow: tables::shadow(number as usize),
            regime,
            own: None,
            own_kernel: false,
            member: Member::new(number as usize),
            queued: None,
            aborted: None,
            system: System::new(number as usize),
            events: EVENTS.load(Relaxed),
            #[cfg(feature = "selftest")]
            alone: false,
        };
        monitor.enter_space();
        monitor.shadow.sleep(&monitor.here);
        monitor
    }

    /// The registers that say how addresses are translated have changed.
    pub(crate) fn translate(&mut self, registers: &Registers) {
        let regime = Regime::new(registers).unwrap_or_else(refused);
        let before = core::mem::replace(&mut self.regime, regime);
        if common(&before) != common(&regime) {
            self.shadow.drop_all(&self.here);
        }
        self.enter_space();
    }

    /// The same between two [`run`]s, when nobody is to wait for this vCPU.
    #[cfg(feature = "selftest")]
    pub(crate) fn translate_at_rest(&mut self, registers: &Registers) {
        self.translate(registers);
        self.shadow.sleep(&self.here);
    }

    fn enter_space(&mut self) {
        if let Err(failed) = self
            .shadow
            .enter(&self.here, &self.regime, key(&self.regime))
        {
            log::crash(format_args!("no page tables: {failed:?}"));
        }
    }

    /// Whether an access of the instruction at `pc` has EL0's rights: as a program's, or as one
    /// of EL1's such as LDTR.
    fn as_user(&mut self, vcpu: &Vcpu) -> bool {
        if El::of(vcpu.private.ctx) == El::El0 {
            return true;
        }
        let access = self.instruction(vcpu).and_then(|inst| inst.access());
        access.is_some_and(|access| access.user)
    }

    /// What the vCPU is at. `None`: it has gone meanwhile.
    fn instruction(&mut self, vcpu: &Vcpu) -> Option<Inst> {
        let user = El::of(vcpu.private.ctx) == El::El0;
        let regime = &self.regime;
        let word = self.shadow.by_hand(&self.here, |here| {
            let leaf = walk(here, regime, vcpu, vcpu.cpu.pc, Access::Fetch, user).ok()?;
            word(leaf.at(vcpu.cpu.pc))
        });
        word.map(a64::decode)
    }

    const fn is_alone(&self) -> bool {
        #[cfg(feature = "selftest")]
        return self.alone;
        #[cfg(not(feature = "selftest"))]
        return false;
    }

    /// The instruction at `pc` ends in an exception.
    fn raise(&self, vcpu: &mut Vcpu, trap: Trap) -> Next {
        if self.is_alone() {
            if !matches!(trap, Trap::Svc(_)) {
                log::log!("{trap:x?} at {:#x}", vcpu.cpu.pc);
            }
            return Next::Leave;
        }
        if let Trap::Fetch(_) = trap {
            system::tell_of_vector(vcpu);
        }
        Next::Goto(el1::raise(vcpu, trap))
    }

    /// The ARM system goes on at `pc`. If that is where an access was refused, it has most likely mapped
    /// the page meanwhile: this maps it here too, which spares the access a second fault.
    fn try_again(&mut self, vcpu: &Vcpu, pc: u64) {
        let Some(aborted) = self.aborted.take_if(|aborted| aborted.pc == pc) else {
            return;
        };
        let Aborted {
            va, access, user, ..
        } = aborted;
        let pan = pan(&self.regime, vcpu);
        let filled = self
            .shadow
            .fill(&self.here, &self.regime, va, access, user, pan);
        // If nothing can be mapped, the access finds out itself.
        let (Ok(_) | Err(_)) = filled;
    }

    /// The same for an operation that no table of ours has.
    fn unknown(&self, vcpu: &mut Vcpu, word: u32) -> Next {
        let (el, pc) = (El::of(vcpu.private.ctx), vcpu.cpu.pc);
        let inst = a64::decode(word);
        system::once(
            Said::Word(word),
            format_args!("{inst:?} is not known, in {el:?} at {pc:#x}"),
        );
        self.raise(vcpu, Trap::Undefined(word))
    }

    /// Stops for the VMM, if it asks for that.
    fn park_if_asked(&mut self, vcpu: &Vcpu) {
        if system::parks() {
            self.shadow.sleep(&self.here);
            cache().away(self.here.number);
            park(self.here.number as u32, Some(vcpu));
            cache().quiet(self.here.number);
            self.shadow.wake(&self.here);
        }
    }

    /// After another vCPU's request: if that waits and does not run, this one lets it. It uses nothing that was dropped
    /// meanwhile, so to be away is the answer.
    fn make_way(&mut self) {
        if patience::is_waited_for() {
            self.shadow.sleep(&self.here);
            cache().away(self.here.number);
            patience::nap_until_waiters_run();
            cache().quiet(self.here.number);
            self.shadow.wake(&self.here);
        }
    }

    /// Sleeps until `found` has something: it is asked now, and after every interrupt.
    fn sleep<T>(&mut self, vcpu: &mut Vcpu, found: impl Fn(&System, &mut Vcpu) -> Option<T>) -> T {
        // Whoever drops something need not wait for a sleeper.
        self.shadow.sleep(&self.here);
        cache().away(self.here.number);
        let found = loop {
            self.system.attend(vcpu);
            if let Some(found) = found(&self.system, vcpu) {
                break found;
            }
            if system::parks() {
                let number = self.here.number;
                park(
                    number as u32,
                    system::power()[number].is_on().then_some(vcpu),
                );
            }
            if !percpu::me().way.take_noted() {
                counts::part(What::Asleep, patience::sleep);
            }
        };
        cache().quiet(self.here.number);
        self.shadow.wake(&self.here);
        found
    }

    /// `wfe`: waits for a `sev`, or for a store to where the vCPU's last load-exclusive was, which is how
    /// kernels wait for a lock. ARM lets it end at any time, so it does after a microsecond: only then does
    /// an interrupt come through. Then it is also time to let another vCPU run that has no CPU, as the lock may be
    /// that one's.
    fn wait_for_event(&mut self, vcpu: &Vcpu) {
        let (address, first) = (vcpu.cpu.excl_addr, vcpu.cpu.excl_val[0] as u8);
        let mut watched = None;
        if address != state::Cpu::RESET.excl_addr {
            // How many bytes it read is not known. A lock's lowest one changes with every owner.
            let _ = self.parts(vcpu, address, 1, Access::Read, |piece, _, _| {
                if let Piece::Ram(at) = piece {
                    watched = Some(Piece::Ram(at));
                }
            });
        }
        // A microsecond.
        let until = x86::rdtsc() + start::boot().tsc_hz / 1_000_000;
        loop {
            let events = EVENTS.load(Relaxed);
            if events != self.events {
                self.events = events;
                return;
            }
            if watched.is_some_and(|piece| piece.load(1) as u8 != first) {
                return;
            }
            if x86::rdtsc() >= until {
                return patience::nap_for_unknown();
            }
            core::hint::spin_loop();
        }
    }

    fn sleep_until_interrupted(&mut self, vcpu: &mut Vcpu) {
        if self.is_alone() {
            let before = percpu::taken_all();
            self.sleep(vcpu, |_, _| (percpu::taken_all() != before).then_some(()));
        } else {
            self.sleep(vcpu, |system, vcpu| system.wakes(vcpu).then_some(()));
        }
    }

    /// Sees to the code that programs share, when mappings of these addresses are dropped, `all` vCPUs' or this
    /// one's.
    fn unshare(&mut self, vcpu: &mut Vcpu, va: &RangeInclusive<u64>, all: bool) {
        if !all {
            self.member.dropped(va);
            vcpu.private.ready[0] = Ready::NOT;
            return;
        }
        let dropped = Cell::new(None);
        self.shadow.by_hand(&self.here, |here| {
            let drop = |region, va| dropped.set(Some(drop_shared(region, va)));
            MACHINE.get().regions.look(va, here, &drop);
        });
        if let Some(moment) = dropped.get() {
            self.queue(moment);
        }
    }

    /// Drops mappings, `all` vCPUs' or this one's, and the code that was reached by them.
    fn unmap(&mut self, vcpu: &mut Vcpu, op: Op, all: bool) {
        counts::part(What::Unmap, || {
            if all {
                self.shadow.invalidate(&self.here, op);
            } else {
                self.shadow.invalidate_here(&self.here, &self.regime, op);
            }
        });
        let (cache, machine) = (cache(), MACHINE.get());
        // Of `asid`, or of all.
        let leave = |asid, drop: &dyn Fn() -> Moment| {
            let ticket = machine.spaces.lock().leave(asid);
            // Before the numbers are given to other tables.
            machine.regions.renewed(asid);
            let moment = drop();
            machine.spaces.lock().left(asid, ticket);
            moment
        };
        // Translated code is every vCPU's, so it goes for all. An ASID's goes in all of its spaces: the kernel
        // says nothing of tables.
        let dropped = counts::part(What::Uncache, || match op {
            Op::All => {
                self.unshare(vcpu, &(0..=u64::MAX), all);
                leave(None, &|| cache.drop_mapping(None, 0..=u64::MAX))
            }
            Op::Space(asid) => leave(Some(asid), &|| cache.drop_spaces(SpaceId::all_of(asid))),
            Op::Range { asid, va, len } => {
                let last = va.saturating_add(len - 1);
                let (first, last) = machine.blocks.around(va, last);
                if is_low(first) {
                    self.unshare(vcpu, &(first..=last), all);
                }
                cache.drop_mapping(asid.map(SpaceId::all_of), first..=last)
            }
        });
        self.queue(dropped);
    }

    /// The vCPU's registers that say how addresses are translated have changed.
    fn follow(&mut self, vcpu: &mut Vcpu) {
        let before = self.regime;
        self.translate(&system::paging(vcpu));
        vcpu.private.recalled = Private::NO_PAGE;
        // Whatever says where EL0's code is.
        let low = |regime: &Regime| Regime {
            high: None,
            ..*regime
        };
        if low(&before) != low(&self.regime) {
            MACHINE.get().regions.leave(&mut self.member);
            // EL0's return stack and lookup table are another program's now, and an ERET may go on with them
            // without asking for the space. This has it ask.
            vcpu.private.ready[El::El0 as usize] = Ready::NOT;
        }
    }

    /// What the tables and the ASID of now are for.
    fn program(&self) -> Program {
        let Key { asid, table } = key(&self.regime);
        (asid, table)
    }

    /// Goes to the space of the tables that are used now, if it is not there.
    fn enter_own(&mut self) -> SpaceId {
        let to = self.program();
        if let Some((program, own)) = self.own
            && program == to
        {
            return own;
        }
        let spaces = &MACHINE.get().spaces;
        let from = self.own.map(|(program, _)| program);
        let own = loop {
            let mut spaces_now = spaces.lock();
            if let Some(own) = spaces_now.go(from, to) {
                break own;
            }
            let oldest = spaces_now.oldest(to.0);
            drop(spaces_now);
            let Some((space, ticket)) = oldest else {
                log::crash(format_args!("a vCPU is in every address space"));
            };
            // No vCPU is in it, so nobody is to let go of anything before the number is given again.
            let _: Moment = cache().drop_spaces(space.in_any());
            MACHINE.get().regions.renewed(None);
            spaces.lock().left(None, ticket);
        };
        (self.own, self.own_kernel) = (Some((to, own)), false);
        own
    }

    /// Calls `each` with every aligned piece of `len` bytes from `va` on: where it is, how far that is from `va`, and its length of 1, 2, 4 or 8 bytes. An access of such a size to a multiple
    /// of it is one piece, and so done at once. The error is the first address that the access cannot
    /// reach; then nothing was called.
    fn pieces(
        &mut self,
        vcpu: &Vcpu,
        va: u64,
        len: usize,
        access: Access,
        mut each: impl FnMut(Piece, usize, usize),
    ) -> Result<(), u64> {
        self.parts(vcpu, va, len, access, |start, from, to| {
            let mut done = from;
            while done < to {
                let piece = start.on(done - from);
                let size = piece.reach(to - done);
                each(piece, done, size);
                done += size;
            }
        })
    }

    /// Calls `each` for the part of `len` bytes from `va` on that is on one x86 page, and for the one on
    /// the next: where it starts, and how far from `va` that is and its end. The error as above.
    fn parts(
        &mut self,
        vcpu: &Vcpu,
        va: u64,
        len: usize,
        access: Access,
        mut each: impl FnMut(Piece, usize, usize),
    ) -> Result<(), u64> {
        assert!(len as u64 <= PAGE, "{len} bytes in one access");
        let first = len.min((PAGE - va % PAGE) as usize);
        let user = self.as_user(vcpu);
        if self.regime.untag(va, false) != va {
            system::count_tagged(vcpu.cpu.pc);
        }
        // Bit 55 says which half it is, as the ones above may be a tag.
        if user && El::of(vcpu.private.ctx) == El::El1 && va >> 55 & 1 == 0 {
            // From the next one on, units do it.
            self.shadow.close(&self.here);
        }
        let regime = &self.regime;
        self.shadow.by_hand(&self.here, |here| {
            let find = |va: u64| {
                let at = regime.untag(va, false);
                let leaf = walk(here, regime, vcpu, at, access, user);
                leaf.map(|leaf| Piece::at(leaf.at(at))).map_err(|_| va)
            };
            let parts = [(0, first), (first, len)];
            let mut found = [None; 2];
            for (found, (from, to)) in found.iter_mut().zip(parts) {
                if from < to {
                    *found = Some(find(va.wrapping_add(from as u64))?);
                }
            }
            for (start, (from, to)) in found.into_iter().flatten().zip(parts) {
                each(start, from, to);
            }
            Ok(())
        })
    }

    fn queue(&mut self, moment: Moment) {
        self.queued = self.queued.max(Some(moment));
    }

    /// Waits until every vCPU has let go of what was dropped at `moment`. This one is out of
    /// translated code. It goes on answering, so two that wait for each other both get on.
    fn finish(&mut self, moment: Moment) {
        let (cache, number) = (cache(), self.here.number);
        cache.quiet(number);
        if cache.passed(moment) {
            return;
        }
        self.call_others();
        while !cache.passed(moment) {
            patience::pause_for(|cpu| cache.is_behind(cpu as usize, moment));
            cache.quiet(number);
            self.shadow.answer(&self.here);
        }
    }

    /// The machine is about to stop; until it does, this vCPU must do nothing more.
    fn end(&mut self, call: abi::Call) -> ! {
        self.shadow.sleep(&self.here);
        cache().away(self.here.number);
        store::finish(&MACHINE.get().kept);
        x86::call_vmm(call);
        x86::halt()
    }

    /// Goes on at `pc` as a vCPU that was just switched on.
    fn start(&mut self, vcpu: &mut Vcpu, pc: u64, x0: u64) -> Next {
        self.system.start(vcpu, pc, x0);
        self.follow(vcpu);
        Next::Goto(pc)
    }

    /// Maintenance of a TLB or a cache, and `AT`. What it leaves for a DSB is in `queued` and `shadow`.
    fn maintenance(&mut self, vcpu: &mut Vcpu, word: u32, value: u64) -> Next {
        /// `IC`, `DC` and `AT`.
        const IC: u16 = 7;
        const TLBI: u16 = 8;
        const TLBI_NXS: u16 = 9;
        if !el1::allows(vcpu, word) {
            return self.raise(vcpu, Trap::Undefined(word));
        }
        let op = SysOp((word >> 5) as u16 & 0x3fff);
        counts::about(What::Maintain(op.0));
        if let Some((access, user, pan)) = el1::at(vcpu, op) {
            let regime = &self.regime;
            let at = regime.untag(value, false);
            let found = self.shadow.by_hand(&self.here, |here| {
                let leaf = mmu::walk(here, regime, at, user)?;
                // Without the MMU nothing is EL0's.
                leaf.check(access, user, pan && regime.on).map(|()| leaf)
            });
            el1::set_par(vcpu, at, found);
            return Next::Resume;
        }
        match (op.op1(), op.crn(), op.crm(), op.op2()) {
            // IC IVAU
            (3, IC, 5, 1) => {
                let pa = match self.maintained(vcpu, value) {
                    Ok(pa) => pa,
                    Err(next) => return next,
                };
                // Pages of either size may have been copied from there.
                let [small, large] = [PAGE, cache::PAGE].map(|size| pa & !(size - 1));
                self.queue(cache().drop_frame(large));
                if small != large {
                    self.queue(cache().drop_frame(small));
                }
                if El::of(vcpu.private.ctx) == El::El1 {
                    vcpu.private.recalled = value & !(PAGE - 1);
                }
            }
            // IC IALLUIS, IC IALLU
            (0, IC, 1 | 5, 0) => self.queue(cache().drop_changed(|key, first, words| {
                let from = key.frame + u64::from(first) * 4;
                (from..).step_by(4).zip(words).all(|(at, to)| {
                    let word = self::word(at);
                    *to = word.unwrap_or_default();
                    word.is_some()
                })
            })),
            // DC by address, and by set and way: data and instructions are coherent, as they are on the
            // host.
            (0, IC, 6, 1) | (3, IC, 10..=14, 1) => {
                if let Err(next) = self.maintained(vcpu, value) {
                    return next;
                }
            }
            (0, IC, 6 | 10 | 14, 2) => {}
            (0, TLBI | TLBI_NXS, crm, op2) => {
                let Some((op, all)) = mmu::tlbi(crm, op2, value, &self.regime) else {
                    return self.unknown(vcpu, word);
                };
                self.unmap(vcpu, op, all);
            }
            _ => return self.unknown(vcpu, word),
        }
        Next::Resume
    }

    fn hvc(&mut self, vcpu: &mut Vcpu, immediate: u16) -> Next {
        let power = system::power();
        match psci::hvc(vcpu, immediate, power) {
            Call::Done => {}
            Call::Goto(pc) => return Next::Goto(pc),
            Call::Wake(cpu) => system::wake(cpu),
            Call::Suspend => self.sleep_until_interrupted(vcpu),
            Call::Off => {
                let own = &power[self.here.number];
                own.set_off();
                let (pc, x0) = self.sleep(vcpu, |_, _| own.orders());
                return self.start(vcpu, pc, x0);
            }
            Call::SystemSuspend { entry, context } => {
                self.sleep_until_interrupted(vcpu);
                return self.start(vcpu, entry, context);
            }
            Call::Unknown(function) => system::once(
                Said::Call(function),
                format_args!("hvc with function {function:#x}, which there is none of"),
            ),
            Call::SystemOff => {
                counts::tell();
                self.end(abi::Call::Off)
            }
            Call::SystemReset => self.end(abi::Call::Reset),
        }
        Next::Resume
    }

    /// Where the memory at `va` is, for the maintenance of a cache, which needs the right to read it. PAN has no
    /// say in that.
    fn maintained(&mut self, vcpu: &mut Vcpu, va: u64) -> Result<u64, Next> {
        let user = El::of(vcpu.private.ctx) == El::El0;
        let regime = &self.regime;
        let found = self.shadow.by_hand(&self.here, |here| {
            let at = regime.untag(va, false);
            let leaf = mmu::walk(here, regime, at, user)?;
            leaf.check(Access::Read, user, false)?;
            Ok(leaf.at(at))
        });
        found.map_err(|fault| self.raise(vcpu, Trap::Maintenance { va, fault }))
    }
}

impl Monitor {
    /// Whether there is an instruction at `pc`, or else the fault's status.
    fn fetchable(&mut self, vcpu: &Vcpu, pc: u64) -> Result<(), u8> {
        let user = El::of(vcpu.private.ctx) == El::El0;
        let regime = &self.regime;
        let at = regime.untag(pc, true);
        self.shadow.by_hand(&self.here, |here| {
            let leaf = walk(here, regime, vcpu, at, Access::Fetch, user);
            let leaf = leaf.map_err(mmu::Fault::status)?;
            word(leaf.at(at)).map(drop).ok_or(NO_MEMORY.0 as u8)
        })
    }
}

/// Drops the code of a region at some addresses.
fn drop_shared(region: u8, va: RangeInclusive<u64>) -> Moment {
    let region = SpaceId::region(region);
    cache().drop_mapping(Some(region..=region), va)
}

/// The same, where only this vCPU is not to use it any more. It lets go before it goes on.
fn drop_here(region: u8, va: RangeInclusive<u64>) {
    let _: Moment = drop_shared(region, va);
}

impl Host for Monitor {
    unsafe fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left {
        patience::done();
        let open = !pan(&self.regime, vcpu);
        vcpu.private.low_end = self.shadow.low_end();
        counts::enter();
        // SAFETY: the caller's word, and `run` was given this vCPU's own state.
        let left = unsafe { way::enter(vcpu, frame, open) };
        counts::left(El::of(vcpu.private.ctx) == El::El1, &left);
        left
    }

    fn empty_returns(&self, el1: bool) -> u64 {
        vcpus::empty(self.here.number as u32, if el1 { El::El1 } else { El::El0 })
    }

    /// While EL1 runs nothing but what all spaces share, the last space is as good as its own. Kernels go
    /// through others: at a switch between programs, they load the new ASID and the new tables one after the other,
    /// with empty tables in between.
    fn space(&mut self, vcpu: &Vcpu) -> SpaceId {
        if !self.regime.on {
            return SpaceId::FLAT;
        }
        let el1 = El::of(vcpu.private.ctx) == El::El1;
        let own = match self.own {
            Some((_, own)) if el1 && !self.own_kernel => own,
            _ => self.enter_own(),
        };
        if !el1 {
            let (regime, member) = (&self.regime, &mut self.member);
            self.shadow.by_hand(&self.here, |here| {
                let regions = &MACHINE.get().regions;
                counts::part(What::Compare, || {
                    regions.enter(member, own, regime, here, &drop_here);
                });
            });
        }
        own.within(self.member.region())
    }

    fn code_page(&mut self, vcpu: &Vcpu, va: u64) -> Result<CodePage, Fault> {
        /// Stands for the space that the vCPU is in.
        const OWN: SpaceId = SpaceId::own(0, 0);
        /// What the code cache itself sees as one page.
        const KNOWN: u32 = cache::PAGE.ilog2();
        let el0 = El::of(vcpu.private.ctx) == El::El0;
        let regime = &self.regime;
        let at = regime.untag(va, true);
        let (shadow, here, member) = (&mut self.shadow, &self.here, &self.member);
        let low = el0 && regime.on && is_low(at);
        let machine = MACHINE.get();
        let find = |here: &Here| {
            let walk = || loop {
                let (leaf, place) = Walker::new(here, regime)
                    .walk_in_last(at, el0)
                    .and_then(|found| {
                        check(&found.0, regime, vcpu, Access::Fetch, el0).map(|()| found)
                    })
                    .map_err(|fault| Fault(fault.status().into()))?;
                if leaf.bits <= KNOWN || machine.blocks.note(at, leaf.bits) {
                    return Ok::<(Leaf, Option<(LastTable, u64)>), Fault>((leaf, place));
                }
            };
            let (leaf, shared) = if low {
                machine.regions.find(member, at, here, walk, &drop_here)?
            } else {
                (walk()?.0, false)
            };
            // With the MMU off, a walk speaks of 4 KiB only because nothing says more.
            let words = if leaf.bits < KNOWN && regime.on {
                PAGE_WORDS / 4
            } else {
                PAGE_WORDS
            };
            let frame = leaf.at(at) & !(words as u64 * 4 - 1);
            Ok(CodePage {
                words,
                frame,
                space: if !regime.on {
                    SpaceId::FLAT
                } else if shared {
                    SpaceId::region(member.region())
                } else if leaf.allows.global && !is_low(at) {
                    SpaceId::GLOBAL
                } else {
                    OWN
                },
            })
        };
        let mut page = counts::part(What::CodePage, || shadow.by_hand(here, find))?;
        if page.space == OWN {
            page.space = self.enter_own().within(self.member.region());
            self.own_kernel |= !el0;
        }
        Ok(page)
    }

    fn copy_code(
        &mut self,
        _: &Vcpu,
        page: &CodePage,
        to: &mut [u32; PAGE_WORDS],
    ) -> Result<(), Fault> {
        counts::part(What::CopyCode, || {
            let to = &mut to[..page.words];
            let ends = [page.frame, page.frame + size_of_val(to) as u64 - 4].map(guest::ram);
            let [Some(from), Some(_)] = ends else {
                return Err(NO_MEMORY);
            };
            // SAFETY: the RAM is mapped for good, `to` is as long, and a page and words are aligned. Others may
            // write there meanwhile, and ARM lets a CPU run some instructions as they were or as they
            // become, never as a mixture: so whole words.
            unsafe { x86::copy_words(from.cast(), to.as_mut_ptr(), to.len()) };
            Ok(())
        })
    }

    fn peek(&mut self, vcpu: &Vcpu, va: u64, to: &mut [u8]) -> bool {
        let el0 = El::of(vcpu.private.ctx) == El::El0;
        let regime = &self.regime;
        self.shadow.by_hand(&self.here, |here| {
            let mut done = 0;
            while done < to.len() {
                let at = regime.untag(va.wrapping_add(done as u64), false);
                let Ok(leaf) = walk(here, regime, vcpu, at, Access::Read, el0) else {
                    return false;
                };
                let len = (to.len() - done).min((PAGE - at % PAGE) as usize);
                for (at, to) in (leaf.at(at)..).zip(&mut to[done..][..len]) {
                    let Some(word) = word(at & !3) else {
                        return false;
                    };
                    *to = word.to_le_bytes()[at as usize % 4];
                }
                done += len;
            }
            true
        })
    }

    fn target(&self, _: &Vcpu, pc: u64) -> u64 {
        self.regime.untag(pc, true)
    }

    fn exception(&mut self, vcpu: &mut Vcpu, exception: Exception) -> Next {
        let trap = match exception {
            Exception::Hvc(immediate) => {
                counts::about(What::Hvc);
                return self.hvc(vcpu, immediate);
            }
            Exception::Undefined(word) if counts::asked(word) => return Next::Resume,
            Exception::Eret => {
                counts::about(What::Eret);
                let to = el1::eret(vcpu, |vcpu, pc| self.fetchable(vcpu, pc));
                self.try_again(vcpu, to);
                return self.system.go_on(vcpu, to, Next::Goto(to));
            }
            Exception::Svc(immediate) => {
                counts::about(What::Svc);
                Trap::Svc(immediate)
            }
            Exception::Brk(immediate) => Trap::Brk(immediate),
            Exception::Undefined(word) => Trap::Undefined(word),
            Exception::FloatTrapped => Trap::FloatTrapped,
            Exception::Fetch(fault) => Trap::Fetch(fault.0 as u8),
            Exception::Misaligned => Trap::MisalignedPc,
            Exception::Unaligned(runtime::Access { va, write }) => Trap::Unaligned { va, write },
        };
        self.raise(vcpu, trap)
    }

    fn data_fault(&mut self, vcpu: &mut Vcpu, va: u64, write: bool) -> AfterFault {
        let at = self.regime.untag(va, false);
        let access = if write { Access::Write } else { Access::Read };
        let user = self.as_user(vcpu);
        let pan = pan(&self.regime, vcpu);
        let filled = self
            .shadow
            .fill(&self.here, &self.regime, at, access, user, pan);
        match filled {
            // Also for an address with a tag, which a unit may have taken out. If it has not, the runtime
            // does the access by hand.
            Ok(Filled::Mapped) => Next::Resume.into(),
            Ok(Filled::ByHand(leaf)) => {
                counts::about(What::ByHand(Target::new(leaf.at(at), leaf.allows.memory)));
                AfterFault::ByHand
            }
            Err(Failed::Arm(fault)) => {
                let done = self.instruction(vcpu).and_then(|inst| inst.access());
                if done.is_some_and(|access| access.bytes == 0) {
                    // A DC, which asks for less than a load and has a syndrome of its own.
                    return match self.maintained(vcpu, va) {
                        Ok(_) => AfterFault::ByHand,
                        Err(next) => next.into(),
                    };
                }
                // An atomic that could not even read fails as a load.
                let (write, fault) = match done {
                    Some(access) if write && access.load => {
                        let regime = &self.regime;
                        let read = self.shadow.by_hand(&self.here, |here| {
                            walk(here, regime, vcpu, at, Access::Read, user)
                        });
                        read.map_or_else(|fault| (false, fault), |_| (true, fault))
                    }
                    _ => (write, fault),
                };
                counts::about(What::DataAbort);
                if at == va {
                    let pc = vcpu.cpu.pc;
                    self.aborted = Some(Aborted {
                        pc,
                        va,
                        access,
                        user,
                    });
                    percpu::me().way.leave_for(pc);
                }
                self.raise(vcpu, Trap::Data { va, write, fault }).into()
            }
            Err(failed) => log::crash(format_args!(
                "no page for an access to {va:#x} at {:#x}: {failed:?}",
                vcpu.cpu.pc
            )),
        }
    }

    fn sys_read(&mut self, vcpu: &mut Vcpu, register: SysReg) -> Option<u64> {
        counts::about(What::Read(register.0));
        self.system.read(vcpu, a64::SysReg(register.0))
    }

    fn sys_write(&mut self, vcpu: &mut Vcpu, register: SysReg, value: u64) -> Option<Next> {
        counts::about(What::Write(register.0));
        let behind = vcpu.cpu.pc.wrapping_add(4);
        let next = match self.system.write(vcpu, a64::SysReg(register.0), value)? {
            Effect::Reenter => Next::Goto(behind),
            Effect::Paging => {
                self.follow(vcpu);
                Next::Goto(behind)
            }
            _ => Next::Resume,
        };
        Some(self.system.go_on(vcpu, behind, next))
    }

    fn maintain(&mut self, vcpu: &mut Vcpu, word: u32, value: u64) -> Next {
        let next = self.maintenance(vcpu, word, value);
        let unfinished = self.queued.is_some() || self.shadow.unfinished();
        vcpu.private.unfinished = unfinished.into();
        next
    }

    fn synchronize(&mut self, vcpu: &mut Vcpu, _: u32) -> Next {
        counts::about(What::Dsb);
        // Whoever this waits for may itself wait for this vCPU to let go of translated code.
        let here = Here {
            lets_go: true,
            ..self.here
        };
        self.shadow.finish(&here);
        if let Some(moment) = self.queued.take() {
            self.finish(moment);
        }
        vcpu.private.unfinished = 0;
        vcpu.private.recalled = Private::NO_PAGE;
        Next::Resume
    }

    fn wait(&mut self, vcpu: &mut Vcpu, word: u32) -> Next {
        if !el1::allows(vcpu, word) {
            return self.raise(vcpu, Trap::Undefined(word));
        }
        // The hint's number: CRm:op2.
        const YIELD: u32 = 1;
        const WFE: u32 = 2;
        const WFI: u32 = 3;
        const SEV: u32 = 4;
        const SEVL: u32 = 5;
        match word >> 5 & 0x7f {
            WFI => {
                counts::about(What::Wfi);
                let behind = vcpu.cpu.pc.wrapping_add(4);
                self.sleep_until_interrupted(vcpu);
                return self.system.go_on(vcpu, behind, Next::Resume);
            }
            WFE => {
                counts::about(What::Pause);
                self.wait_for_event(vcpu);
            }
            SEV => {
                EVENTS.fetch_add(1, Relaxed);
            }
            SEVL => self.events = EVENTS.load(Relaxed).wrapping_sub(1),
            YIELD => {
                counts::about(What::Pause);
                patience::pause_for_unknown();
            }
            _ => {}
        }
        Next::Resume
    }

    fn interrupted(&mut self, vcpu: &mut Vcpu) -> Next {
        // A request of another vCPU is for this one to let go of what was dropped. The runtime sees to
        // the code cache before it goes on.
        self.shadow.answer(&self.here);
        if percpu::me().marks.get() >> (apic::REQUEST - 0xe0) & 1 != 0 {
            self.make_way();
        }
        self.system.attend(vcpu);
        self.park_if_asked(vcpu);
        self.system.go_on(vcpu, vcpu.cpu.pc, Next::Resume)
    }

    fn call_others(&mut self) {
        apic::send_others(apic::REQUEST);
    }
}

impl Memory for Monitor {
    fn read(&mut self, vcpu: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        self.pieces(vcpu, va, to.len(), Access::Read, |piece, at, len| {
            to[at..][..len].copy_from_slice(&piece.load(len).to_le_bytes()[..len]);
        })
    }

    fn write(&mut self, vcpu: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64> {
        self.pieces(vcpu, va, from.len(), Access::Write, |piece, at, len| {
            let mut value = [0; 16];
            value[..len].copy_from_slice(&from[at..][..len]);
            piece.store(len, u128::from_le_bytes(value));
        })
    }

    fn exchange(
        &mut self,
        vcpu: &Vcpu,
        va: u64,
        bytes: usize,
        old: u128,
        new: u128,
    ) -> Result<u128, Undone> {
        let mut found = Err(Undone::Unknown);
        self.parts(vcpu, va, bytes, Access::Write, |piece, _, _| {
            if let Piece::Ram(at) = piece {
                // SAFETY: the RAM is mapped for good, and so are the 16 bytes around these, which are on
                // the same page. It is the ARM system's memory, and no reference of ours is to it. A CPU
                // that runs units has the instruction.
                found = Ok(unsafe { runtime::exchange(at, bytes, old, new) });
            }
        })
        .map_err(|va| Undone::Fault(runtime::Access { va, write: true }))?;
        found
    }
}

/// Finds the mapping of `va` for an access with the rights of EL0 (`user`) or EL1.
fn walk(
    here: &Here,
    regime: &Regime,
    vcpu: &Vcpu,
    va: u64,
    access: Access,
    user: bool,
) -> Result<Leaf, mmu::Fault> {
    let leaf = mmu::walk(here, regime, va, user)?;
    check(&leaf, regime, vcpu, access, user)?;
    Ok(leaf)
}

/// Whether a mapping allows an access with the rights of EL0 (`user`) or EL1.
fn check(
    leaf: &Leaf,
    regime: &Regime,
    vcpu: &Vcpu,
    access: Access,
    user: bool,
) -> Result<(), mmu::Fault> {
    leaf.check(access, user, pan(regime, vcpu))
}

/// Whether an address is in the half that programs have.
const fn is_low(va: u64) -> bool {
    va >> 55 & 1 == 0
}

/// Whether PAN keeps EL1 from what EL0 may touch. Without the MMU nothing is EL0's.
fn pan(regime: &Regime, vcpu: &Vcpu) -> bool {
    vcpu.private.pan != 0 && regime.on
}

/// The same by the registers alone.
pub(crate) fn closed(vcpu: &Vcpu) -> bool {
    vcpu.private.pan != 0 && vcpu.private.regs[Place::Sctlr as usize] & 1 != 0
}

/// A word of the ARM system's memory, at a multiple of 4.
fn word(at: u64) -> Option<u32> {
    let from = guest::ram(at)?;
    // SAFETY: that memory is mapped for good. Others may be writing it, so it is read once, as an
    // atomic.
    Some(unsafe { AtomicU32::from_ptr(from.cast()) }.load(Relaxed))
}

fn refused(refused: Refused) -> Regime {
    log::crash(format_args!("the ARM system's page tables: {refused:?}"))
}
