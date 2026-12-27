//! The controller's state as plain numbers, for a machine that is saved and goes on in another monitor.
//!
//! The form is a promise to every state that lies on a disk already: it changes only together with the number of the form that is written there.
//!
//! An interrupt is one word: `GICD_IROUTER` in bits 0 to 39, the priority in 40 to 47, then one bit each: enabled, group 1, edge-triggered, the
//! line is high, pending by itself, active.
use core::sync::atomic::Ordering::SeqCst;

use crate::interface::{Control, PRIORITY_MASK};
use crate::state::{ACTIVE, EDGE, ENABLED, GROUP1, LATCH, LINE, ROUTE, State};
use crate::{Gic, PPIS_FROM, SPIS_FROM, WORDS};

const ALL: u64 =
    ROUTE | (PRIORITY_MASK as u64) << 40 | ENABLED | GROUP1 | EDGE | LINE | LATCH | ACTIVE;
/// As the form has them.
const _: () = {
    let mut at = 48;
    let flags = [ENABLED, GROUP1, EDGE, LINE, LATCH, ACTIVE];
    while at < 54 {
        assert!(flags[at - 48] == 1 << at);
        at += 1;
    }
};

/// What a vCPU has of the controller for itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Own {
    /// `ICC_AP0R0_EL1`, and `ICC_AP1R0_EL1` in the high half.
    pub active: u64,
    /// `ICC_PMR_EL1` in bits 0 to 7, `ICC_BPR0_EL1` in 8 to 10, `ICC_BPR1_EL1` in 11 to 13, `ICC_CTLR_EL1.CBPR` in 14, `EOImode` in 15.
    pub control: u32,
    /// Bits 0 and 1: `ICC_IGRPEN0_EL1` and `ICC_IGRPEN1_EL1`. Bit 2: its redistributor is awake.
    pub on: u32,
    /// Its SGIs and PPIs.
    pub interrupts: [u64; SPIS_FROM as usize],
}

const AWAKE: u32 = 1 << 2;

impl Own {
    /// In an interrupt's word: its line is high.
    pub const LINE: u64 = LINE;
}

/// No controller can have this: the interrupt with this number, or a vCPU's interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Illegal {
    Interrupt(u32),
    Interface(usize),
    Groups,
    /// There are more or fewer of them than here.
    Count,
}

impl Gic<'_> {
    /// What `cpu` has for itself. Nobody may change anything meanwhile, here and in the two that follow, or parts don't belong together.
    #[must_use]
    pub fn own(&self, cpu: usize) -> Own {
        let has = |word: u64, bit: u32| ((word >> cpu & 1) as u32) << bit;
        let own = &self.cpus[cpu];
        Own {
            active: own.active().0,
            control: own.control().0,
            on: has(self.enabled[0].load(SeqCst), 0)
                | has(self.enabled[1].load(SeqCst), 1)
                | has(self.awake.load(SeqCst), 2),
            interrupts: core::array::from_fn(|at| own.private[at].load(SeqCst)),
        }
    }

    /// The word of each SPI, from interrupt 32 on.
    pub fn shared(&self) -> impl ExactSizeIterator<Item = u64> {
        self.spis.iter().map(|spi| spi.0.load(SeqCst))
    }

    /// The groups that are on in `GICD_CTLR`, a bit each.
    #[must_use]
    pub fn distributed(&self) -> u32 {
        self.distributed.load(SeqCst)
    }

    /// Becomes a controller of which this was saved. Nobody uses it yet, and every vCPU has to ask [`Gic::signal`] afterwards. If the numbers
    /// are not a controller's, nothing has changed.
    pub fn load(&self, groups: u32, owns: &[Own], shared: &[u64]) -> Result<(), Illegal> {
        if owns.len() != self.cpus.len() || shared.len() != self.spis.len() {
            return Err(Illegal::Count);
        }
        if groups & !3 != 0 {
            return Err(Illegal::Groups);
        }
        for (cpu, own) in owns.iter().enumerate() {
            let control = Control(own.control);
            // As if the registers were written: that lets no number through that they can't have. The mode last, as a common point hides group 1's.
            let again = Control(0)
                .with_mask(own.control as u8)
                .with_point(0, own.control >> 8)
                .with_point(1, own.control >> 11)
                .with_mode(control.mode());
            if again != control || own.on & !(AWAKE | 3) != 0 {
                return Err(Illegal::Interface(cpu));
            }
            for (intid, &word) in (0..).zip(&own.interrupts) {
                let state = State(word);
                let is_sgi = intid < PPIS_FROM;
                if word & !ALL != 0 || is_sgi && (!state.has(EDGE) || state.has(LINE)) {
                    return Err(Illegal::Interrupt(intid));
                }
            }
        }
        if let Some(at) = shared.iter().position(|word| word & !ALL != 0) {
            return Err(Illegal::Interrupt(SPIS_FROM + at as u32));
        }
        self.distributed.store(groups, SeqCst);
        for (cpu, own) in owns.iter().enumerate() {
            let to = &self.cpus[cpu];
            to.active.store(own.active, SeqCst);
            to.control.store(own.control, SeqCst);
            to.told.store(0, SeqCst);
            for (cell, &word) in to.private.iter().zip(&own.interrupts) {
                cell.store(word, SeqCst);
            }
            // Any may wait for it. It finds out by its first look.
            for hints in &to.hints {
                hints.store(u64::MAX, SeqCst);
            }
            to.hinted.store((1 << WORDS) - 1, SeqCst);
        }
        let gather = |bit: u32| {
            let on = |own: &Own| u64::from(own.on >> bit & 1);
            (0..)
                .zip(owns)
                .fold(0, |all, (cpu, own)| all | on(own) << cpu)
        };
        self.enabled[0].store(gather(0), SeqCst);
        self.enabled[1].store(gather(1), SeqCst);
        self.awake.store(gather(2), SeqCst);
        let mut levels = [0; WORDS];
        for (at, (spi, &word)) in self.spis.iter().zip(shared).enumerate() {
            spi.0.store(word, SeqCst);
            levels[at / 64] |= u64::from(State(word).line()) << (at % 64);
        }
        for (lines, level) in self.lines.iter().zip(levels) {
            lines.calls.store(0, SeqCst);
            lines.level.store(level, SeqCst);
        }
        Ok(())
    }
}
