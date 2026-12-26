//! Interrupts: whether one is taken now.
//!
//! The interrupt controller says what waits, with its priority mask and the priority that runs taken
//! into account; PSTATE's I and F say whether the vCPU lets it in. `gic`'s docs have the protocol by
//! which no interrupt is missed. The flag it calls *look* is [`LOOK`].

use gic::{Kicks, Signal};
use state::Vcpu;

use crate::exception::enter;
use crate::place::{Place, psr};
use crate::{Machine, timer};

/// In `private.pending`: the interrupt controller may have something for this vCPU. Whoever is kicked
/// sets it. They are the bits of PSTATE that can keep both kinds out, so that whoever writes those sees at
/// once whether one is let in.
pub const LOOK: u32 = (psr::I | psr::F) as u32;

/// The offset of each kind of interrupt among four vectors.
const IRQ: u64 = 0x80;
const FIQ: u64 = 0x100;

/// Takes the vCPU's own bit out of `kicks`, as its [`LOOK`], and leaves the others.
pub(crate) fn kicked(vcpu: &mut Vcpu, number: usize, kicks: Kicks) -> Kicks {
    if kicks.contains(number) {
        vcpu.private.pending |= LOOK;
    }
    Kicks(kicks.0 & !(1 << number))
}

/// Whether [`interrupt()`] could have something to do. It is cheap, and to be asked after every call that
/// may let interrupts in, so after all of this crate's.
#[must_use]
pub fn due(vcpu: &Vcpu) -> bool {
    vcpu.private.pending & LOOK & !(Place::Pstate.get(vcpu) as u32) != 0
}

/// Takes the interrupt that waits, if there is one and it is let in. Then the vCPU goes on at the
/// address given. `cpu.pc` is that of the next instruction, whose registers are all there.
#[must_use]
pub fn interrupt(vcpu: &mut Vcpu, machine: &Machine<'_>) -> Option<u64> {
    if !due(vcpu) {
        return None;
    }
    let (mask, vector) = match ask(vcpu, machine)? {
        Signal::Irq => (psr::I, IRQ),
        Signal::Fiq => (psr::F, FIQ),
        Signal::Wake => return None,
    };
    if Place::Pstate.get(vcpu) & mask != 0 {
        return None;
    }
    let from = vcpu.cpu.pc;
    Some(enter(vcpu, vector, from))
}

/// Whether something waits that ends a `wfi`, whether or not it is let in. To be asked again after
/// every kick, and after [`timer::update`] at the deadline.
#[must_use]
pub fn wakes(vcpu: &mut Vcpu, machine: &Machine<'_>) -> bool {
    let _ = timer::update(vcpu, machine);
    vcpu.private.pending & LOOK != 0 && ask(vcpu, machine).is_some()
}

fn ask(vcpu: &mut Vcpu, machine: &Machine<'_>) -> Option<Signal> {
    vcpu.private.pending &= !LOOK;
    let signal = machine.gic.signal(machine.number)?;
    vcpu.private.pending |= LOOK;
    Some(signal)
}
