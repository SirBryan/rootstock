//! The machine around translated code: what the runtime asks of the monitor, for one vCPU.
//!
//! Here so far: memory, through the ARM page tables. A vCPU that raises an exception, or uses a system
//! register, stops with a line in the log.
use core::fmt::Arguments;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use a64::SysOp;
use cache::{Cache, Moment};
use mmu::{Access, Failed, Filled, Half, Key, Leaf, Op, Refused, Regime, Registers, Shadow};
use runtime::{
    AfterFault, CodePage, Exception, Fault, Frame, Host, Left, Next, PAGE_WORDS, Runtime, Stopped,
    SysReg, Translate, Undone,
};
use state::{Plan, Vcpu};
use unit::{Ctx, SpaceId};
use xlate::Translator;

use crate::blocks::Blocks;
use crate::guest::Piece;
use crate::lock::Once;
use crate::tables::{self, Here};
use crate::vcpus::{self, El};
use crate::{apic, code, guest, log, percpu, start, way, x86};

/// What all vCPUs share.
struct Machine {
    cache: Cache,
    plan: Plan,
    blocks: Blocks,
}

static MACHINE: Once<Machine> = Once::new();

/// Entries of a lookup table: 64 KiB for each address space and context.
const LOOKUP_ENTRIES: u32 = 4096;

/// The space of code that runs with the ARM MMU off. It is no ASID, as those have 16 bits.
const FLAT: SpaceId = SpaceId(1 << 16);

/// The walk led to where there is no memory: ARM's code for an external abort.
const NO_MEMORY: Fault = Fault(0b01_0000);
/// An x86 page.
const PAGE: u64 = 4096;

