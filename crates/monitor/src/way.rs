//! Into translated code and out of it, in both rings.
//!
//! [`enter`] loads the CPU from a frame and goes to code with `iretq`. There are three ways back, which
//! all end at [`way_out`]:
//! - a stub. EL0's ends in `syscall`, which overwrites two ARM registers, so the stub saves them in
//!   a part of the `Cpu` page that no field has. EL1's is in ring 0 already.
//! - an exception or an interrupt, from the vectors in [`traps`](crate::traps): it copies the
//!   registers into the frame and returns to `way_out` instead.
//!
//! An interrupt that arrives while the vCPU is in the monitor, or on one of these ways, is noted, and
//! the next [`enter`] comes back at once to report it. [`enter`] is a hot path.
use core::arch::naked_asm;
use core::cell::Cell;
use core::mem::{offset_of, size_of};

use runtime::{Access, Frame, Left};
use state::{BIAS, Cpu, Vcpu, host::RETURNS, host::STATE};

use crate::percpu::{self, GS_WAY, KERNEL_CODE, KERNEL_DATA, USER_CODE, USER_DATA};
use crate::vcpus::{self, El};
use crate::x86::*;
use crate::{code, layout, log, traps};

/// What a vCPU keeps for its way back, at a fixed distance from `gs`.
#[repr(C)]
pub(crate) struct Way {
    frame: Cell<*mut Frame>,
    /// `rsp` in [`go`], where the registers that Rust wants back are.
    host_rsp: Cell<u64>,
    /// Translated code's `rsp`, when it called a stub.
    rsp: Cell<u64>,
    /// Where `syscall` was: it says which of EL0's stubs.
    from: Cell<u64>,
    /// The number of EL1's stub, and the address after its call.
    number: Cell<u64>,
    behind: Cell<u64>,
    /// Where EL1's stubs go: they are too far from the monitor's text for a direct jump.
    leave: Cell<u64>,
    /// The CPU has the vector registers from 16 on.
    wide: Cell<u64>,
    /// The level whose code runs, from [`enter`] until it is back.
    inside: Cell<Option<El>>,
    /// One instruction is to run.
    trap: Cell<bool>,
    /// Why code left, if not by a stub.
    left: Cell<Option<Left>>,
    /// An interrupt came that nobody has been told of.
    noted: Cell<bool>,
}

const FRAME: usize = GS_WAY + offset_of!(Way, frame);
const HOST_RSP: usize = GS_WAY + offset_of!(Way, host_rsp);
const RSP: usize = GS_WAY + offset_of!(Way, rsp);
const FROM: usize = GS_WAY + offset_of!(Way, from);
const NUMBER: usize = GS_WAY + offset_of!(Way, number);
const BEHIND: usize = GS_WAY + offset_of!(Way, behind);
const LEAVE: usize = GS_WAY + offset_of!(Way, leave);
const WIDE: usize = GS_WAY + offset_of!(Way, wide);

/// What EL0's stubs save at the end of the `Cpu` page, from its start: `rcx`, `r11`, and the address
/// after the call.
const SAVED: usize = size_of::<Cpu>() - 32;
const _: () = assert!(offset_of!(Cpu, scratch) + size_of::<[u64; 8]>() <= SAVED);

/// EFLAGS: those that code may have at a stub or a fault, and that go back in.
const FLAGS: u64 = 1 << 0 | 1 << 2 | 1 << 4 | 1 << 6 | 1 << 7 | 1 << 11;
const ALWAYS: u64 = 1 << 1;
const TRAP: u64 = Frame::TRAP;
const INTERRUPTS: u64 = 1 << 9;
const DIRECTION: u64 = 1 << 10;
const NESTED: u64 = 1 << 14;
const ACCESS: u64 = 1 << 18;

