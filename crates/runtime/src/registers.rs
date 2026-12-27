//! The ARM CPU's state between its place in memory and the host's registers.

use cache::Origin;
use state::{ARITHMETIC, Cpu, Flags, Plan, to_arm, to_eflags};
use unit::{FlagsAt, Home, RegisterMap};

use crate::Frame;

/// Every ARM register from the host's, where `map` says it is, and NZCV from where `flags` says.
pub(crate) fn store(cpu: &mut Cpu, frame: &mut Frame, map: &RegisterMap, flags: FlagsAt) {
    let smallest = |register: u8| -> u8 {
        let bytes = frame.v[usize::from(register)].map(u64::to_le_bytes);
        bytes.as_flattened().iter().copied().fold(u8::MAX, u8::min)
    };
    store_general(cpu, &frame.gpr, map);
    for (at, home) in map.x.iter().enumerate() {
        if let Home::Smallest(register) = *home {
            *general(cpu, at) = smallest(register).into();
        }
    }
    for (value, home) in cpu.v.iter_mut().zip(&map.v) {
        match *home {
            Home::Reg(register) => *value = frame.v[usize::from(register)],
            Home::Smallest(register) => *value = [smallest(register).into(), 0],
            Home::Slot => {}
        }
    }
    store_flags(cpu, flags, frame.eflags);
    // One that is not masked did not happen to an instruction that was done.
    cpu.fpsr |= fpsr(frame.mxcsr & frame.mxcsr >> MXCSR_MASKS);
    frame.mxcsr &= !MXCSR_FLAGS;
}

fn store_general(cpu: &mut Cpu, gpr: &[u64; 16], map: &RegisterMap) {
    for (at, home) in map.x.iter().enumerate() {
        if let Home::Reg(register) = *home {
            *general(cpu, at) = gpr[usize::from(register)];
        }
    }
}

fn store_flags(cpu: &mut Cpu, flags: FlagsAt, eflags: u64) {
    if flags != FlagsAt::Saved {
        cpu.flags = Flags::from_arm(to_arm(flags, cpu.flags, eflags));
    }
}

/// Where the general registers and NZCV are at the start of a unit's row, short, for a host that takes an exception by itself
/// with the vector registers still in the CPU.
#[derive(Clone, Copy, Debug)]
pub struct Homes {
    /// The ARM register that each of the host's has, or [`Homes::NONE`].
    general: [u8; 16],
    flags: FlagsAt,
}

impl Homes {
    const NONE: u8 = u8::MAX;

    /// `None`: the vector registers are not where units meet.
    #[must_use]
    pub fn of(origin: &Origin, plan: &Plan) -> Option<Homes> {
        let map = origin.map.as_ref().unwrap_or(&plan.map);
        let mut general = [Homes::NONE; 16];
        for (arm, home) in (0..).zip(&map.x) {
            match *home {
                Home::Reg(host) => general[usize::from(host)] = arm,
                Home::Slot => {}
                Home::Smallest(_) => return None,
            }
        }
        (map.v == plan.map.v).then_some(Homes {
            general,
            flags: origin.row.flags,
        })
    }

    /// The ARM CPU's state there, by the general registers and EFLAGS, but for PC and what floating point has noted in MXCSR.
    /// It can be done again, here or by the runtime, from the same registers.
    pub fn take(&self, cpu: &mut Cpu, gpr: &[u64; 16], eflags: u64) {
        for (&arm, value) in self.general.iter().zip(gpr) {
            if arm != Homes::NONE {
                *general(cpu, arm.into()) = *value;
            }
        }
        store_flags(cpu, self.flags, eflags);
    }
}

