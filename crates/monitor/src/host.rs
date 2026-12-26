//! The machine around translated code: what the runtime asks of the monitor, for one vCPU.
//!
//! Here so far: the ARM MMU is off, and a vCPU that raises an exception, or uses a system register,
//! stops with a line in the log.
use core::fmt::Arguments;
use core::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering::Relaxed};

use a64::SysOp;
use cache::{Cache, Moment};
use runtime::{
    AfterFault, CodePage, Exception, Fault, Frame, Host, Left, Next, PAGE_WORDS, Runtime, Stopped,
    SysReg, Translate,
};
use state::{Plan, Vcpu};
use unit::{Ctx, SpaceId};
use xlate::Translator;

use crate::guest;
use crate::lock::Once;
use crate::vcpus::{self, El};
use crate::{apic, code, log, percpu, start, way, x86};

/// What all vCPUs share.
struct Machine {
    cache: Cache,
    plan: Plan,
}

static MACHINE: Once<Machine> = Once::new();

/// Entries of a lookup table: 64 KiB for each address space and context.
const LOOKUP_ENTRIES: u32 = 4096;

/// The space of code that runs with the ARM MMU off. It is no ASID, as those have 16 bits.
const FLAT: SpaceId = SpaceId(1 << 16);

/// The walk ended where there is no memory.
const NO_MEMORY: Fault = Fault(1);