impl Way {
    /// This vCPU's, once it is on its own memory.
    ///
    /// # Safety
    /// The gates and descriptors are loaded, and `wide` is what the CPU has.
    pub(crate) unsafe fn init(&self, wide: bool) {
        // The memory is zeroed, which is not every type's way to say "none".
        self.inside.set(None);
        self.left.set(None);
        self.wide.set(u64::from(wide));
        self.leave.set(leave_el1 as *const () as u64);
        // `syscall` loads the kernel's selectors. The way back is `iretq`, so what `sysret` would load
        // doesn't matter.
        let star = u64::from(KERNEL_CODE) << 32;
        let mask = TRAP | INTERRUPTS | DIRECTION | NESTED | ACCESS;
        for (register, value) in [
            (MSR_STAR, star),
            (MSR_LSTAR, leave_el0 as *const () as u64),
            (MSR_FMASK, mask),
        ] {
            // SAFETY: the CPU has `syscall`; the start checked it. It ends in this module.
            unsafe { wrmsr(register, value) };
        }
        // SAFETY: as above.
        let efer = unsafe { rdmsr(MSR_EFER) };
        // SAFETY: as above.
        unsafe { wrmsr(MSR_EFER, efer | EFER_SCE) };
    }

    /// Has the next [`enter`] come back at once, as if an interrupt had come.
    pub(crate) fn note(&self) {
        self.noted.set(true);
    }

    /// Whether an interrupt came that [`enter`] has not told of. Now it need not.
    pub(crate) fn take_noted(&self) -> bool {
        self.noted.replace(false)
    }
}

/// The code of an EL0 stub.
pub(crate) fn stub_el0(_: u32, called: bool) -> [u8; 32] {
    let at = |field: usize| (SAVED + field * 8 - BIAS) as u32;
    let mut code = Bytes::new();
    if called {
        code.put(&[0x8f, 0x85]).word(at(2)); // pop [rbp + at]
    }
    code.put(&[0x48, 0x89, 0x8d]).word(at(0)); // mov [rbp + at], rcx
    code.put(&[0x4c, 0x89, 0x9d]).word(at(1)); // mov [rbp + at], r11
    code.put(&[0x0f, 0x05]); // syscall
    code.bytes
}

/// The code of an EL1 stub. It changes no flag.
pub(crate) fn stub_el1(number: u32, called: bool) -> [u8; 32] {
    let mut code = Bytes::new();
    if called {
        code.put(&[0x65, 0x8f, 0x04, 0x25]).word(BEHIND as u32); // pop gs:[at]
    }
    // mov qword gs:[at], number
    code.put(&[0x65, 0x48, 0xc7, 0x04, 0x25]);
    code.word(NUMBER as u32).word(number);
    code.put(&[0x65, 0xff, 0x24, 0x25]).word(LEAVE as u32); // jmp gs:[at]
    code.bytes
}

/// Machine code, one piece after the other; `int3` where there is none.
struct Bytes {
    bytes: [u8; 32],
    len: usize,
}

impl Bytes {
    fn new() -> Bytes {
        Bytes {
            bytes: [0xcc; 32],
            len: 0,
        }
    }

