//! The part of a vCPU that a kernel sees of it, by [`el1`]: what this vCPU's interrupts, its timer and
//! the other vCPUs have to do with that. [`host`](crate::host) calls it, and does what concerns memory
//! and code.
//!
//! An interrupt of the machine only leaves a mark ([`PerCpu::marks`](crate::percpu::PerCpu::marks)), in
//! whatever it interrupts. [`System::attend`] does what the marks ask for, when the vCPU is back in its
//! loop: that is before it runs ARM code again, and before it sleeps.
use alloc::vec::Vec;
use core::fmt::Arguments;
use core::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed},
};

use a64::SysReg;
use el1::psci::Power;
use el1::{Effect, Identity, Place, Why, identity, timer};
use gic::{Frame, Gic, Kicks, MAX_CPUS, MAX_SPIS, REDISTRIBUTOR_SIZE, Spi};
use runtime::Next;
use state::Vcpu;

use crate::counts::{self, What};
#[cfg(feature = "counts")]
use crate::late;
use crate::lock::{Lock, Once};
use crate::{apic, log, patience, percpu, start, x86};

/// What all vCPUs share.
struct Shared {
    gic: Gic<'static>,
    identity: Identity,
    /// `Shown::cntvct_mul` and `cntvct_offset`: the counter starts at 0 with the machine.
    counter: (u64, u64),
}

static SHARED: Once<Shared> = Once::new();
static CPUS: [gic::Cpu; MAX_CPUS] = [const { gic::Cpu::new() }; MAX_CPUS];
static SPIS: [Spi; MAX_SPIS] = [const { Spi::new() }; MAX_SPIS];
/// Only the first vCPU is on at the start.
static POWER: [Power; MAX_CPUS] = {
    let mut power = [const { Power::new(false) }; MAX_CPUS];
    power[0] = Power::new(true);
    power
};
const _: () = assert!(abi::MAX_CPUS as usize == MAX_CPUS);

/// Makes the shared part. The first vCPU calls it once.
pub(crate) fn make() {
    let boot = start::boot();
    let spis = (boot.spis as usize).min(MAX_SPIS);
    let gic = Gic::new(&CPUS[..boot.cpus as usize], &SPIS[..spis])
        .unwrap_or_else(|bad| log::crash(format_args!("{bad}")));
    let rate = timer::scale(boot.counter_hz, boot.tsc_hz);
    let shown = state::Shown {
        cntvct_mul: rate,
        ..state::Shown::default()
    };
    SHARED.set(Shared {
        gic,
        identity: Identity {
            pa_bits: boot.pa_bits,
            counter_hz: boot.counter_hz,
            midr: identity::MIDR,
            code_line: 64,
            absent: identity::Absent::default(),
        },
        counter: (rate, timer::count(&shown, x86::rdtsc()).wrapping_neg()),
    });
}

/// The registers that say how addresses are translated.
pub(crate) fn paging(vcpu: &Vcpu) -> mmu::Registers {
    el1::paging(vcpu, &SHARED.get().identity)
}

/// Each vCPU's switch.
pub(crate) fn power() -> &'static [Power] {
    &POWER[..start::boot().cpus as usize]
}

/// Whether the VMM wants all vCPUs to stop. It sends each an interrupt after it has said so, and that ends
/// ARM code and sleep.
pub(crate) fn parks() -> bool {
    log::shared().park.load(Acquire) != 0
}

/// Has vCPU `cpu` look at what waits for it: at its orders, or at the interrupt controller.
pub(crate) fn wake(cpu: usize) {
    call(1 << cpu);
}

/// The same for a set of them, a bit each by number.
fn call(cpus: u64) {
    #[cfg(feature = "counts")]
    late::calls(cpus);
    apic::send_set(cpus, apic::LOOK);
}

/// One vCPU's.
pub(crate) struct System {
    number: usize,
    /// The time-stamp counter's value at which there is something to do for the ARM timers; 0 if there is nothing.
    /// [`apic::TIMER`] may come earlier.
    deadline: u64,
}

/// The time-stamp counter's value when the counter gets to `at`; 0 for never.
fn tsc(vcpu: &Vcpu, at: Option<u64>) -> u64 {
    at.map_or(0, |at| match timer::tsc(&vcpu.shown, at) {
        u64::MAX => 0,
        at => at,
    })
}

impl System {
    pub(crate) const fn new(number: usize) -> System {
        System {
            number,
            deadline: 0,
        }
    }

