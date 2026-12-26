//! The ARM CPU's state between its place in memory and the host's registers.

use state::{Cpu, Flags, Plan, to_arm};
use unit::{FlagsAt, Home, RegisterMap};

use crate::Frame;

/// Every ARM register from the host's, where `map` says it is, and NZCV from where `flags` says.
pub(crate) fn store(cpu: &mut Cpu, frame: &mut Frame, map: &RegisterMap, flags: FlagsAt) {
    for (at, home) in map.x.iter().enumerate() {
        if let Home::Reg(register) = *home {
            *general(cpu, at) = frame.gpr[usize::from(register)];
        }
    }
    for (value, home) in cpu.v.iter_mut().zip(&map.v) {
        if let Home::Reg(register) = *home {
            *value = frame.v[usize::from(register)];
        }
    }
    if flags != FlagsAt::Saved {
        cpu.flags = Flags::from_arm(to_arm(flags, cpu.flags, frame.eflags));
    }
    cpu.fpsr |= fpsr(frame.mxcsr);
    frame.mxcsr &= !MXCSR_FLAGS;
}

/// The host registers from the ARM CPU's, where `map` says. The others and EFLAGS stay.
pub(crate) fn load(frame: &mut Frame, cpu: &mut Cpu, map: &RegisterMap) {
    for (at, home) in map.x.iter().enumerate() {
        if let Home::Reg(register) = *home {
            frame.gpr[usize::from(register)] = *general(cpu, at);
        }
    }
    for (value, home) in cpu.v.iter().zip(&map.v) {
        if let Home::Reg(register) = *home {
            frame.v[usize::from(register)] = *value;
        }
    }
    frame.mxcsr = mxcsr(cpu.fpcr);
}

/// The frame a unit is entered with.
pub(crate) fn enter(frame: &mut Frame, cpu: &mut Cpu, plan: &Plan, host: u64) {
    load(frame, cpu, &plan.map);
    frame.eflags = Frame::RESET.eflags;
    frame.rip = host;
}

/// X0 to X30, then SP, as [`RegisterMap::x`] counts them.
fn general(cpu: &mut Cpu, at: usize) -> &mut u64 {
    cpu.x.get_mut(at).unwrap_or(&mut cpu.sp)
}

/// The exceptions that happened.
const MXCSR_FLAGS: u64 = 0x3f;

/// MXCSR for an FPCR: its rounding and flushing, all exceptions masked and none noted.
fn mxcsr(fpcr: u32) -> u64 {
    let rounding = match fpcr >> 22 & 3 {
        0 => 0,
        // Up and down have each other's number.
        1 => 2,
        2 => 1,
        _ => 3,
    };
    // Results and operands.
    let flush = if fpcr & 1 << 24 != 0 {
        1 << 15 | 1 << 6
    } else {
        0
    };
    0x1f80 | rounding << 13 | flush
}

/// FPSR's cumulative bits for the exceptions in MXCSR.
///
/// "Denormal operand" has none: ARM's Input Denormal says that such an operand was taken for zero,
/// which is when x86 does not report it.
fn fpsr(mxcsr: u64) -> u32 {
    // Invalid is bit 0 in both. Division by zero, overflow, underflow and inexact are one bit lower.
    (mxcsr & 1 | mxcsr >> 1 & 0x1e) as u32
}

#[cfg(test)]
mod tests {
    use state::Features;

    use super::*;

    #[test]
    fn what_is_loaded_is_stored_back() {
        for plan in [Features::default(), Features::AVX512].map(Plan::new) {
            let mut cpu = Cpu::RESET;
            (0..).zip(&mut cpu.x).for_each(|(at, x)| *x = 100 + at);
            cpu.sp = 7;
            (0..)
                .zip(&mut cpu.v)
                .for_each(|(at, v)| *v = [200 + at, 300 + at]);
            let mut frame = Frame::RESET;
            let before = cpu.clone();
            enter(&mut frame, &mut cpu, &plan, 0);
            for (at, home) in plan.map.x.iter().enumerate() {
                if let Home::Reg(_) = home {
                    *general(&mut cpu, at) = 0;
                }
            }
            for (v, home) in cpu.v.iter_mut().zip(&plan.map.v) {
                if let Home::Reg(_) = home {
                    *v = [0; 2];
                }
            }
            store(&mut cpu, &mut frame, &plan.map, FlagsAt::Saved);
            assert_eq!((cpu.x, cpu.sp, cpu.v), (before.x, before.sp, before.v));
        }
    }

    #[test]
    fn rounding_and_flushing_follow_fpcr() {
        assert_eq!(mxcsr(0), 0x1f80);
        assert_eq!(mxcsr(1 << 22) >> 13 & 3, 2, "towards plus infinity");
        assert_eq!(mxcsr(2 << 22) >> 13 & 3, 1, "towards minus infinity");
        assert_eq!(mxcsr(3 << 22) >> 13 & 3, 3, "towards zero");
        assert_eq!(mxcsr(1 << 24), 0x1f80 | 0x8040);
    }

    #[test]
    fn exceptions_gather_in_fpsr_and_are_counted_once() {
        let mut cpu = Cpu::RESET;
        cpu.fpsr = 1 << 3;
        let plan = Plan::new(Features::default());
        let mut frame = Frame::RESET;
        frame.mxcsr |= 1 << 2 | 1 << 5;
        store(&mut cpu, &mut frame, &plan.map, FlagsAt::Saved);
        assert_eq!(cpu.fpsr, 1 << 3 | 1 << 1 | 1 << 4);
        assert_eq!(frame.mxcsr, Frame::RESET.mxcsr);
    }

    #[test]
    fn each_exception_has_its_bit_but_a_denormal_operand_has_none() {
        // Invalid, denormal operand, division by zero, overflow, underflow, inexact.
        let bits = [1, 0, 1 << 1, 1 << 2, 1 << 3, 1 << 4];
        for (at, bit) in (0..).zip(bits) {
            assert_eq!(fpsr(0x1f80 | 1 << at), bit, "MXCSR's bit {at}");
        }
    }

    #[test]
    fn flags_come_from_where_the_row_says() {
        let plan = Plan::new(Features::default());
        let mut cpu = Cpu::RESET;
        let mut frame = Frame::RESET;
        frame.eflags |= 1 << 6;
        store(&mut cpu, &mut frame, &plan.map, FlagsAt::Saved);
        assert_eq!(to_arm(FlagsAt::Saved, cpu.flags, 0), 0);
        store(&mut cpu, &mut frame, &plan.map, FlagsAt::Borrow);
        assert_eq!(to_arm(FlagsAt::Saved, cpu.flags, 0), 0b0110 << 28);
    }
}
