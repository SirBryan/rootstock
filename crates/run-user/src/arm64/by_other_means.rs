//! What is done in Rust because the CPU has no instruction for it and no stub does it.

use a64::Reg;
use a64_tests::State;
use runtime::{Memory, Undone};
use state::{Cpu, Flags, Vcpu, to_arm};
use unit::FlagsAt;

/// `CLREX`, whatever its number.
pub(crate) fn clears(word: u32) -> bool {
    word & 0xffff_f0ff == 0xd503_305f
}

/// What does the instructions, and remembers the exclusive load that it did last. The CPU knows nothing of
/// that one: an exclusive store that the CPU does itself fails after it, as ARM allows.
pub(crate) struct Hand(Vcpu);

impl Hand {
    pub(crate) const fn new() -> Hand {
        Hand(Vcpu::RESET)
    }

    /// Whether an exclusive load waits for its store.
    pub(crate) fn has_exclusive(&self) -> bool {
        self.0.cpu.excl_addr != u64::MAX
    }

    /// Does `word` on the registers and goes behind it. False, and nothing changed, if nobody can.
    pub(crate) fn operate(&mut self, guest: &mut State, word: u32) -> bool {
        if clears(word) {
            self.0.cpu.excl_addr = u64::MAX;
        } else {
            let mut cpu = load(guest);
            // A program's data addresses have tags, as macOS gives them.
            if !inplace::operate(&mut cpu, true, word) {
                return false;
            }
            store(&cpu, guest);
        }
        guest.pc += 4;
        true
    }

    /// Does the load or store `word`, whose address is not aligned enough for this CPU, and goes behind it.
    ///
    /// # Errors
    /// Why it can't be done. Then no register has changed.
    pub(crate) fn access(
        &mut self,
        guest: &mut State,
        word: u32,
        memory: &mut dyn Memory,
    ) -> Result<(), Undone> {
        let before = &self.0.cpu;
        self.0.cpu = Cpu {
            excl_addr: before.excl_addr,
            excl_val: before.excl_val,
            ..load(guest)
        };
        by_hand::access(&mut self.0, word, memory)?;
        store(&self.0.cpu, guest);
        guest.pc += 4;
        Ok(())
    }
}

/// A general register's value; ZR's is 0.
pub(crate) fn get(guest: &State, register: Reg) -> u64 {
    match register {
        Reg::SP => guest.sp,
        _ => guest.x.get(usize::from(register.0)).copied().unwrap_or(0),
    }
}

pub(crate) fn set(guest: &mut State, register: Reg, value: u64) {
    if let Some(x) = guest.x.get_mut(usize::from(register.0)) {
        *x = value;
    }
}

fn load(guest: &State) -> Cpu {
    let mut cpu = Vcpu::RESET.cpu;
    (cpu.x, cpu.sp, cpu.pc) = (guest.x, guest.sp, guest.pc);
    cpu.v = guest.v.map(|v| [v as u64, (v >> 64) as u64]);
    cpu.flags = Flags::from_arm(guest.nzcv);
    cpu.fpcr = guest.fpcr;
    cpu.set_fpsr(guest.fpsr);
    cpu
}

fn store(cpu: &Cpu, guest: &mut State) {
    *guest = State {
        x: cpu.x,
        sp: cpu.sp,
        pc: cpu.pc,
        nzcv: to_arm(FlagsAt::Saved, cpu.flags, 0),
        v: cpu
            .v
            .map(|[low, high]| u128::from(high) << 64 | u128::from(low)),
        fpcr: cpu.fpcr,
        fpsr: cpu.fpsr(),
    };
}