    fn machine(&self, vcpu: &Vcpu) -> el1::Machine<'static> {
        let shared = SHARED.get();
        el1::Machine {
            identity: shared.identity,
            gic: &shared.gic,
            number: self.number,
            now: timer::count(&vcpu.shown, x86::rdtsc()),
        }
    }

    /// The vCPU starts at `pc`, with this in X0.
    pub(crate) fn start(&mut self, vcpu: &mut Vcpu, pc: u64, x0: u64) {
        (vcpu.shown.cntvct_mul, vcpu.shown.cntvct_offset) = SHARED.get().counter;
        let machine = self.machine(vcpu);
        let kicks = el1::reset(vcpu, &machine, pc, x0);
        self.kick(vcpu, kicks);
        self.arm(vcpu, None);
    }

    /// Does what the marks ask for.
    pub(crate) fn attend(&mut self, vcpu: &mut Vcpu) {
        let marks = percpu::me().marks.take();
        let marked = |vector: u8| marks >> (vector - 0xe0) & 1 != 0;
        if marked(abi::VECTOR) {
            let shared = log::shared();
            let words = shared.level.iter().zip(&shared.raised);
            let kicks = words
                .take(start::boot().spis.div_ceil(64) as usize)
                .enumerate()
                .fold(Kicks::NONE, |kicks, (word, (level, raised))| {
                    kicks | SHARED.get().gic.move_lines(word, level, raised)
                });
            self.kick(vcpu, kicks);
        }
        if marked(apic::TIMER) {
            // It may have come early: this goes by the clock, and tells the ARM system of nothing before its time.
            let next = timer::update(vcpu, &self.machine(vcpu));
            self.arm(vcpu, next);
        }
        if marked(apic::LOOK) {
            #[cfg(feature = "counts")]
            late::heard();
            vcpu.private.pending |= el1::LOOK;
        }
    }

    /// The vCPU is to go on by `next`, and `at` is where that is. It goes elsewhere if there is an
    /// interrupt to take first.
    pub(crate) fn go_on(&self, vcpu: &mut Vcpu, at: u64, next: Next) -> Next {
        if !el1::due(vcpu) {
            return next;
        }
        vcpu.cpu.pc = at;
        el1::interrupt(vcpu, &self.machine(vcpu)).map_or(next, Next::Goto)
    }

    /// Whether there is what ends a `wfi`.
    pub(crate) fn wakes(&self, vcpu: &mut Vcpu) -> bool {
        el1::wakes(vcpu, &self.machine(vcpu))
    }

    pub(crate) fn read(&self, vcpu: &mut Vcpu, register: SysReg) -> Option<u64> {
        let read = el1::read(vcpu, &self.machine(vcpu), register);
        read.map_err(|refused| self.missing(vcpu, refused)).ok()
    }

    /// `None`: undefined here. What is left to do is only [`Effect::Paging`].
    pub(crate) fn write(
        &mut self,
        vcpu: &mut Vcpu,
        register: SysReg,
        value: u64,
    ) -> Option<Effect> {
        let written = el1::write(vcpu, &self.machine(vcpu), register, value);
        let effect = written
            .map_err(|refused| self.missing(vcpu, refused))
            .ok()?;
        let unmet = el1::unmet(register, value);
        if unmet != 0 {
            let key = Said::Unmet(register);
            let name = register.name(true).unwrap_or("a register");
            once(
                key,
                format_args!("{name} gets {value:#x}, of which {unmet:#x} does nothing"),
            );
        }
        match effect {
            Effect::Deadline(at) => self.arm(vcpu, at),
            Effect::Kicks(kicks) => self.kick(vcpu, kicks),
            Effect::Nothing | Effect::Reenter | Effect::Paging => return Some(effect),
        }
        Some(Effect::Nothing)
    }

    fn missing(&self, vcpu: &Vcpu, refused: el1::Refused) {
        if refused.why == Why::Missing {
            let key = Said::Register(refused.register, refused.write);
            let (number, pc) = (self.number, vcpu.cpu.pc);
            once(key, format_args!("vCPU {number} at {pc:#x}: {refused}"));
        }
    }

    /// Asks for the timer's interrupt when the counter gets to `at`.
    fn arm(&mut self, vcpu: &Vcpu, at: Option<u64>) {
        self.deadline = tsc(vcpu, at);
        if self.deadline != 0 {
            apic::deadline_by(self.deadline);
        }
    }

    /// Sleeps until an interrupt has been handled.
    pub(crate) fn halt(&self, vcpu: &mut Vcpu) {
        // One that comes too early would wake a CPU for nothing.
        if percpu::me().timer.get() != self.deadline {
            apic::deadline(self.deadline);
        }
        let sleep = || counts::part(What::Asleep, patience::sleep);
        #[cfg(feature = "counts")]
        {
            let waits = power()[self.number].is_on() && self.check(vcpu);
            late::halted(waits, self.deadline, sleep);
        }
        #[cfg(not(feature = "counts"))]
        {
            let _ = vcpu;
            sleep();
        }
    }

    /// Has [`late`] check the timers, and says whether an interrupt waits. The vCPU sleeps all the same: whoever sent that
    /// one is about to call, or it is one that is lost.
    #[cfg(feature = "counts")]
    fn check(&self, vcpu: &mut Vcpu) -> bool {
        let waits = SHARED.get().gic.waits(self.number);
        let next = timer::update(vcpu, &self.machine(vcpu));
        late::check(tsc(vcpu, next), self.deadline);
        waits
    }

    fn kick(&self, vcpu: &mut Vcpu, kicks: Kicks) {
        if kicks.contains(self.number) {
            vcpu.private.pending |= el1::LOOK;
        }
        self.kick_others(kicks);
    }

    fn kick_others(&self, kicks: Kicks) {
        call(kicks.0 & !(1 << self.number));
    }
}

