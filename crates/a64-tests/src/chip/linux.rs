//! What Linux gives a signal's handler.

use std::arch::asm;
use std::ffi::{c_int, c_void};
use std::ptr;

use crate::State;

/// The registers of what a signal interrupted.
#[derive(Clone, Copy)]
pub(super) struct Registers {
    x: [u64; 31],
    sp: u64,
    pc: u64,
    pstate: u64,
    vector: Vector,
}

/// `struct fpsimd_context`, behind its head.
#[derive(Clone, Copy)]
#[repr(C)]
struct Vector {
    fpsr: u32,
    fpcr: u32,
    // At a multiple of 8 only.
    v: [[u64; 2]; 32],
}

/// `struct _aarch64_ctx`, which begins each record behind the registers.
#[derive(Clone, Copy)]
#[repr(C)]
struct Head {
    magic: u32,
    bytes: u32,
}
const FPSIMD: u32 = 0x4650_8001;
const ESR: u32 = 0x4553_5201;

/// Where the handler's registers are.
///
/// # Safety
/// `context` is what the system gave the handler, which has not returned.
unsafe fn machine<'a>(context: *mut c_void) -> &'a mut libc::mcontext_t {
    let context: *mut libc::ucontext_t = context.cast();
    // SAFETY: the caller's context is valid, and the handler has it for itself.
    unsafe { &mut (*context).uc_mcontext }
}

/// Where a record's bytes are, behind its head. `None`: there is none of this kind.
///
/// # Safety
/// As [`machine`].
unsafe fn record(context: *mut c_void, magic: u32) -> Option<*mut u8> {
    // SAFETY: the caller's promise. The records are the last field, at a multiple of 16.
    let machine: *mut libc::mcontext_t = unsafe { machine(context) };
    // SAFETY: it is inside the structure: the registers and the address take 280 bytes, and the records
    // begin at the next multiple of 16.
    let mut at: *mut u8 = unsafe { machine.cast::<u8>().add(288) };
    loop {
        // SAFETY: the system ends its records with one whose head is 0.
        let head = unsafe { ptr::read(at.cast::<Head>()) };
        if head.magic == magic {
            // SAFETY: a record has more than its head.
            return Some(unsafe { at.add(8) });
        }
        if head.magic == 0 || head.bytes == 0 {
            return None;
        }
        // SAFETY: the next one is there.
        at = unsafe { at.add(head.bytes as usize) };
    }
}

impl Registers {
    /// Reads them.
    ///
    /// # Safety
    /// `context` is what the system gave the handler, which has not returned.
    pub(super) unsafe fn read(context: *mut c_void) -> Registers {
        // SAFETY: the caller's promise.
        let vector = unsafe { record(context, FPSIMD) };
        let vector = vector.map_or(
            Vector {
                fpsr: 0,
                fpcr: 0,
                v: [[0; 2]; 32],
            },
            // SAFETY: that record is one of these.
            |at| unsafe { ptr::read(at.cast()) },
        );
        // SAFETY: the caller's promise.
        let machine = unsafe { machine(context) };
        Registers {
            x: machine.regs,
            sp: machine.sp,
            pc: machine.pc,
            pstate: machine.pstate,
            vector,
        }
    }

    /// Has the handler return to them.
    ///
    /// # Safety
    /// As [`Registers::read`], and code runs at their PC.
    pub(super) unsafe fn write(&self, context: *mut c_void) {
        // SAFETY: the caller's promise.
        if let Some(at) = unsafe { record(context, FPSIMD) } {
            // SAFETY: that record is one of these.
            unsafe { ptr::write(at.cast(), self.vector) };
        }
        // SAFETY: the caller's promise.
        let machine = unsafe { machine(context) };
        machine.regs = self.x;
        (machine.sp, machine.pc, machine.pstate) = (self.sp, self.pc, self.pstate);
    }

    /// These with what a case starts from.
    pub(super) fn with(self, case: &State) -> Registers {
        Registers {
            x: case.x,
            sp: case.sp,
            pc: case.pc,
            pstate: self.pstate & 0x0fff_ffff | u64::from(case.nzcv),
            vector: Vector {
                fpsr: case.fpsr,
                fpcr: case.fpcr,
                v: case.v.map(|v| [v as u64, (v >> 64) as u64]),
            },
        }
    }

    /// The case's part of them.
    pub(super) fn state(&self) -> State {
        State {
            x: self.x,
            sp: self.sp,
            pc: self.pc,
            nzcv: self.pstate as u32 & 0xf000_0000,
            v: self
                .vector
                .v
                .map(|[low, high]| u128::from(high) << 64 | u128::from(low)),
            fpcr: self.vector.fpcr,
            fpsr: self.vector.fpsr,
        }
    }
}

/// The address and the syndrome of the exception behind a signal.
///
/// # Safety
/// As [`Registers::read`].
pub(super) unsafe fn exception(signal: c_int, context: *mut c_void) -> (u64, u32) {
    // SAFETY: the caller's promise.
    let machine = unsafe { machine(context) };
    if signal == libc::SIGTRAP {
        // Linux does not tell it for a breakpoint: its class, and the immediate.
        // SAFETY: the PC is at the word that was run.
        let word = unsafe { ptr::read(machine.pc as *const u32) };
        return (0, 0x3c << 26 | 1 << 25 | word >> 5 & 0xffff);
    }
    let address = machine.fault_address;
    // SAFETY: the caller's promise.
    let esr = unsafe { record(context, ESR) };
    // SAFETY: that record is one number.
    let esr = esr.map_or(0, |at| unsafe { ptr::read(at.cast::<u64>()) });
    (address, esr as u32)
}

/// Makes the CPU run what is in memory now.
///
/// # Safety
/// The bytes are mapped.
pub(super) unsafe fn written(start: *mut c_void, bytes: usize) {
    // The least any CPU has in a line.
    let lines = || (start as usize & !15..start as usize + bytes).step_by(16);
    for line in lines() {
        // SAFETY: the caller's promise: it only cleans.
        unsafe { asm!("dc cvau, {}", in(reg) line, options(nostack, preserves_flags)) };
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    for line in lines() {
        // SAFETY: as above.
        unsafe { asm!("ic ivau, {}", in(reg) line, options(nostack, preserves_flags)) };
    }
    // SAFETY: barriers.
    unsafe { asm!("dsb ish", "isb", options(nostack, preserves_flags)) };
}
