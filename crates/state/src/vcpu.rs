//! One virtual CPU in memory.

use core::array::from_fn;
use core::sync::atomic::{AtomicU8, Ordering::SeqCst};

use unit::{Ctx, SpaceId};

use crate::Flags;

/// How far into [`Cpu`] the state register points, so that the flags and all of X0 to X30 are one byte of
/// displacement away.
pub const BIAS: usize = 128;

/// How many registers of its own a host keeps for each virtual CPU, in [`Private::regs`].
pub const HOST_REGS: usize = 256;

/// Three parts at fixed distances, so that the state register reaches all of them in ring 0. The
/// virtual CPUs lie one after the other in guest-physical memory.
#[derive(Clone, Debug)]
#[repr(C)]
pub struct Vcpu {
    pub cpu: Cpu,
    pub shown: Shown,
    pub private: Private,
}

/// The only part ring 3 can write.
#[derive(Clone, Debug)]
#[repr(C, align(4096))]
pub struct Cpu {
    /// Units store them more often than any register.
    pub flags: Flags,
    pub x: [u64; 31],
    /// The stack pointer in use. It is nearly always in a register of the host.
    pub sp: u64,
    /// Valid outside translated code only. It has what follows at a multiple of 16.
    pub pc: u64,
    /// Each register's low half first.
    pub v: [[u64; 2]; 32],
    /// FPSR.QC is set if any bit here is: a saturating instruction adds what differs from the exact
    /// result, with neither a branch nor a flag.
    pub qc: [u64; 2],
    /// Room for the inside of one ARM instruction.
    pub scratch: [u64; 8],
    pub tpidr_el0: u64,
    pub fpcr: u32,
    /// But for QC, which is in `qc`: [`Cpu::fpsr`] and [`Cpu::set_fpsr`] know both.
    pub fpsr: u32,
    /// The address of the last load-exclusive, and what it read. No instruction is that far up, so
    /// `u64::MAX` is a monitor that is open.
    pub excl_addr: u64,
    pub excl_val: [u64; 2],
    /// PSTATE.DIT at EL0, as `MRS` has it: units write it, and at EL1 another place has it.
    pub dit: u64,
}

/// Ring 3 can only read it.
#[derive(Clone, Debug, Default)]
#[repr(C, align(4096))]
pub struct Shown {
    /// The address of the program's own lookup table, for ring 3; those for ring 0 are in [`Private`].
    pub lookup: u64,
    pub lookup_mask: u64,
    /// That of its region, which the region's units look into.
    pub second: u64,
    pub second_mask: u64,
    pub parts: Parts,
    pub tpidrro_el0: u64,
    /// The virtual counter is the time stamp counter times `cntvct_mul`, shifted down by 32, plus this.
    pub cntvct_offset: u64,
    pub cntvct_mul: u64,
}

/// For each [part](unit::SpaceId::part) of the low half, whether the tables of the program that the vCPU runs lead to
/// that of its region there. Only then may code of the region there be entered, and each way to it from elsewhere looks
/// here first. Another vCPU may take one back.
#[derive(Debug)]
#[repr(transparent)]
pub struct Parts(pub [AtomicU8; Parts::COUNT]);

impl Parts {
    pub const COUNT: usize = 1 << u8::BITS;
    #[must_use]
    pub const fn none() -> Parts {
        Parts([const { AtomicU8::new(0) }; Parts::COUNT])
    }

    /// Whether this vCPU may enter the region's code at an address now, once it has asked its host for the space. Whoever
    /// looks for such code without a walk of the ARM tables asks here (docs/interfaces.md, section 9, rule 10).
    #[must_use]
    pub fn has(&self, va: u64) -> bool {
        self.0[usize::from(SpaceId::part(va))].load(SeqCst) != 0
    }
}

impl Default for Parts {
    fn default() -> Parts {
        Parts::none()
    }
}

impl Clone for Parts {
    fn clone(&self) -> Parts {
        Parts(from_fn(|n| AtomicU8::new(self.0[n].load(SeqCst))))
    }
}