/// A read of the interrupt controller's memory; `None` if none of it is at `pa`.
pub(crate) fn load(pa: u64, bytes: usize) -> Option<u64> {
    let (frame, offset) = frame(pa)?;
    let read = SHARED.get().gic.read(frame, offset, bytes as u32);
    Some(read.unwrap_or_else(|refused| {
        once(
            Said::Memory(pa, false),
            format_args!("{refused}: a read of {pa:#x}"),
        );
        0
    }))
}

/// The same for a write.
pub(crate) fn store(pa: u64, bytes: usize, value: u64) -> Option<()> {
    let (frame, offset) = frame(pa)?;
    match SHARED.get().gic.write(frame, offset, bytes as u32, value) {
        Ok(kicks) => {
            let me = percpu::me();
            let system = System::new(me.number as usize);
            system.kick_others(kicks);
            if kicks.contains(system.number) {
                me.mark(apic::LOOK);
                me.way.note();
            }
        }
        Err(refused) => once(
            Said::Memory(pa, true),
            format_args!("{refused}: {value:#x} to {pa:#x}"),
        ),
    }
    Some(())
}

fn frame(pa: u64) -> Option<(Frame, u32)> {
    const DISTRIBUTOR: u64 = 0x1_0000;
    let boot = start::boot();
    let redistributors = u64::from(boot.cpus) * u64::from(REDISTRIBUTOR_SIZE);
    [
        (Frame::Distributor, boot.gicd, DISTRIBUTOR),
        (Frame::Redistributors, boot.gicr, redistributors),
    ]
    .into_iter()
    .find_map(|(frame, at, len)| {
        let offset = pa.wrapping_sub(at);
        (offset < len).then_some((frame, offset as u32))
    })
}

/// What the log has a line about.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Said {
    Register(SysReg, bool),
    Unmet(SysReg),
    Memory(u64, bool),
    Word(u32),
    /// Of `hvc`.
    Call(u32),
    /// The vector, whose code cannot be fetched.
    Vector(u64),
}

/// Writes a line to the log the first time there is something to say about `what`.
pub(crate) fn once(what: Said, text: Arguments) {
    /// A guest that goes through all there is does not fill the log.
    const MOST: usize = 500;
    static ALL: Lock<Vec<Said>> = Lock::new(Vec::new());
    let mut all = ALL.lock();
    if all.len() < MOST && !all.contains(&what) {
        all.push(what);
        drop(all);
        log::say(text);
    }
}

/// If the instruction that cannot be fetched is an exception vector's, that goes on for ever. The log tells
/// of the exception that went there first.
pub(crate) fn tell_of_vector(vcpu: &Vcpu) {
    let word = |place: Place| vcpu.private.regs[place as usize];
    let vector = vcpu.cpu.pc;
    if vector & !0x780 == word(Place::Vbar) {
        let [esr, elr, far] = [Place::Esr, Place::Elr, Place::Far].map(word);
        once(
            Said::Vector(vector),
            format_args!(
                "the exception vector {vector:#x} cannot be fetched, for ESR {esr:#x} at {elr:#x}, FAR {far:#x}"
            ),
        );
    }
}

/// An access through a pointer with a tag was done by hand, which is slow. The log tells how many there
/// were, more and more seldom.
pub(crate) fn count_tagged(pc: u64) {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let count = COUNT.fetch_add(1, Relaxed) + 1;
    if count.is_power_of_two() && count.ilog2().is_multiple_of(4) {
        log::log!("{count} accesses through tagged pointers, the last at {pc:#x}");
    }
}
