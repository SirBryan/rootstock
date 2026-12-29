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

        /// All registers, as they were. `upper` is [`upper_vectors`] if units use those registers.
        pub(crate) fn store(&self, frame: &mut Frame, upper: Option<usize>) {
            frame.gpr = GENERAL.map(|register| self.get(register));
            frame.rip = self.rip();
            frame.eflags = self.get(REG_EFL);
            let general = (&raw const self.0.uc_mcontext).cast::<*const u8>();
            let behind = general.wrapping_add(self.0.uc_mcontext.gregs.len());
            // SAFETY: the system puts its address behind the 23 general registers. Not every C library's header says so.
            let state = unsafe { behind.read() };
            // SAFETY: a 64-bit process always has it.
            let vectors = unsafe { &*state.cast::<Legacy>() };
            frame.v[..16].copy_from_slice(&vectors.xmm);
            frame.mxcsr = vectors.mxcsr.into();
            if let Some(upper) = upper {
                store_upper(state, upper, frame);
            }
        }
    }

    /// The first 416 bytes of what the CPU's XSAVE and FXSAVE write.
    #[repr(C)]
    struct Legacy {
        _x87: [u32; 6],
        mxcsr: u32,
        _mask: u32,
        _st: [[u64; 2]; 8],
        xmm: [[u64; 2]; 16],
    }

    /// Where the CPU's extended state has `xmm16` to `xmm31`, as the system lays it out for a handler.
    /// None if this process has no such registers.
    pub(crate) fn upper_vectors() -> Option<usize> {
        // The part has a number, which is its bit too.
        const PART: u32 = 7;
        // CPUID says where the parts are. That the system saves this one is a part of what the standard
        // library looks for.
        is_x86_feature_detected!("avx512vl")
            .then(|| std::arch::x86_64::__cpuid_count(0xd, PART).ebx as usize)
    }

    /// `state` is what the CPU's XSAVE wrote, and starts with the legacy area.
    fn store_upper(state: *const u8, upper: usize, frame: &mut Frame) {
        /// From the start to the bits of the parts that were written. The others are all zero.
        const WRITTEN: usize = 512;
        const PART: u64 = 1 << 7;
        /// The registers have 512 bits.
        const BYTES: usize = 64;
        // SAFETY: the header follows the legacy area, and is aligned to 64 like all of it. It is there, as
        // the system saves the registers behind it.
        let written = unsafe { state.wrapping_add(WRITTEN).cast::<u64>().read() };
        for (index, to) in frame.v[16..].iter_mut().enumerate() {
            let from = state.wrapping_add(upper + index * BYTES).cast::<[u64; 2]>();
            *to = if written & PART == 0 {
                [0; 2]
            } else {
                // SAFETY: the register's place in its part, which was written.
                unsafe { from.read() }
            };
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
        pub(crate) fn store(&self, frame: &mut Frame, _: Option<usize>) {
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

    /// No Intel Mac with the instructions for them is asked for.
    pub(crate) fn upper_vectors() -> Option<usize> {
        None
    }
}

pub(crate) use system::upper_vectors;