/// The other half of [`Homes::take`]: the general registers to go to a unit with.
pub fn give(gpr: &mut [u64; 16], cpu: &mut Cpu, plan: &Plan) {
    for (arm, host) in plan.general {
        gpr[usize::from(host)] = *general(cpu, arm.into());
    }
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

/// EFLAGS from the ARM CPU's flags, as a row with `flags` expects them. False: that can't be told.
///
/// Where the row has them in memory, EFLAGS stay: the code may have loaded the same flags there and go
/// on with them.
pub(crate) fn load_flags(frame: &mut Frame, cpu: &Cpu, flags: FlagsAt) -> bool {
    match flags {
        FlagsAt::Saved => return true,
        FlagsAt::SavedAnd(_) => return false,
        _ => {}
    }
    let nzcv = to_arm(FlagsAt::Saved, cpu.flags, 0);
    frame.eflags = frame.eflags & !ARITHMETIC | to_eflags(flags, nzcv);
    true
}

/// Whether EFLAGS can have the ARM CPU's flags as a row with `flags` expects them. A program may have changed them since the row was
/// left, to some that its instruction never makes.
pub(crate) fn has_flags(cpu: &Cpu, flags: FlagsAt) -> bool {
    let nzcv = to_arm(FlagsAt::Saved, cpu.flags, 0);
    match flags {
        FlagsAt::Saved => true,
        FlagsAt::SavedAnd(_) => false,
        _ => to_arm(flags, cpu.flags, to_eflags(flags, nzcv)) == nzcv,
    }
}

/// The frame a unit is entered with.
pub(crate) fn enter(frame: &mut Frame, cpu: &mut Cpu, plan: &Plan, host: u64) {
    load(frame, cpu, &plan.map);
    frame.eflags = Frame::RESET.eflags;
    frame.rip = host;
}

/// The same in the middle of it, for a row that says so and whose flags [`has_flags`] is true of.
pub(crate) fn enter_row(frame: &mut Frame, cpu: &mut Cpu, plan: &Plan, row: &Origin) {
    load(frame, cpu, row.map.as_ref().unwrap_or(&plan.map));
    frame.eflags = Frame::RESET.eflags;
    load_flags(frame, cpu, row.row.flags);
    frame.rip = row.start;
}

/// X0 to X30, then SP, as [`RegisterMap::x`] counts them.
fn general(cpu: &mut Cpu, at: usize) -> &mut u64 {
    cpu.x.get_mut(at).unwrap_or(&mut cpu.sp)
}

/// The exceptions that happened.
const MXCSR_FLAGS: u64 = 0x3f;
/// How far above them the bits are that mask them.
const MXCSR_MASKS: u32 = 7;

/// MXCSR for an FPCR: its rounding, no exception noted, and all masked but those after which x86's
/// answer is not ARM's. These lead to [`crate::Left::Float`].
///
/// An invalid operation gives another NaN than ARM's. With FPCR.FZ set, ARM takes denormal operands
/// and results for zero, as x86's own modes for that do; but they round a result before they look
/// whether it is denormal, and tell of all this otherwise in their flags. So those modes stay off, and
/// what they are for is trapped. That includes a division by zero, which x86 finds before the denormal
/// number that is divided.
fn mxcsr(fpcr: u32) -> u64 {
    let rounding = match fpcr >> 22 & 3 {
        0 => 0,
        // Up and down have each other's number.
        1 => 2,
        2 => 1,
        _ => 3,
    };
    // Invalid, denormal operand, division by zero, overflow, underflow, inexact.
    let masked = if fpcr & 1 << 24 != 0 {
        0b10_1000
    } else {
        0b11_1110
    };
    masked << MXCSR_MASKS | rounding << 13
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
    use unit::HostFlags;

    use super::*;

    #[test]
    fn what_no_register_holds_is_worked_out() {
        let mut map = Plan::new(Features::default()).map;
        let mut frame = Frame::RESET;
        (map.v[3], frame.v[7]) = (Home::Reg(7), [0x0908_0706_0504_0302, 0xffff_ffff_ffff_ffff]);
        (map.x[2], map.v[1]) = (Home::Smallest(7), Home::Smallest(7));
        let mut cpu = Cpu::RESET;
        store(&mut cpu, &mut frame, &map, FlagsAt::Saved);
        assert_eq!((cpu.x[2], cpu.v[1]), (2, [2, 0]));
    }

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
    fn rounding_and_what_is_masked_follow_fpcr() {
        assert_eq!(mxcsr(0), 0x1f00, "invalid operations trap");
        assert_eq!(mxcsr(1 << 22) >> 13 & 3, 2, "towards plus infinity");
        assert_eq!(mxcsr(2 << 22) >> 13 & 3, 1, "towards minus infinity");
        assert_eq!(mxcsr(3 << 22) >> 13 & 3, 3, "towards zero");
        assert_eq!(
            mxcsr(1 << 24),
            0x1400,
            "all that denormal numbers can cause"
        );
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
    fn an_exception_that_trapped_is_not_counted() {
        let mut cpu = Cpu::RESET;
        let plan = Plan::new(Features::default());
        let mut frame = Frame::RESET;
        frame.mxcsr = mxcsr(0) | 1 << 0 | 1 << 5;
        store(&mut cpu, &mut frame, &plan.map, FlagsAt::Saved);
        assert_eq!(cpu.fpsr, 1 << 4);
    }

    #[test]
    fn flags_go_where_the_row_says() {
        let mut frame = Frame::RESET;
        frame.eflags |= 1 << 0 | 1 << 11;
        let mut cpu = Cpu::RESET;
        cpu.flags = Flags::from_arm(0b0110 << 28);
        assert!(load_flags(&mut frame, &cpu, FlagsAt::Borrow));
        let borrow = Frame::RESET.eflags | 1 << 6;
        assert_eq!(frame.eflags, borrow);
        cpu.flags = Flags::CLEAR;
        assert!(load_flags(&mut frame, &cpu, FlagsAt::Saved));
        assert_eq!(frame.eflags, borrow, "a unit may still read them");
        assert!(!load_flags(
            &mut frame,
            &cpu,
            FlagsAt::SavedAnd(HostFlags(1))
        ));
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

    #[test]
    fn flags_that_a_row_can_not_have_keep_a_vcpu_out_of_it() {
        let compared = FlagsAt::FpCompare { swapped: false };
        // N alone is less, Z and C equal, C greater, and C and V unordered.
        for (nzcv, [logic, compare]) in [
            (0b0000, [true, false]),
            (0b0100, [true, false]),
            (0b1000, [true, true]),
            (0b0110, [false, true]),
            (0b0010, [false, true]),
            (0b0011, [false, true]),
            (0b1111, [false, false]),
        ] {
            let mut cpu = Cpu::RESET;
            cpu.flags = Flags::from_arm(nzcv << 28);
            for at in [FlagsAt::Saved, FlagsAt::Borrow, FlagsAt::Carry] {
                assert!(has_flags(&cpu, at), "{nzcv:04b} as {at:?}");
            }
            assert_eq!(has_flags(&cpu, FlagsAt::Logic), logic, "{nzcv:04b}");
            assert_eq!(has_flags(&cpu, compared), compare, "{nzcv:04b}");
            assert!(!has_flags(&cpu, FlagsAt::SavedAnd(HostFlags(1))));
        }
    }
}
