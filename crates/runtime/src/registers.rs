//! The ARM CPU's state between its place in memory and the host's registers.

use cache::Origin;
use state::{ARITHMETIC, Cpu, Flags, Plan, to_arm, to_eflags};
use unit::{FlagsAt, Home, RegisterMap};

use crate::Frame;

/// A [`RegisterMap`] as what there is to copy, in few instructions: every way out of a unit does it, and most ways back in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Moves {
    /// An ARM register, by its place in [`RegisterMap::x`] or [`RegisterMap::v`], and the host's that has it. The general
    /// ones come first, then the vector ones, then what is [`Home::Smallest`], where [`VECTOR`] says of the ARM register
    /// that it is one.
    pairs: [(u8, u8); 64],
    /// Where the vector ones begin, where they end, and where all end.
    ends: [u8; 3],
}

const VECTOR: u8 = 32;

impl Moves {
    pub(crate) fn of(map: &RegisterMap) -> Moves {
        let (mut pairs, mut count) = ([(0, 0); 64], 0);
        let mut put = |arm, host| {
            pairs[usize::from(count)] = (arm, host);
            count += 1;
            count
        };
        let mut ends = [0; 3];
        for (end, homes) in ends.iter_mut().zip([&map.x, &map.v]) {
            for (arm, home) in (0..).zip(homes) {
                if let Home::Reg(host) = *home {
                    *end = put(arm, host);
                }
            }
        }
        ends[1] = ends[1].max(ends[0]);
        ends[2] = ends[1];
        for (kind, homes) in [(0, &map.x), (VECTOR, &map.v)] {
            for (arm, home) in (kind..).zip(homes) {
                if let Home::Smallest(host) = *home {
                    ends[2] = put(arm, host);
                }
            }
        }
        Moves { pairs, ends }
    }

    /// Those of the general registers, of the vector registers, and what is the smallest byte of one.
    fn parts(&self) -> [&[(u8, u8)]; 3] {
        let [general, vector, all] = self.ends.map(usize::from);
        [
            &self.pairs[..general],
            &self.pairs[general..vector],
            &self.pairs[vector..all],
        ]
    }

    /// Every ARM register from the host's, and NZCV from where `flags` says.
    pub(crate) fn store(&self, cpu: &mut Cpu, frame: &mut Frame, flags: FlagsAt) {
        let [x, v, smallest] = self.parts();
        for &(arm, host) in x {
            *general(cpu, arm.into()) = frame.gpr[usize::from(host)];
        }
        for &(arm, host) in v {
            cpu.v[usize::from(arm)] = frame.v[usize::from(host)];
        }
        for &(arm, host) in smallest {
            let bytes = frame.v[usize::from(host)].map(u64::to_le_bytes);
            let value = bytes.as_flattened().iter().copied().fold(u8::MAX, u8::min);
            match arm.checked_sub(VECTOR) {
                Some(arm) => cpu.v[usize::from(arm)] = [value.into(), 0],
                None => *general(cpu, arm.into()) = value.into(),
            }
        }
        store_flags(cpu, flags, frame.eflags);
        // One that is not masked did not happen to an instruction that was done.
        cpu.fpsr |= fpsr(frame.mxcsr & frame.mxcsr >> MXCSR_MASKS);
        frame.mxcsr &= !MXCSR_FLAGS;
    }

    /// The host registers from the ARM CPU's. The others and EFLAGS stay.
    pub(crate) fn load(&self, frame: &mut Frame, cpu: &mut Cpu) {
        let [x, v, _] = self.parts();
        for &(arm, host) in x {
            frame.gpr[usize::from(host)] = *general(cpu, arm.into());
        }
        for &(arm, host) in v {
            frame.v[usize::from(host)] = cpu.v[usize::from(arm)];
        }
        frame.mxcsr = mxcsr(cpu.fpcr, cpu.fpsr);
    }
}

fn store_flags(cpu: &mut Cpu, flags: FlagsAt, eflags: u64) {
    if flags != FlagsAt::Saved {
        cpu.flags = Flags::from_arm(to_arm(flags, cpu.flags, eflags));
    }
}

/// Where the general registers and NZCV are at the start of a unit's row, short, for a host that takes an exception by itself
/// with the vector registers still in the CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

    /// Whether `after` has all where this has it, but for one register.
    fn stays(&self, after: &Homes, but: Option<u8>) -> bool {
        let others = |homes: &Homes| {
            let but = |arm| if Some(arm) == but { Homes::NONE } else { arm };
            homes.general.map(but)
        };
        others(self) == others(after) && self.flags == after.flags
    }

    fn host(&self, arm: u8) -> Option<u8> {
        (0..)
            .zip(self.general)
            .find(|home| home.1 == arm)
            .map(|home| home.0)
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

/// An instruction that somebody does for a vCPU in place of its code, which changes one general register at most: where that finds
/// its registers, and where the vCPU goes on. The others stay where the CPU has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aside {
    before: Homes,
    after: Homes,
    /// The host address behind it.
    pub host: u64,
}

