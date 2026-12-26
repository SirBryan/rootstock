//! The registers of the code a signal interrupted, as each system hands them to the handler.

use libc::{c_void, ucontext_t};
use runtime::{Access, Frame};

use super::way::way_back;

/// x86's number for a page fault, the one exception that comes with an address.
const PAGE_FAULT: u64 = 14;
/// The one for a floating-point exception that MXCSR does not mask. A division of integers by zero
/// comes with the same signal.
const FLOAT: u64 = 19;
/// In a page fault's error code: the access was a write.
const WRITE: u64 = 1 << 1;
/// EFLAGS for Rust: nothing set but the bit that always is.
const PLAIN: u64 = 1 << 1;

pub(crate) struct Context<'a>(&'a mut ucontext_t);

impl Context<'_> {
    /// # Safety
    ///
    /// `context` is what the system gave a signal handler that has not returned.
    pub(crate) unsafe fn new<'a>(context: *mut c_void) -> Context<'a> {
        // SAFETY: the caller's word.
        Context(unsafe { &mut *context.cast() })
    }

    /// What a fault was for. `None` if the CPU tells no address.
    pub(crate) fn fault(&self) -> Option<Access> {
        let (number, error, va) = self.exception();
        (number == PAGE_FAULT).then_some(Access {
            va,
            write: error & WRITE != 0,
        })
    }

    /// Whether the CPU left a floating-point instruction undone.
    pub(crate) fn is_float(&self) -> bool {
        self.exception().0 == FLOAT
    }

    /// Goes to the end of the way out when the handler returns. `rbp` is the vCPU's already.
    pub(crate) fn leave(&mut self) {
        *self.rip_mut() = way_back();
        *self.eflags_mut() = PLAIN;
    }

    pub(crate) fn clear_trap(&mut self) {
        *self.eflags_mut() &= !Frame::TRAP;
    }
}

#[cfg(target_os = "linux")]
mod system {
    use libc::{
        REG_CR2, REG_EFL, REG_ERR, REG_R8, REG_R9, REG_R10, REG_R11, REG_R12, REG_R13, REG_R14,
        REG_R15, REG_RAX, REG_RBP, REG_RBX, REG_RCX, REG_RDI, REG_RDX, REG_RIP, REG_RSI, REG_RSP,
        REG_TRAPNO, c_int,
    };

    use super::*;

    /// The general registers in the encoding's order.
    const GENERAL: [c_int; 16] = [
        REG_RAX, REG_RCX, REG_RDX, REG_RBX, REG_RSP, REG_RBP, REG_RSI, REG_RDI, REG_R8, REG_R9,
        REG_R10, REG_R11, REG_R12, REG_R13, REG_R14, REG_R15,
    ];

    impl Context<'_> {
        fn get(&self, register: c_int) -> u64 {
            self.0.uc_mcontext.gregs[register as usize].cast_unsigned()
        }

        fn get_mut(&mut self, register: c_int) -> &mut u64 {
            let register = &raw mut self.0.uc_mcontext.gregs[register as usize];
            // SAFETY: as large, and any bits are a value of both.
            unsafe { &mut *register.cast() }
        }

        pub(crate) fn rip(&self) -> u64 {
            self.get(REG_RIP)
        }

        pub(crate) fn rsp(&self) -> u64 {
            self.get(REG_RSP)
        }

        pub(crate) fn set_rsp(&mut self, rsp: u64) {
            *self.get_mut(REG_RSP) = rsp;
        }

        pub(super) fn rip_mut(&mut self) -> &mut u64 {
            self.get_mut(REG_RIP)
        }

        pub(super) fn eflags_mut(&mut self) -> &mut u64 {
            self.get_mut(REG_EFL)
        }

        /// Its number, its error code and CR2.
        pub(super) fn exception(&self) -> (u64, u64, u64) {
            (self.get(REG_TRAPNO), self.get(REG_ERR), self.get(REG_CR2))
        }

        /// All registers, as they were.
        pub(crate) fn store(&self, frame: &mut Frame) {
            frame.gpr = GENERAL.map(|register| self.get(register));
            frame.rip = self.rip();
            frame.eflags = self.get(REG_EFL);
            // SAFETY: a 64-bit process always has it.
            let vectors = unsafe { &*self.0.uc_mcontext.fpregs };
            for (to, from) in frame.v.iter_mut().zip(&vectors._xmm) {
                let [a, b, c, d] = from.element.map(u64::from);
                *to = [a | b << 32, c | d << 32];
            }
            frame.mxcsr = vectors.mxcsr.into();
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;

    impl Context<'_> {
        fn cpu(&self) -> &libc::__darwin_mcontext64 {
            // SAFETY: the system's own, and it lives as long as the context.
            unsafe { &*self.0.uc_mcontext }
        }

        fn general(&mut self) -> &mut libc::__darwin_x86_thread_state64 {
            // SAFETY: as in `cpu`.
            unsafe { &mut (*self.0.uc_mcontext).__ss }
        }

        pub(crate) fn rip(&self) -> u64 {
            self.cpu().__ss.__rip
        }

        pub(crate) fn rsp(&self) -> u64 {
            self.cpu().__ss.__rsp
        }

        pub(crate) fn set_rsp(&mut self, rsp: u64) {
            self.general().__rsp = rsp;
        }

        pub(super) fn rip_mut(&mut self) -> &mut u64 {
            &mut self.general().__rip
        }

        pub(super) fn eflags_mut(&mut self) -> &mut u64 {
            &mut self.general().__rflags
        }

        /// Its number, its error code and CR2.
        pub(super) fn exception(&self) -> (u64, u64, u64) {
            let exception = &self.cpu().__es;
            (
                exception.__trapno.into(),
                exception.__err.into(),
                exception.__faultvaddr,
            )
        }

        /// All registers, as they were.
        pub(crate) fn store(&self, frame: &mut Frame) {
            let cpu = self.cpu();
            let g = &cpu.__ss;
            frame.gpr = [
                g.__rax, g.__rcx, g.__rdx, g.__rbx, g.__rsp, g.__rbp, g.__rsi, g.__rdi, g.__r8,
                g.__r9, g.__r10, g.__r11, g.__r12, g.__r13, g.__r14, g.__r15,
            ];
            frame.rip = g.__rip;
            frame.eflags = g.__rflags;
            let v = &cpu.__fs;
            let vectors = [
                v.__fpu_xmm0,
                v.__fpu_xmm1,
                v.__fpu_xmm2,
                v.__fpu_xmm3,
                v.__fpu_xmm4,
                v.__fpu_xmm5,
                v.__fpu_xmm6,
                v.__fpu_xmm7,
                v.__fpu_xmm8,
                v.__fpu_xmm9,
                v.__fpu_xmm10,
                v.__fpu_xmm11,
                v.__fpu_xmm12,
                v.__fpu_xmm13,
                v.__fpu_xmm14,
                v.__fpu_xmm15,
            ];
            for (to, from) in frame.v.iter_mut().zip(vectors) {
                let both = u128::from_le_bytes(from.__xmm_reg.map(i8::cast_unsigned));
                *to = [both as u64, (both >> 64) as u64];
            }
            frame.mxcsr = v.__fpu_mxcsr.into();
        }
    }
}