    fn put(&mut self, bytes: &[u8]) -> &mut Bytes {
        self.bytes[self.len..][..bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        self
    }

    fn word(&mut self, word: u32) -> &mut Bytes {
        self.put(&word.to_le_bytes())
    }
}

/// [`runtime::Host::enter`] for this vCPU, on the page tables that are loaded. `open`: code of EL1 may
/// touch ring 3's pages.
///
/// # Safety
/// That of [`runtime::Host::enter`], and `vcpu` is this vCPU's.
pub(crate) unsafe fn enter(vcpu: &mut Vcpu, frame: &mut Frame, open: bool) -> Left {
    let me = percpu::me();
    let way = &me.way;
    let trap = frame.eflags & TRAP != 0;
    frame.eflags &= !TRAP;
    if way.noted.replace(false) {
        return Left::Interrupted;
    }
    let el = El::of(vcpu.private.ctx);
    frame.gpr[usize::from(STATE)] = vcpus::vcpu(me.number, el) as u64 + BIAS as u64;
    let (cs, ss, access) = match el {
        El::El0 => (USER_CODE, USER_DATA, 0),
        // AC is never what an EFLAGS from before says (docs/interfaces.md, section 8).
        El::El1 if open => (KERNEL_CODE, KERNEL_DATA, ACCESS),
        El::El1 => (KERNEL_CODE, KERNEL_DATA, 0),
    };
    // Ring 3 can go nowhere that matters, but ring 0 could.
    assert!(
        el == El::El0 || code::range(El::El1).contains(&frame.rip),
        "EL1 has no code at {:#x}",
        frame.rip
    );
    let trap_flag = if trap { TRAP } else { 0 };
    let eflags = frame.eflags & FLAGS | ALWAYS | INTERRUPTS | access | trap_flag;
    let interrupted = [
        frame.rip,
        u64::from(cs),
        eflags,
        frame.gpr[usize::from(RETURNS)],
        u64::from(ss),
    ];
    way.trap.set(trap);
    way.inside.set(Some(el));
    // SAFETY: the caller's word. `vcpu` goes along because the code changes it, by an address that
    // the compiler does not know is one of it.
    unsafe { go(frame, &interrupted, vcpu) };
    way.inside.set(None);
    let left = way.left.take().unwrap_or_else(|| {
        let stub = match el {
            El::El0 => {
                let saved = (&raw mut *vcpu).cast::<u8>().wrapping_add(SAVED);
                // SAFETY: the last words of the `Cpu` page, which are no field's and which the stub has
                // just written.
                let [rcx, r11, behind] = unsafe { saved.cast::<[u64; 3]>().read() };
                (frame.gpr[1], frame.gpr[11], frame.rip) = (rcx, r11, behind);
                code::stub_at(way.from.get())
            }
            El::El1 => {
                frame.rip = way.behind.get();
                code::stub(way.number.get() as u32)
            }
        };
        let Some(stub) = stub else {
            log::crash(format_args!("{el:?} left by no stub, at {frame:x?}"))
        };
        Left::Stub(stub)
    });
    frame.eflags = frame.eflags & FLAGS | ALWAYS;
    left
}

/// Loads the frame, and goes to translated code by the five words that `iretq` takes.
#[unsafe(naked)]
unsafe extern "sysv64" fn go(frame: *mut Frame, interrupted: &[u64; 5], vcpu: *mut Vcpu) {
    naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov gs:[{FRAME}], rdi",
        "mov gs:[{HOST_RSP}], rsp",
        "push qword ptr [rsi + 32]",
        "push qword ptr [rsi + 24]",
        "push qword ptr [rsi + 16]",
        "push qword ptr [rsi + 8]",
        "push qword ptr [rsi]",
        "ldmxcsr [rdi + {MXCSR}]",
        ".irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15",
        "movaps xmm\\n, [rdi + {V} + \\n * 16]",
        ".endr",
        "cmp qword ptr gs:[{WIDE}], 0",
        "je 2f",
        ".irp n, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31",
        "vmovdqa64 xmm\\n, [rdi + {V} + \\n * 16]",
        ".endr",
        "2:",
        "mov rax, [rdi + {GPR}]",
        "mov rcx, [rdi + {GPR} + 8]",
        "mov rdx, [rdi + {GPR} + 16]",
        "mov rbx, [rdi + {GPR} + 24]",
        "mov rbp, [rdi + {GPR} + 40]",
        "mov rsi, [rdi + {GPR} + 48]",
        "mov r8, [rdi + {GPR} + 64]",
        "mov r9, [rdi + {GPR} + 72]",
        "mov r10, [rdi + {GPR} + 80]",
        "mov r11, [rdi + {GPR} + 88]",
        "mov r12, [rdi + {GPR} + 96]",
        "mov r13, [rdi + {GPR} + 104]",
        "mov r14, [rdi + {GPR} + 112]",
        "mov r15, [rdi + {GPR} + 120]",
        "mov rdi, [rdi + {GPR} + 56]",
        "iretq",
        FRAME = const FRAME,
        HOST_RSP = const HOST_RSP,
        WIDE = const WIDE,
        MXCSR = const offset_of!(Frame, mxcsr),
        V = const offset_of!(Frame, v),
        GPR = const offset_of!(Frame, gpr),
    )
}

