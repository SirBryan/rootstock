//! What macOS gives a signal's handler.

use std::ffi::{CStr, c_int, c_void};
use std::ptr;

use crate::State;

unsafe extern "C" {
    fn sys_icache_invalidate(start: *mut c_void, bytes: usize);
}

/// Whether macOS says that this CPU has an extension, by a name such as `hw.optional.arm.FEAT_BF16`.
#[must_use]
pub fn has(name: &CStr) -> bool {
    let (mut there, mut bytes) = (0u32, size_of::<u32>());
    // SAFETY: macOS writes at most `bytes` into `there`, and nothing is set.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut there).cast(),
            &raw mut bytes,
            ptr::null_mut(),
            0,
        )
    };
    result == 0 && there != 0
}

/// The registers of what a signal interrupted.
#[derive(Clone, Copy)]
pub(super) struct Registers {
    general: libc::__darwin_arm_thread_state64,
    vector: libc::__darwin_arm_neon_state64,
}

/// Where they are.
///
/// # Safety
/// `context` is what the system gave the handler, which has not returned.
unsafe fn machine<'a>(context: *mut c_void) -> &'a mut libc::__darwin_mcontext64 {
    let context: *mut libc::ucontext_t = context.cast();
    // SAFETY: the caller's context is valid.
    let machine = unsafe { (*context).uc_mcontext };
    // SAFETY: it points at the registers, which the handler has for itself.
    unsafe { &mut *machine }
}

impl Registers {
    /// Reads them.
    ///
    /// # Safety
    /// `context` is what the system gave the handler, which has not returned.
    pub(super) unsafe fn read(context: *mut c_void) -> Registers {
        // SAFETY: the caller's promise.
        let machine = unsafe { machine(context) };
        Registers {
            general: machine.__ss,
            vector: machine.__ns,
        }
    }

    /// Has the handler return to them.
    ///
    /// # Safety
    /// As [`Registers::read`], and code runs at their PC.
    pub(super) unsafe fn write(&self, context: *mut c_void) {
        // SAFETY: the caller's promise.
        let machine = unsafe { machine(context) };
        (machine.__ss, machine.__ns) = (self.general, self.vector);
    }

    /// These with what a case starts from.
    pub(super) fn with(mut self, case: &State) -> Registers {
        let general = &mut self.general;
        general.__x.copy_from_slice(&case.x[..29]);
        (general.__fp, general.__lr) = (case.x[29], case.x[30]);
        (general.__sp, general.__pc) = (case.sp, case.pc);
        general.__cpsr = general.__cpsr & 0x0fff_ffff | case.nzcv;
        self.vector.__v = case.v;
        (self.vector.__fpcr, self.vector.__fpsr) = (case.fpcr, case.fpsr);
        self
    }

    /// The case's part of them.
    pub(super) fn state(&self) -> State {
        let general = &self.general;
        let mut x = [0; 31];
        x[..29].copy_from_slice(&general.__x);
        (x[29], x[30]) = (general.__fp, general.__lr);
        State {
            x,
            sp: general.__sp,
            pc: general.__pc,
            nzcv: general.__cpsr & 0xf000_0000,
            v: self.vector.__v,
            fpcr: self.vector.__fpcr,
            fpsr: self.vector.__fpsr,
        }
    }
}

/// The address and the syndrome of the exception behind a signal.
///
/// # Safety
/// As [`Registers::read`].
pub(super) unsafe fn exception(_: c_int, context: *mut c_void) -> (u64, u32) {
    // SAFETY: the caller's promise.
    let machine = unsafe { machine(context) };
    (machine.__es.__far, machine.__es.__esr)
}

/// Makes the CPU run what is in memory now.
///
/// # Safety
/// The bytes are mapped.
pub(super) unsafe fn written(start: *mut c_void, bytes: usize) {
    // SAFETY: the caller's promise.
    unsafe { sys_icache_invalidate(start, bytes) };
}