/// Makes the shared part. The first vCPU calls it once, on the monitor's own tables.
pub(crate) fn make() {
    // SAFETY: the machine's one cache.
    let Some([user, kernel]) = (unsafe { code::levels() }) else {
        log::crash(format_args!("the code cache's memory is of no use"))
    };
    let cpus = start::boot().cpus as usize;
    tables::make(cpus);
    MACHINE.set(Machine {
        cache: Cache::new(user, kernel, cpus, LOOKUP_ENTRIES),
        plan: Plan::new(percpu::features()),
        blocks: Blocks::new(),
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
    let mut runtime = Runtime::new(&machine.cache, code::get(), &machine.plan, number);
    let stopped = runtime.run(vcpu, host, translator);
    host.shadow.sleep(&host.here);
    stopped
}

/// The ARM system from its first instruction, on the first vCPU. The others wait to be switched on.
pub(crate) fn boot(number: u32) -> ! {
    if number != 0 {
        x86::halt();
    }
    make();
    let boot = start::boot();
    // SAFETY: this vCPU's own, and the only reference to it.
    let vcpu = unsafe { &mut *vcpus::vcpu(number, El::El1) };
    vcpu.private.ctx = Ctx::EL1;
    (vcpu.cpu.pc, vcpu.cpu.x[0]) = (boot.arm_entry, boot.arm_x0);
    let stopped = run(&mut Monitor::new(), vcpu, &mut translator());
    log::crash(format_args!("the ARM system stopped: {stopped:x?}"))
}

/// One vCPU's side of [`Host`].
pub(crate) struct Monitor {
    here: Here,
    shadow: Shadow,
    /// How ARM addresses are translated now.
    regime: Regime,
    /// The last drop of this vCPU from the code cache that no `dsb` has waited for.
    queued: Option<Moment>,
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
#[cfg_attr(
    not(feature = "selftest"),
    expect(dead_code, reason = "for the system registers, which come next")
)]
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
            queued: None,
        };
        monitor.enter_space();
        monitor.shadow.sleep(&monitor.here);
        monitor
    }

    /// The registers that say how addresses are translated have changed.
    #[cfg_attr(
        not(feature = "selftest"),
        expect(dead_code, reason = "for the system registers, which come next")
    )]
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
        if let Err(failed) = self.shadow.enter(&self.here, key(&self.regime)) {
            log::crash(format_args!("no page tables: {failed:?}"));
        }
    }

    /// Whether an access to `va`, by the instruction at `pc`, has EL0's rights: as a program's, or as one
    /// of EL1's such as LDTR.
    fn as_user(&mut self, vcpu: &Vcpu, va: u64) -> bool {
        if El::of(vcpu.private.ctx) == El::El0 {
            return true;
        }
        // Those check by themselves that their address is in the low half.
        if va >> 63 != 0 {
            return false;
        }
        let regime = &self.regime;
        let word = self.shadow.by_hand(&self.here, |here| {
            let leaf = walk(here, regime, vcpu, vcpu.cpu.pc, Access::Fetch, false).ok()?;
            word(leaf.at(vcpu.cpu.pc))
        });
        let access = word.and_then(|word| a64::decode(word).access());
        access.is_some_and(|access| access.user)
    }

    /// The guest did something there is no answer to yet.
    fn stop(&self, vcpu: &Vcpu, what: Arguments) -> Next {
        let (el, pc) = (El::of(vcpu.private.ctx), vcpu.cpu.pc);
        log::log!(
            "vCPU {} stops: {what} in {el:?} at {pc:#x}",
            self.here.number
        );
        Next::Leave
    }

    /// Drops mappings, `all` vCPUs' or this one's, and the code that was reached by them.
    fn unmap(&mut self, op: Op, all: bool) {
        if all {
            self.shadow.invalidate(&self.here, op);
        } else {
            self.shadow.invalidate_here(&self.here, op);
        }
        let cache = cache();
        // Translated code is every vCPU's, so it goes for all.
        self.queue(match op {
            Op::All => cache.drop_mapping(None, 0..=u64::MAX),
            Op::Space(asid) => cache.drop_space(SpaceId(asid.into())),
            Op::Range { asid, va, len } => {
                let last = va.saturating_add(len - 1);
                let (first, last) = MACHINE.get().blocks.around(va, last);
                cache.drop_mapping(asid.map(|asid| SpaceId(asid.into())), first..=last)
            }
        });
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
                let size = piece(va.wrapping_add(done as u64), to - done);
                each(start.on(done - from), done, size);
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
        let user = self.as_user(vcpu, self.regime.untag(va, false));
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
            core::hint::spin_loop();
            cache.quiet(number);
            self.shadow.answer(&self.here);
        }
    }

    /// The machine is about to stop; until it does, this vCPU must do nothing more.
    fn end(&mut self, call: abi::Call) -> ! {
        self.shadow.sleep(&self.here);
        cache().away(self.here.number);
        x86::call_vmm(call);
        x86::halt()
    }

    fn psci(&mut self, vcpu: &mut Vcpu) -> Next {
        const NOT_SUPPORTED: u64 = -1i64 as u64;
        match vcpu.cpu.x[0] as u32 {
            // PSCI_VERSION: 1.1
            0x8400_0000 => vcpu.cpu.x[0] = 1 << 16 | 1,
            // CPU_OFF
            0x8400_0002 => return Next::Leave,
            // SYSTEM_OFF
            0x8400_0008 => self.end(abi::Call::Off),
            // SYSTEM_RESET
            0x8400_0009 => self.end(abi::Call::Reset),
            _ => vcpu.cpu.x[0] = NOT_SUPPORTED,
        }
        Next::Resume
    }
}

impl Host for Monitor {
    unsafe fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left {
        let open = !pan(&self.regime, vcpu);
        // SAFETY: the caller's word, and `run` was given this vCPU's own state.
        unsafe { way::enter(vcpu, frame, open) }
    }

    fn empty_returns(&self, el1: bool) -> u64 {
        vcpus::empty(self.here.number as u32, if el1 { El::El1 } else { El::El0 })
    }