impl Aside {
    /// Of `origin`, whose next row is `behind`, if X`changed` is all that it changes. `None`: more is to be moved.
    #[must_use]
    pub fn of(origin: &Origin, behind: &Origin, changed: Option<u8>, plan: &Plan) -> Option<Aside> {
        let alone = origin.row.len == 1 && behind.pc == origin.pc.wrapping_add(4);
        let (before, after) = (Homes::of(origin, plan)?, Homes::of(behind, plan)?);
        (alone && before.stays(&after, changed)).then_some(Aside {
            before,
            after,
            host: behind.start,
        })
    }

    /// The host's register that has X`arm` before it, or SP for 31. `None`: it is in [`Cpu`].
    #[must_use]
    pub fn from(&self, arm: u8) -> Option<u8> {
        self.before.host(arm)
    }

    /// The one that is to have it behind it.
    #[must_use]
    pub fn to(&self, arm: u8) -> Option<u8> {
        self.after.host(arm)
    }
}

/// The other half of [`Homes::take`]: the general registers to go to a unit with.
pub fn give(gpr: &mut [u64; 16], cpu: &mut Cpu, plan: &Plan) {
    for (arm, host) in plan.general {
        gpr[usize::from(host)] = *general(cpu, arm.into());
    }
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

/// The frame a unit is entered with, by where units meet.
pub(crate) fn enter(frame: &mut Frame, cpu: &mut Cpu, between: &Moves, host: u64) {
    between.load(frame, cpu);
    frame.eflags = Frame::RESET.eflags;
    frame.rip = host;
}

/// The same in the middle of it, by where the registers are there, for a row that says so and whose flags [`has_flags`] is true of.
pub(crate) fn enter_row(frame: &mut Frame, cpu: &mut Cpu, moves: &Moves, row: &Origin) {
    moves.load(frame, cpu);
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
/// Denormal operands are zeros, and denormal results.
const MXCSR_ZERO_OPERANDS: u64 = 1 << 6;
const MXCSR_ZERO_RESULTS: u64 = 1 << 15;

/// MXCSR for an FPCR and an FPSR: the rounding, no exception noted, and all masked but those after which x86's
/// answer is not ARM's. These lead to [`crate::Left::Float`].
///
/// An invalid operation gives another NaN than ARM's. With FPCR.FZ set, ARM takes denormal operands
/// and results for zero, as x86's own modes for that do; but those tell of it otherwise: of an operand not at all, and
/// of a result that it is inexact as well. So what they are for is trapped, until FPSR has the bits: they stay until a
/// program clears them, and from then on there is nothing to tell, and the modes are on. A loop over
/// denormal numbers traps once, and not for each of them. While operands trap, so does a division by zero, which x86
/// finds before the denormal number that is divided.
///
/// The bit for an inexact result has to be there for either mode: an operation on an operand taken for zero can still trap for its
/// result, and x86 has noted that it is inexact before that. Nearly every sum sets it.
///
/// So this goes by FPSR too, and is made anew wherever a program may have written that: [`Moves::load`] is behind all that Rust
/// does, and a unit's own write of FPSR leaves the unit if a mode is on.
///
/// x86 rounds a result before it looks whether it is denormal, in its mode too. Translated code looks for that.
fn mxcsr(fpcr: u32, fpsr: u32) -> u64 {
    const FLUSHES: u32 = 1 << 24;
    const INEXACT: u32 = 1 << 4;
    const MET_DENORMAL: u32 = 1 << 7 | INEXACT;
    const UNDERFLOWED: u32 = 1 << 3 | INEXACT;
    let rounding = match fpcr >> 22 & 3 {
        0 => 0,
        // Up and down have each other's number.
        1 => 2,
        2 => 1,
        _ => 3,
    };
    // Invalid, denormal operand, division by zero, overflow, underflow, inexact.
    let (mut masked, mut modes) = (0b11_1110, 0);
    if fpcr & FLUSHES != 0 {
        if fpsr & MET_DENORMAL == MET_DENORMAL {
            modes |= MXCSR_ZERO_OPERANDS;
        } else {
            masked &= !0b110;
        }
        if fpsr & UNDERFLOWED == UNDERFLOWED {
            modes |= MXCSR_ZERO_RESULTS;
        } else {
            masked &= !0b1_0000;
        }
    }
    masked << MXCSR_MASKS | rounding << 13 | modes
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
    use alloc::vec::Vec;

    use state::Features;
    use unit::HostFlags;

    use super::*;

    fn plans() -> [Plan; 4] {
        let [few, all] = [Features::default(), Features::AVX512];
        [
            Plan::new(few),
            Plan::new(all),
            Plan::for_macos(few),
            Plan::for_macos(all),
        ]
    }

    /// Other bits in every register.
    fn filled(seed: u64) -> (Cpu, Frame) {
        let (mut cpu, mut frame) = (Cpu::RESET, Frame::RESET);
        let mut next = Numbers(seed);
        cpu.x.fill_with(|| next.next());
        cpu.sp = next.next();
        cpu.v.fill_with(|| [next.next(), next.next()]);
        frame.gpr.fill_with(|| next.next());
        frame.v.fill_with(|| [next.next(), next.next()]);
        (cpu, frame)
    }

    #[test]
    fn an_instruction_done_aside_leaves_all_registers_but_its_own_where_they_are() {
        let mut before = Homes {
            general: [Homes::NONE; 16],
            flags: FlagsAt::Saved,
        };
        for (arm, host) in [(0, 7), (1, 6), (19, 12)] {
            before.general[host] = arm;
        }
        assert!(before.stays(&before, None));
        assert!(before.stays(&before, Some(1)));
        // X1 goes to another place, or to memory.
        let mut moved = before;
        moved.general.swap(6, 9);
        assert_eq!((before.host(1), moved.host(1)), (Some(6), Some(9)));
        let mut away = before;
        away.general[6] = Homes::NONE;
        assert_eq!(away.host(1), None);
        for (one, other) in [(before, moved), (before, away), (away, before)] {
            assert!(one.stays(&other, Some(1)));
            assert!(!one.stays(&other, Some(19)));
            assert!(!one.stays(&other, None));
        }
        // X0 and X19 change places, or NZCV gets another one.
        let mut others = before;
        others.general.swap(7, 12);
        assert!(!before.stays(&others, Some(1)));
        let flags = FlagsAt::Logic;
        assert!(!before.stays(&Homes { flags, ..before }, Some(1)));
    }

    /// Different numbers, the same ones for the same start.
    struct Numbers(u64);

    impl Numbers {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mixed = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed ^ mixed >> 27
        }

        /// A map such as a unit may have in the middle, with each register of the host's in it once at most.
        fn map(&mut self) -> RegisterMap {
            let mut homes = |hosts: u8| {
                let mut free: Vec<u8> = (0..hosts).collect();
                core::array::from_fn(|_| {
                    let (kind, which) = (self.next() % 8, self.next() as usize);
                    match kind {
                        0 => Home::Smallest(which as u8 % 32),
                        1..6 if !free.is_empty() => Home::Reg(free.swap_remove(which % free.len())),
                        _ => Home::Slot,
                    }
                })
            };
            RegisterMap {
                x: homes(16),
                v: homes(32),
            }
        }
    }

    /// What a map means, a register at a time.
    fn check(map: &RegisterMap, seed: u64) {
        let smallest = |frame: &Frame, host: u8| -> u64 {
            let bytes = frame.v[usize::from(host)].map(u64::to_le_bytes);
            u64::from(*bytes.as_flattened().iter().min().unwrap())
        };
        let moves = Moves::of(map);
        let (mut cpu, mut frame) = filled(seed);
        let (mut before, held) = (cpu.clone(), frame.clone());
        moves.store(&mut cpu, &mut frame, FlagsAt::Saved);
        for (at, home) in map.x.iter().enumerate() {
            let is = match *home {
                Home::Reg(host) => held.gpr[usize::from(host)],
                Home::Smallest(host) => smallest(&held, host),
                Home::Slot => *general(&mut before, at),
            };
            assert_eq!(*general(&mut cpu, at), is, "X{at} from {home:?}");
        }
        for (at, home) in map.v.iter().enumerate() {
            let is = match *home {
                Home::Reg(host) => held.v[usize::from(host)],
                Home::Smallest(host) => [smallest(&held, host), 0],
                Home::Slot => before.v[at],
            };
            assert_eq!(cpu.v[at], is, "V{at} from {home:?}");
        }

        let (mut cpu, mut frame) = filled(seed + 1);
        let held = frame.clone();
        moves.load(&mut frame, &mut cpu);
        for host in 0..16 {
            let its = map.x.iter().position(|home| *home == Home::Reg(host));
            let host = usize::from(host);
            let is = its.map_or(held.gpr[host], |at| *general(&mut cpu, at));
            assert_eq!(frame.gpr[host], is, "general register {host}");
        }
        for host in 0..32 {
            let its = map.v.iter().position(|home| *home == Home::Reg(host));
            let host = usize::from(host);
            let is = its.map_or(held.v[host], |at| cpu.v[at]);
            assert_eq!(frame.v[host], is, "vector register {host}");
        }
    }

    #[test]
    fn every_register_comes_and_goes_as_the_map_says() {
        for plan in plans() {
            check(&plan.map, 1);
        }
        for home in [Home::Slot, Home::Smallest(31)] {
            let map = RegisterMap {
                x: [home; 32],
                v: [home; 32],
            };
            check(&map, 2);
        }
        let mut numbers = Numbers(3);
        for seed in 0..2000 {
            check(&numbers.map(), seed);
        }
    }

    #[test]
    fn what_no_register_holds_is_worked_out() {
        let mut map = Plan::new(Features::default()).map;
        let mut frame = Frame::RESET;
        (map.v[3], frame.v[7]) = (Home::Reg(7), [0x0908_0706_0504_0302, 0xffff_ffff_ffff_ffff]);
        (map.x[2], map.v[1]) = (Home::Smallest(7), Home::Smallest(7));
        let mut cpu = Cpu::RESET;
        Moves::of(&map).store(&mut cpu, &mut frame, FlagsAt::Saved);
        assert_eq!((cpu.x[2], cpu.v[1]), (2, [2, 0]));
    }

    #[test]
    fn what_is_loaded_is_stored_back() {
        for plan in plans() {
            let mut cpu = Cpu::RESET;
            (0..).zip(&mut cpu.x).for_each(|(at, x)| *x = 100 + at);
            cpu.sp = 7;
            (0..)
                .zip(&mut cpu.v)
                .for_each(|(at, v)| *v = [200 + at, 300 + at]);
            let mut frame = Frame::RESET;
            let before = cpu.clone();
            Moves::of(&plan.map).load(&mut frame, &mut cpu);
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
            Moves::of(&plan.map).store(&mut cpu, &mut frame, FlagsAt::Saved);
            assert_eq!((cpu.x, cpu.sp, cpu.v), (before.x, before.sp, before.v));
        }
    }

    #[test]
    fn rounding_and_what_is_masked_follow_fpcr() {
        assert_eq!(mxcsr(0, 0), 0x1f00, "invalid operations trap");
        assert_eq!(mxcsr(1 << 22, 0) >> 13 & 3, 2, "towards plus infinity");
        assert_eq!(mxcsr(2 << 22, 0) >> 13 & 3, 1, "towards minus infinity");
        assert_eq!(mxcsr(3 << 22, 0) >> 13 & 3, 3, "towards zero");
        assert_eq!(
            mxcsr(1 << 24, 0),
            0x1400,
            "all that denormal numbers can cause"
        );
    }

    #[test]
    fn denormal_numbers_trap_until_fpsr_has_told_of_them() {
        const FZ: u32 = 1 << 24;
        let [operand, underflow, inexact] = [7, 3, 4].map(|bit| 1 << bit);
        let zeros = MXCSR_ZERO_OPERANDS;
        // Underflow is all that still traps, and with it on its own no operand is zero.
        assert_eq!(mxcsr(FZ, operand | inexact), 0x1700 | zeros);
        for told in [operand, underflow, inexact, operand | underflow] {
            assert_eq!(mxcsr(FZ, told), mxcsr(FZ, 0), "{told:#x}");
        }
        let results = mxcsr(FZ, underflow | inexact);
        assert_eq!(results, 0x1c00 | MXCSR_ZERO_RESULTS);
        let both = mxcsr(FZ, operand | underflow | inexact);
        assert_eq!(both, 0x1f00 | zeros | MXCSR_ZERO_RESULTS);
        assert_eq!(mxcsr(0, !0), mxcsr(0, 0), "ARM keeps denormal numbers");
    }

    #[test]
    fn exceptions_gather_in_fpsr_and_are_counted_once() {
        let mut cpu = Cpu::RESET;
        cpu.fpsr = 1 << 3;
        let plan = Plan::new(Features::default());
        let mut frame = Frame::RESET;
        frame.mxcsr |= 1 << 2 | 1 << 5;
        Moves::of(&plan.map).store(&mut cpu, &mut frame, FlagsAt::Saved);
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
        frame.mxcsr = mxcsr(0, 0) | 1 << 0 | 1 << 5;
        Moves::of(&plan.map).store(&mut cpu, &mut frame, FlagsAt::Saved);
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
        Moves::of(&plan.map).store(&mut cpu, &mut frame, FlagsAt::Saved);
        assert_eq!(to_arm(FlagsAt::Saved, cpu.flags, 0), 0);
        Moves::of(&plan.map).store(&mut cpu, &mut frame, FlagsAt::Borrow);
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