/// Ring 3 has no address for it.
#[derive(Clone, Debug)]
#[repr(C, align(4096))]
pub struct Private {
    pub ctx: Ctx,
    /// Work for the next entry into the runtime.
    pub pending: u32,
    /// PSTATE.PAN, 0 or 1. EFLAGS.AC follows it.
    pub pan: u64,
    /// The address of ring 0's current lookup table, and the second.
    pub lookup: u64,
    pub lookup_mask: u64,
    pub second: u64,
    pub second_mask: u64,
    pub tpidr_el1: u64,
    /// Units do LDTR and STTR of addresses below it: 0, or the end of the low half. The others go by hand.
    pub low_end: u64,
    /// Not 0 while the vCPU has asked for maintenance that a DSB has to finish: such a DSB leaves the unit.
    pub unfinished: u64,
    /// The page of 4 KiB that EL1's last `IC IVAU` was for, by its address, or [`Private::NO_PAGE`] once a DSB
    /// has finished it or the page tables are others. Units pass by the next ones for that page.
    pub recalled: u64,
    /// The code that EL1 runs, or its lookup table, may be of one space alone. Then EL1 is in the space that its
    /// registers name, and otherwise any will do. The runtime writes it, and nobody has another note of it:
    /// a host with one of its own once left EL1 in one space with the table of another.
    pub own_code: bool,
    /// 1 while units of EL1 may write TTBR0_EL1 and TTBR1_EL1 without telling the host, if PAN is
    /// set as well: then nothing they do reaches the low half before the host is asked. Else 0.
    pub may_switch: u64,
    /// 1 from such a write on, until the host has seen to it: the CPU's tables are those of before.
    pub switched: u64,
    /// For EL0 and EL1: whether code of that level can be entered without the runtime.
    pub ready: [Ready; 2],
    /// The host's own, numbered as it likes.
    pub regs: [u64; HOST_REGS],
}

/// What a host needs to go to code of a level by itself: its lookup table is current, and this is its return
/// stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Ready {
    /// What the table's code depends on.
    pub ctx: Ctx,
    /// `rsp`, or 0: only the runtime may enter code of this level.
    pub returns: u64,
}

impl Private {
    /// Is no page's address.
    pub const NO_PAGE: u64 = 1;
}

impl Ready {
    pub const NOT: Ready = Ready {
        ctx: Ctx(0),
        returns: 0,
    };
}

impl Vcpu {
    /// All registers zero, no lookup table, and nothing reserved for an exclusive store.
    #[expect(
        clippy::declare_interior_mutable_const,
        reason = "each use is a vCPU of its own"
    )]
    pub const RESET: Vcpu = Vcpu {
        cpu: Cpu::RESET,
        shown: Shown {
            lookup: 0,
            lookup_mask: 0,
            second: 0,
            second_mask: 0,
            parts: Parts::none(),
            tpidrro_el0: 0,
            cntvct_offset: 0,
            cntvct_mul: 0,
        },
        private: Private {
            ctx: Ctx(0),
            pending: 0,
            pan: 0,
            lookup: 0,
            lookup_mask: 0,
            second: 0,
            second_mask: 0,
            tpidr_el1: 0,
            low_end: 0,
            unfinished: 0,
            recalled: Private::NO_PAGE,
            own_code: false,
            may_switch: 0,
            switched: 0,
            ready: [Ready::NOT; 2],
            regs: [0; HOST_REGS],
        },
    };
}

impl Cpu {
    /// All registers zero, and nothing reserved for an exclusive store.
    pub const RESET: Cpu = Cpu {
        flags: Flags::CLEAR,
        x: [0; 31],
        sp: 0,
        pc: 0,
        v: [[0; 2]; 32],
        qc: [0; 2],
        scratch: [0; 8],
        tpidr_el0: 0,
        fpcr: 0,
        fpsr: 0,
        excl_addr: u64::MAX,
        excl_val: [0; 2],
        dit: 0,
    };

    /// FPSR.QC: something saturated.
    pub const QC: u32 = 1 << 27;
    /// All that FPSR has.
    pub const FPSR_BITS: u32 = Cpu::QC | 0x9f;
    /// All but those that trap exceptions, which read as 0, as the architecture allows.
    pub const FPCR_BITS: u32 = 0x07ff_0000;