    fn space(&self, _: &Vcpu) -> SpaceId {
        if self.regime.on {
            SpaceId(self.regime.asid.into())
        } else {
            FLAT
        }
    }

    fn code_page(
        &mut self,
        vcpu: &Vcpu,
        va: u64,
        to: &mut [u32; PAGE_WORDS],
    ) -> Result<CodePage, Fault> {
        /// What the code cache itself sees as one page.
        const KNOWN: u32 = cache::PAGE.ilog2();
        let space = self.space(vcpu);
        let el0 = El::of(vcpu.private.ctx) == El::El0;
        let regime = &self.regime;
        let at = regime.untag(va, true);
        self.shadow.by_hand(&self.here, |here| {
            let leaf = loop {
                let leaf = walk(here, regime, vcpu, at, Access::Fetch, el0)
                    .map_err(|fault| Fault(fault.status().into()))?;
                if leaf.bits <= KNOWN || MACHINE.get().blocks.note(at, leaf.bits) {
                    break leaf;
                }
            };
            // With the MMU off, a walk speaks of 4 KiB only because nothing says more.
            let words = if leaf.bits < KNOWN && regime.on {
                PAGE_WORDS / 4
            } else {
                PAGE_WORDS
            };
            let frame = leaf.at(at) & !(words as u64 * 4 - 1);
            for (at, to) in (frame..).step_by(4).zip(&mut to[..words]) {
                *to = word(at).ok_or(NO_MEMORY)?;
            }
            let global = leaf.allows.global && regime.on;
            Ok(CodePage {
                words,
                frame,
                space: if global { SpaceId::GLOBAL } else { space },
            })
        })
    }

    fn exception(&mut self, vcpu: &mut Vcpu, exception: Exception) -> Next {
        match exception {
            Exception::Hvc(0) if vcpu.private.ctx.has(Ctx::EL1) => self.psci(vcpu),
            other => self.stop(vcpu, format_args!("{other:x?}")),
        }
    }

    fn data_fault(&mut self, vcpu: &mut Vcpu, va: u64, write: bool) -> AfterFault {
        let at = self.regime.untag(va, false);
        let access = if write { Access::Write } else { Access::Read };
        let user = self.as_user(vcpu, at);
        let pan = pan(&self.regime, vcpu);
        let filled = self
            .shadow
            .fill(&self.here, &self.regime, at, access, user, pan);
        let what = if write { "store to" } else { "load from" };
        match filled {
            Ok(Filled::Mapped) => Next::Resume.into(),
            Ok(Filled::ByHand(_)) => AfterFault::ByHand,
            Err(Failed::Arm(fault)) => self
                .stop(vcpu, format_args!("a {what} {va:#x}, {fault:?},"))
                .into(),
            Err(failed) => log::crash(format_args!(
                "no page for a {what} {va:#x} at {:#x}: {failed:?}",
                vcpu.cpu.pc
            )),
        }
    }

    fn sys_read(&mut self, _: &mut Vcpu, _: SysReg) -> Option<u64> {
        None
    }

    fn sys_write(&mut self, _: &mut Vcpu, _: SysReg, _: u64) -> Option<Next> {
        None
    }