/// Where `syscall` goes: `rcx` is the address behind it, `r11` the flags. Interrupts are off.
#[unsafe(naked)]
unsafe extern "sysv64" fn leave_el0() {
    naked_asm!(
        "mov gs:[{RSP}], rsp",
        "mov gs:[{FROM}], rcx",
        "mov rsp, gs:[{HOST_RSP}]",
        "push r11",
        "jmp {save}",
        RSP = const RSP,
        FROM = const FROM,
        HOST_RSP = const HOST_RSP,
        save = sym save,
    )
}

/// Where EL1's stubs go. `cli` leaves the flags that matter as they are.
#[unsafe(naked)]
unsafe extern "sysv64" fn leave_el1() {
    naked_asm!(
        "cli",
        "mov gs:[{RSP}], rsp",
        "mov rsp, gs:[{HOST_RSP}]",
        "pushfq",
        "jmp {save}",
        RSP = const RSP,
        HOST_RSP = const HOST_RSP,
        save = sym save,
    )
}

/// Saves the general registers in the frame. The flags are on the stack.
#[unsafe(naked)]
unsafe extern "sysv64" fn save() {
    naked_asm!(
        "clac",
        "cld",
        "push rax",
        "mov rax, gs:[{FRAME}]",
        "pop qword ptr [rax + {GPR}]",
        "pop qword ptr [rax + {EFLAGS}]",
        "mov [rax + {GPR} + 8], rcx",
        "mov rcx, gs:[{RSP}]",
        "mov [rax + {GPR} + 32], rcx",
        "mov [rax + {GPR} + 16], rdx",
        "mov [rax + {GPR} + 24], rbx",
        "mov [rax + {GPR} + 40], rbp",
        "mov [rax + {GPR} + 48], rsi",
        "mov [rax + {GPR} + 56], rdi",
        "mov [rax + {GPR} + 64], r8",
        "mov [rax + {GPR} + 72], r9",
        "mov [rax + {GPR} + 80], r10",
        "mov [rax + {GPR} + 88], r11",
        "mov [rax + {GPR} + 96], r12",
        "mov [rax + {GPR} + 104], r13",
        "mov [rax + {GPR} + 112], r14",
        "mov [rax + {GPR} + 120], r15",
        "jmp {way_out}",
        FRAME = const FRAME,
        RSP = const RSP,
        GPR = const offset_of!(Frame, gpr),
        EFLAGS = const offset_of!(Frame, eflags),
        way_out = sym way_out,
    )
}

/// Saves the vector registers in the frame, which nothing of the monitor's has touched, and returns
/// from [`go`]. `rsp` is what `go` left in `host_rsp`.
#[unsafe(naked)]
unsafe extern "sysv64" fn way_out() {
    naked_asm!(
        "mov rax, gs:[{FRAME}]",
        "stmxcsr [rax + {MXCSR}]",
        ".irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15",
        "movaps [rax + {V} + \\n * 16], xmm\\n",
        ".endr",
        "cmp qword ptr gs:[{WIDE}], 0",
        "je 2f",
        ".irp n, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31",
        "vmovdqa64 [rax + {V} + \\n * 16], xmm\\n",
        ".endr",
        "2:",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
        FRAME = const FRAME,
        WIDE = const WIDE,
        MXCSR = const offset_of!(Frame, mxcsr),
        V = const offset_of!(Frame, v),
    )
}