    /// FPSR, as an ARM program reads it.
    #[must_use]
    pub const fn fpsr(&self) -> u32 {
        let [low, high] = self.qc;
        let qc = if low | high != 0 { Cpu::QC } else { 0 };
        self.fpsr & !Cpu::QC | qc
    }

    /// Writes all of FPSR.
    pub const fn set_fpsr(&mut self, value: u32) {
        self.fpsr = value & Cpu::FPSR_BITS & !Cpu::QC;
        self.qc = [(value & Cpu::QC) as u64, 0];
    }

    /// Writes FPCR.
    pub const fn set_fpcr(&mut self, value: u32) {
        self.fpcr = value & Cpu::FPCR_BITS;
    }

    /// What translated code depends on in FPCR. Its rounding is no part of that: MXCSR has it.
    #[must_use]
    pub const fn float_ctx(&self) -> Ctx {
        const FZ16: u32 = 1 << 19;
        const FZ: u32 = 1 << 24;
        const DN: u32 = 1 << 25;
        const AHP: u32 = 1 << 26;
        let mut ctx = Ctx(0);
        if self.fpcr & FZ != 0 {
            ctx = ctx.with(Ctx::FP_FLUSH);
        }
        if self.fpcr & DN != 0 {
            ctx = ctx.with(Ctx::FP_ONE_NAN);
        }
        if self.fpcr & (FZ16 | AHP) != 0 {
            ctx = ctx.with(Ctx::FP_HALF);
        }
        ctx
    }
}

#[cfg(test)]
mod tests {
    use core::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn flags_and_general_registers_are_one_byte_of_displacement_away() {
        let x = offset_of!(Cpu, x);
        for at in [offset_of!(Cpu, flags), x, x + 30 * 8] {
            assert!(i8::try_from(at as i64 - BIAS as i64).is_ok(), "{at}");
        }
        assert_eq!(offset_of!(Cpu, sp), offset_of!(Cpu, x) + 31 * 8);
    }

    #[test]
    fn vectors_can_be_loaded_aligned() {
        for at in [
            offset_of!(Cpu, v),
            offset_of!(Cpu, qc),
            offset_of!(Cpu, scratch),
        ] {
            assert_eq!(at % 16, 0);
        }
    }

    #[test]
    fn any_bit_of_qc_is_the_one_in_fpsr() {
        let mut cpu = Cpu::RESET;
        cpu.set_fpsr(1 << 27 | 1 << 4);
        assert_eq!(cpu.fpsr(), 1 << 27 | 1 << 4);
        cpu.set_fpsr(1 << 7);
        assert_eq!(cpu.fpsr(), 1 << 7);
        cpu.qc[1] = 1 << 63;
        assert_eq!(cpu.fpsr(), 1 << 27 | 1 << 7);
    }

    #[test]
    fn a_control_register_keeps_the_bits_it_has() {
        let mut cpu = Cpu::RESET;
        cpu.set_fpsr(u32::MAX);
        assert_eq!(cpu.fpsr(), 0x0800_009f);
        cpu.set_fpcr(u32::MAX);
        assert_eq!(cpu.fpcr, 0x07ff_0000);
    }

    #[test]
    fn code_depends_on_how_fpcr_takes_denormal_numbers_and_nans_and_not_on_rounding() {
        let mut cpu = Cpu::RESET;
        for (bit, ctx) in [
            (19, Ctx::FP_HALF),
            (22, Ctx(0)),
            (23, Ctx(0)),
            (24, Ctx::FP_FLUSH),
            (25, Ctx::FP_ONE_NAN),
            (26, Ctx::FP_HALF),
        ] {
            cpu.set_fpcr(1 << bit);
            assert_eq!(cpu.float_ctx(), ctx, "bit {bit}");
        }
    }

    /// Each part is mapped with rights of its own.
    #[test]
    fn the_parts_share_no_page() {
        assert_eq!(size_of::<Cpu>(), 4096);
        assert_eq!(offset_of!(Vcpu, shown), 4096);
        assert_eq!(offset_of!(Vcpu, private), 8192);
        assert_eq!(size_of::<Vcpu>(), 12288);
    }
}
