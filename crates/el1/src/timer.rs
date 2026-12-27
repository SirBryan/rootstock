//! The virtual and the physical timer of EL1, and the counter they go by.
//!
//! There is no EL2, so both timers go by the same count. A timer's output is a line into the interrupt
//! controller that stays high until the kernel moves its deadline, masks it or turns it off.

use a64::SysReg;
use state::{Shown, Vcpu};

use crate::Machine;
use crate::interrupt::kicked;
use crate::place::Place;

/// The virtual timer's interrupt, a PPI.
pub const VIRTUAL: u32 = 27;
/// The physical timer's.
pub const PHYSICAL: u32 = 30;

/// Of a timer's CTL: it is on; its line stays low; and its deadline has come.
pub const ENABLE: u64 = 1 << 0;
const MASKED: u64 = 1 << 1;
pub const MET: u64 = 1 << 2;
/// The virtual timer's bit in [`Place::TimerLines`]. With it there, the timer is on and not masked, and its
/// deadline has come. Without it that may have come since.
pub const VIRTUAL_LINE: u64 = 1 << 0;

struct Timer {
    interrupt: u32,
    control: Place,
    deadline: Place,
}

impl Timer {
    /// It is on and not masked.
    fn can_interrupt(&self, vcpu: &Vcpu) -> bool {
        self.control.get(vcpu) & (ENABLE | MASKED) == ENABLE
    }
}

const TIMERS: [Timer; 2] = [
    Timer {
        interrupt: VIRTUAL,
        control: Place::CntvCtl,
        deadline: Place::CntvCval,
    },
    Timer {
        interrupt: PHYSICAL,
        control: Place::CntpCtl,
        deadline: Place::CntpCval,
    },
];

/// Gives the interrupt controller the timers' lines as they are at `machine.now`, and returns when to do
/// so again: the next deadline of a timer that is on and not masked, always after `now`.
///
/// To be called at that moment, or as soon as the vCPU runs again. It sets [`crate::LOOK`] if there is
/// an interrupt.
pub fn update(vcpu: &mut Vcpu, machine: &Machine<'_>) -> Option<u64> {
    let before = Place::TimerLines.get(vcpu);
    let mut lines = 0;
    for (at, timer) in TIMERS.iter().enumerate() {
        if timer.can_interrupt(vcpu) && timer.deadline.get(vcpu) <= machine.now {
            lines |= 1 << at;
        }
    }
    Place::TimerLines.set(vcpu, lines);
    for (at, timer) in TIMERS.iter().enumerate() {
        if (before ^ lines) >> at & 1 != 0 {
            let high = lines >> at & 1 != 0;
            let kicks = machine.gic.set_ppi(machine.number, timer.interrupt, high);
            // A PPI is this vCPU's alone.
            let _ = kicked(vcpu, machine.number, kicks);
        }
    }
    next(vcpu)
}

/// What the interrupt controller was last told of the lines: it is another now, which has them like this. An [`update`] has to follow.
pub fn set_lines(vcpu: &mut Vcpu, [virt, physical]: [bool; 2]) {
    Place::TimerLines.set(vcpu, u64::from(virt) | u64::from(physical) << 1);
}

/// When to [`update`] by the registers as they are, which a unit may have written: that may be before now.
#[must_use]
pub fn next(vcpu: &Vcpu) -> Option<u64> {
    let lines = Place::TimerLines.get(vcpu);
    let waits = (0..).zip(&TIMERS);
    let waits = waits.filter(|(at, timer)| lines >> at & 1 == 0 && timer.can_interrupt(vcpu));
    waits.map(|(_, timer)| timer.deadline.get(vcpu)).min()
}

/// The host does an [`update`] at the count `from` at the latest, whatever the registers are by then. So units may
/// move the virtual timer's deadline there or further by themselves, if its line isn't high, which the write ends.
/// `None`: not at all.
pub fn allow(vcpu: &mut Vcpu, from: Option<u64>) {
    let high = Place::TimerLines.get(vcpu) & VIRTUAL_LINE != 0;
    let from = from.filter(|_| !high).unwrap_or(u64::MAX);
    Place::TimerFrom.set(vcpu, from);
}

fn timer(register: SysReg) -> Option<&'static Timer> {
    let [virt, physical] = &TIMERS;
    match register {
        SysReg::CNTV_CTL_EL0 | SysReg::CNTV_TVAL_EL0 => Some(virt),
        SysReg::CNTP_CTL_EL0 | SysReg::CNTP_TVAL_EL0 => Some(physical),
        _ => None,
    }
}

fn is_control(register: SysReg) -> bool {
    matches!(register, SysReg::CNTV_CTL_EL0 | SysReg::CNTP_CTL_EL0)
}

/// A timer's CTL or TVAL register.
pub(crate) fn read(vcpu: &Vcpu, register: SysReg, now: u64) -> Option<u64> {
    let timer = timer(register)?;
    let deadline = timer.deadline.get(vcpu);
    if !is_control(register) {
        // How far it is to the deadline, or since then: 32 bits with a sign, and zeros above.
        return Some(deadline.wrapping_sub(now) & 0xffff_ffff);
    }
    let control = timer.control.get(vcpu);
    let met = control & ENABLE != 0 && deadline <= now;
    Some(control | if met { MET } else { 0 })
}

/// The same for a write; [`update`] has to follow.
pub(crate) fn write(vcpu: &mut Vcpu, register: SysReg, value: u64, now: u64) -> Option<()> {
    let timer = timer(register)?;
    if is_control(register) {
        timer.control.set(vcpu, value & (ENABLE | MASKED));
    } else {
        let ahead = i64::from(value as i32);
        timer.deadline.set(vcpu, now.wrapping_add_signed(ahead));
    }
    Some(())
}

/// `Shown::cntvct_mul` for a counter of `counter_hz` over a time-stamp counter of `tsc_hz`, which is
/// the faster one. The rate it gives is right to one part in 2^32 * `counter_hz` / `tsc_hz`.
#[must_use]
pub const fn scale(counter_hz: u64, tsc_hz: u64) -> u64 {
    (((counter_hz as u128) << 32) / tsc_hz as u128) as u64
}

/// The counter when the time-stamp counter is `tsc`.
#[must_use]
pub const fn count(shown: &Shown, tsc: u64) -> u64 {
    let scaled = (tsc as u128 * shown.cntvct_mul as u128) >> 32;
    (scaled as u64).wrapping_add(shown.cntvct_offset)
}

/// The first value of the time-stamp counter at which the counter has got to `count`; `u64::MAX` if that
/// is never.
#[must_use]
pub fn tsc(shown: &Shown, count: u64) -> u64 {
    let Some(scaled) = count.checked_sub(shown.cntvct_offset) else {
        // Before it started, or, as offsets may be negative, the other way round.
        return if (shown.cntvct_offset as i64) < 0 {
            first(shown, count.wrapping_sub(shown.cntvct_offset))
        } else {
            0
        };
    };
    first(shown, scaled)
}

fn first(shown: &Shown, scaled: u64) -> u64 {
    if shown.cntvct_mul == 0 {
        return u64::MAX;
    }
    let tsc = (u128::from(scaled) << 32).div_ceil(shown.cntvct_mul.into());
    u64::try_from(tsc).unwrap_or(u64::MAX)
}