/// An interrupt arrived, and its vector has dealt with the interrupt controller.
pub(crate) fn interrupted(f: &mut traps::Frame) {
    let way = &percpu::me().way;
    match in_code(way, f) {
        Some(_) => leave(way, f, Left::Interrupted),
        None => way.noted.set(true),
    }
}

/// Whether the exception was translated code's, or came on a way out of it, and is dealt with.
pub(crate) fn exception(f: &mut traps::Frame) -> bool {
    const DEBUG: u64 = 1;
    const PROTECTION: u64 = 13;
    const PAGE_FAULT: u64 = 14;
    const FLOAT: u64 = 19;
    let me = percpu::me();
    let way = &me.way;
    let inside = in_code(way, f);
    match (f.vector, inside) {
        (DEBUG, Some(_)) if way.trap.get() => leave(way, f, Left::Interrupted),
        // The one instruction went to a stub, whose way out needs no more of it.
        (DEBUG, None) if way.trap.get() && f.flags & TRAP != 0 => f.flags &= !TRAP,
        (PROTECTION, Some(_)) => leave(way, f, Left::Fault(None)),
        (FLOAT, Some(_)) => leave(way, f, Left::Float),
        (PAGE_FAULT, Some(el)) => page_fault(me.number, way, f, el),
        // A program broke its own return stack, and went to where nothing is.
        (PAGE_FAULT, None) if f.cs == u64::from(USER_CODE) => {
            let (va, write) = (f.rip, false);
            leave(way, f, Left::Fault(Some(Access { va, write })));
        }
        _ => return false,
    }
    true
}

fn page_fault(number: u32, way: &Way, f: &mut traps::Frame, el: El) {
    const WRITE: u64 = 1 << 1;
    const RESERVED: u64 = 1 << 3;
    let va = read_cr2();
    if f.error & RESERVED != 0 {
        log::crash(format_args!("the page tables are broken at {va:#x}"));
    }
    if let Some(rsp) = vcpus::emptied(number, el, va, f.rsp) {
        f.rsp = rsp;
        return;
    }
    // A program that goes there gets what it would from real ARM. The kernel has a wild pointer, and
    // its next one may hit something.
    if el == El::El1 && layout::get().holds(va) {
        let rip = f.rip;
        log::crash(format_args!(
            "EL1 went to the monitor's memory, {va:#x}, from {rip:#x}\n{f:#x?}"
        ));
    }
    let write = f.error & WRITE != 0;
    leave(way, f, Left::Fault(Some(Access { va, write })));
}

/// The level, if translated code or a stub of it was interrupted.
fn in_code(way: &Way, f: &traps::Frame) -> Option<El> {
    let el = way.inside.get()?;
    let cs = match el {
        El::El0 => USER_CODE,
        El::El1 => KERNEL_CODE,
    };
    (f.cs == u64::from(cs) && code::range(el).contains(&f.rip)).then_some(el)
}

/// Copies the registers into the frame, and has the vector return to [`way_out`].
fn leave(way: &Way, f: &mut traps::Frame, left: Left) {
    // SAFETY: it is the frame of the `enter` that this interrupted, which does nothing until it is
    // back.
    let frame = unsafe { &mut *way.frame.get() };
    frame.gpr = [
        f.rax, f.rcx, f.rdx, f.rbx, f.rsp, f.rbp, f.rsi, f.rdi, f.r8, f.r9, f.r10, f.r11, f.r12,
        f.r13, f.r14, f.r15,
    ];
    (frame.rip, frame.eflags) = (f.rip, f.flags);
    way.left.set(Some(left));
    f.rip = way_out as *const () as u64;
    f.cs = u64::from(KERNEL_CODE);
    f.flags = ALWAYS;
    f.rsp = way.host_rsp.get();
    f.ss = u64::from(KERNEL_DATA);
}

const _: () = assert!(STATE == 5 && RETURNS == 4, "the assembly says rbp and rsp");
const _: () = assert!(offset_of!(Frame, v) == 0, "movaps needs it aligned");