/// Makes the shared part. The first vCPU calls it once, on the monitor's own tables.
pub(crate) fn make() {
    // SAFETY: the machine's one cache.
    let Some([user, kernel]) = (unsafe { code::levels() }) else {
        log::crash(format_args!("the code cache's memory is of no use"))
    };
    let cpus = start::boot().cpus as usize;
    MACHINE.set(Machine {
        cache: Cache::new(user, kernel, cpus, LOOKUP_ENTRIES),
        plan: Plan::new(percpu::features()),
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
pub(crate) fn run(vcpu: &mut Vcpu, translator: &mut impl Translate) -> Stopped {
    let mut host = Monitor::new();
    let (number, machine) = (host.number as usize, MACHINE.get());
    Runtime::new(&machine.cache, code::get(), &machine.plan, number)
        .run(vcpu, &mut host, translator)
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
    let stopped = run(vcpu, &mut translator());
    log::crash(format_args!("the ARM system stopped: {stopped:x?}"))
}

/// One vCPU's side of [`Host`].
pub(crate) struct Monitor {
    number: u32,
    /// The last drop of this vCPU that no `dsb` has waited for.
    queued: Option<Moment>,
}

impl Monitor {
    pub(crate) fn new() -> Monitor {
        Monitor {
            number: percpu::me().number,
            queued: None,
        }
    }

    /// The guest did something there is no answer to yet.
    fn stop(&self, vcpu: &Vcpu, what: Arguments) -> Next {
        let (el, pc) = (El::of(vcpu.private.ctx), vcpu.cpu.pc);
        log::log!("vCPU {} stops: {what} in {el:?} at {pc:#x}", self.number);
        Next::Leave
    }

    fn queue(&mut self, moment: Moment) {
        self.queued = self.queued.max(Some(moment));
    }

    /// Waits until every vCPU has let go of what was dropped at `moment`. This one is out of
    /// translated code. It goes on answering, so two that wait for each other both get on.
    fn finish(&mut self, moment: Moment) {
        let (cache, number) = (cache(), self.number as usize);
        cache.quiet(number);
        if cache.passed(moment) {
            return;
        }
        self.call_others();
        while !cache.passed(moment) {
            core::hint::spin_loop();
            cache.quiet(number);
        }
    }

    /// The machine is about to stop; until it does, this vCPU must do nothing more.
    fn end(&self, call: abi::Call) -> ! {
        cache().away(self.number as usize);
        x86::call_vmm(call);
        x86::halt()
    }

    fn psci(&self, vcpu: &mut Vcpu) -> Next {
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
        let root = guest::flat(El::of(vcpu.private.ctx));
        if x86::read_cr3() != root {
            // SAFETY: the monitor's slot is the same in all tables.
            unsafe { x86::write_cr3(root) };
        }
        // SAFETY: the caller's word, and `run` was given this vCPU's own state.
        unsafe { way::enter(vcpu, frame) }
    }

    fn empty_returns(&self, el1: bool) -> u64 {
        vcpus::empty(self.number, if el1 { El::El1 } else { El::El0 })
    }

    fn space(&self, _: &Vcpu) -> SpaceId {
        FLAT
    }

    fn code_page(
        &mut self,
        _: &Vcpu,
        va: u64,
        to: &mut [u32; PAGE_WORDS],
    ) -> Result<CodePage, Fault> {
        let frame = va & !(cache::PAGE - 1);
        for (at, word) in (frame..).step_by(4).zip(&mut *to) {
            let from = guest::ram(at).ok_or(NO_MEMORY)?;
            // SAFETY: a word of the ARM system's memory, which is mapped for good. Others may be
            // writing it, so it is read once, as an atomic.
            *word = unsafe { AtomicU32::from_ptr(from.cast()) }.load(Relaxed);
        }
        Ok(CodePage {
            words: PAGE_WORDS,
            frame,
            space: FLAT,
        })
    }

    fn exception(&mut self, vcpu: &mut Vcpu, exception: Exception) -> Next {
        match exception {
            Exception::Hvc(0) if vcpu.private.ctx.has(Ctx::EL1) => self.psci(vcpu),
            other => self.stop(vcpu, format_args!("{other:x?}")),
        }
    }

    fn data_fault(&mut self, vcpu: &mut Vcpu, va: u64, write: bool) -> AfterFault {
        // With the MMU off, all of the RAM is mapped.
        let what = if write { "store to" } else { "load from" };
        self.stop(vcpu, format_args!("a {what} {va:#x}, where no RAM is,"))
            .into()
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
            // IC IVAU, by an address that is a physical one.
            (3, IC, 5, 1) => self.queue(cache().drop_frame(value & !(cache::PAGE - 1))),
            // IC IALLUIS, IC IALLU
            (0, IC, 1 | 5, 0) => self.queue(cache().drop_changed(|key, first, words| {
                (key.frame + u64::from(first) * 4..)
                    .step_by(4)
                    .zip(words)
                    .all(|(at, word)| {
                        guest::ram(at).is_some_and(|from| {
                            // SAFETY: as in `code_page`.
                            unsafe { AtomicU32::from_ptr(from.cast()) }.load(Relaxed) == *word
                        })
                    })
            })),
            // DC by address: data and instructions are coherent, as they are on the host.
            (0, IC, 6, 1) | (3, IC, 10..=14, 1) => {}
            // Nothing that we keep comes from the ARM page tables while the MMU is off.
            (_, TLBI | TLBI_NXS, ..) => {}
            _ => return self.stop(vcpu, format_args!("{op}, which is not known,")),
        }
        Next::Resume
    }

    fn synchronize(&mut self, _: &mut Vcpu, word: u32) -> Next {
        // An ISB has nothing to wait for: leaving translated code was all it takes.
        const ISB: u32 = 6;
        if word >> 5 & 7 != ISB
            && let Some(moment) = self.queued.take()
        {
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
        cache().away(self.number as usize);
        if !percpu::me().way.noted() {
            x86::sleep();
        }
        cache().quiet(self.number as usize);
        Next::Resume
    }

    fn interrupted(&mut self, _: &mut Vcpu) -> Next {
        // A request of another vCPU is for this one to let go of what was dropped, which the runtime
        // does before it goes on.
        Next::Resume
    }

    fn call_others(&mut self) {
        apic::send_others(apic::REQUEST);
    }

    fn read(&mut self, _: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        pieces(va, to.len(), |from, at, len| {
            macro_rules! piece {
                ($atomic:ty) => {{
                    // SAFETY: an aligned piece of the ARM system's memory, which is mapped for good.
                    // Others may be writing it, so all accesses to it are atomic.
                    let from = unsafe { <$atomic>::from_ptr(from.cast()) };
                    put(to, at, from.load(Relaxed).to_le_bytes());
                }};
            }
            match len {
                8 => piece!(AtomicU64),
                4 => piece!(AtomicU32),
                2 => piece!(AtomicU16),
                _ => piece!(AtomicU8),
            }
        })
    }

    fn write(&mut self, _: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64> {
        pieces(va, from.len(), |to, at, len| {
            macro_rules! piece {
                ($atomic:ty, $number:ty) => {{
                    // SAFETY: as in `read`.
                    let to = unsafe { <$atomic>::from_ptr(to.cast()) };
                    to.store(<$number>::from_le_bytes(get(from, at)), Relaxed);
                }};
            }
            match len {
                8 => piece!(AtomicU64, u64),
                4 => piece!(AtomicU32, u32),
                2 => piece!(AtomicU16, u16),
                _ => piece!(AtomicU8, u8),
            }
        })
    }
}

/// Calls `each` with every aligned piece of `len` bytes from `va` on: where it is, how far from `va`,
/// and its length of 1, 2, 4 or 8 bytes. An access of such a size to a multiple of it is one piece,
/// and so done at once. The error is the first address without memory; then nothing was called.
fn pieces(va: u64, len: usize, mut each: impl FnMut(*mut u8, usize, usize)) -> Result<(), u64> {
    let mut done = 0;
    while done < len {
        let at = va.wrapping_add(done as u64);
        if guest::ram(at).is_none() {
            return Err(at);
        }
        done += piece(at, len - done);
    }
    done = 0;
    while done < len {
        let at = va.wrapping_add(done as u64);
        let size = piece(at, len - done);
        // RAM ends at a multiple of any piece's size, so the last byte is there if the first is.
        each(guest::ram(at).ok_or(at)?, done, size);
        done += size;
    }
    Ok(())
}

/// The size of the piece at `at` when `left` bytes are to go.
fn piece(at: u64, left: usize) -> usize {
    1 << at.trailing_zeros().min(left.ilog2()).min(3)
}

fn put<const N: usize>(to: &mut [u8], at: usize, bytes: [u8; N]) {
    to[at..][..N].copy_from_slice(&bytes);
}

fn get<const N: usize>(from: &[u8], at: usize) -> [u8; N] {
    let mut bytes = [0; N];
    bytes.copy_from_slice(&from[at..][..N]);
    bytes
}