    fn maintain(&mut self, vcpu: &mut Vcpu, word: u32, value: u64) -> Next {
        const IC: u16 = 7;
        const TLBI: u16 = 8;
        const TLBI_NXS: u16 = 9;
        let op = SysOp((word >> 5) as u16 & 0x3fff);
        match (op.op1(), op.crn(), op.crm(), op.op2()) {
            // IC IVAU
            (3, IC, 5, 1) => {
                let el0 = El::of(vcpu.private.ctx) == El::El0;
                let regime = &self.regime;
                let found = self.shadow.by_hand(&self.here, |here| {
                    let at = regime.untag(value, false);
                    walk(here, regime, vcpu, at, Access::Read, el0).map(|leaf| leaf.at(at))
                });
                let pa = match found {
                    Ok(pa) => pa,
                    Err(fault) => {
                        return self.stop(vcpu, format_args!("{op} of {value:#x}, {fault:?},"));
                    }
                };
                // Pages of either size may have been copied from there.
                let [small, large] = [PAGE, cache::PAGE].map(|size| pa & !(size - 1));
                self.queue(cache().drop_frame(large));
                if small != large {
                    self.queue(cache().drop_frame(small));
                }
            }
            // IC IALLUIS, IC IALLU
            (0, IC, 1 | 5, 0) => self.queue(cache().drop_changed(|key, first, words| {
                (key.frame + u64::from(first) * 4..)
                    .step_by(4)
                    .zip(words)
                    .all(|(at, was)| self::word(at) == Some(*was))
            })),
            // DC by address, and by set and way: data and instructions are coherent, as they are on the
            // host.
            (0, IC, 6, 1) | (0, IC, 6 | 10 | 14, 2) | (3, IC, 10..=14, 1) => {}
            (0, TLBI | TLBI_NXS, crm, op2) => {
                let Some((op, all)) = mmu::tlbi(crm, op2, value, &self.regime) else {
                    return self.stop(vcpu, format_args!("{op}, which is not known,"));
                };
                self.unmap(op, all);
            }
            _ => return self.stop(vcpu, format_args!("{op}, which is not known,")),
        }
        Next::Resume
    }

    fn synchronize(&mut self, _: &mut Vcpu, word: u32) -> Next {
        // An ISB has nothing to wait for: leaving translated code was all it takes.
        const ISB: u32 = 6;
        if word >> 5 & 7 == ISB {
            return Next::Resume;
        }
        // Whoever this waits for may itself wait for this vCPU to let go of translated code.
        let here = Here {
            lets_go: true,
            ..self.here
        };
        self.shadow.finish(&here);
        if let Some(moment) = self.queued.take() {
            self.finish(moment);
        }
        Next::Resume
    }

    fn wait(&mut self, _: &mut Vcpu, word: u32) -> Next {
        // The hint's number: CRm:op2. WFE and YIELD may end at any time, so they are a pause.
        const WFI: u32 = 3;
        if word >> 5 & 0x7f != WFI {
            core::hint::spin_loop();
            return Next::Resume;
        }
        // Whoever drops something need not wait for a sleeper.
        self.shadow.sleep(&self.here);
        cache().away(self.here.number);
        if !percpu::me().way.noted() {
            x86::sleep();
        }
        cache().quiet(self.here.number);
        self.shadow.wake(&self.here);
        Next::Resume
    }

    fn interrupted(&mut self, _: &mut Vcpu) -> Next {
        // A request of another vCPU is for this one to let go of what was dropped. The runtime sees to
        // the code cache before it goes on.
        self.shadow.answer(&self.here);
        Next::Resume
    }

    fn call_others(&mut self) {
        apic::send_others(apic::REQUEST);
    }

    fn read(&mut self, vcpu: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        self.pieces(vcpu, va, to.len(), Access::Read, |piece, at, len| {
            to[at..][..len].copy_from_slice(&piece.load(len).to_le_bytes()[..len]);
        })
    }

    fn write(&mut self, vcpu: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64> {
        self.pieces(vcpu, va, from.len(), Access::Write, |piece, at, len| {
            let mut value = [0; 8];
            value[..len].copy_from_slice(&from[at..][..len]);
            piece.store(len, u64::from_le_bytes(value));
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

/// The size of the piece at `at` when `left` bytes are to go.
fn piece(at: u64, left: usize) -> usize {
    1 << at.trailing_zeros().min(left.ilog2()).min(3)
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
    leaf.check(access, user, pan(regime, vcpu))?;
    Ok(leaf)
}

/// Whether PAN keeps EL1 from what EL0 may touch. Without the MMU nothing is EL0's.
fn pan(regime: &Regime, vcpu: &Vcpu) -> bool {
    vcpu.private.pan != 0 && regime.on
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
