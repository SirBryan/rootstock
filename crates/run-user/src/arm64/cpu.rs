//! The way into guest code and out of it.
//!
//! The guest has every register for itself, so there is none left to come and go by. Signals do it: a
//! handler gets all registers of what it interrupted and may change them. The first signal, which the
//! process raises itself, puts the guest's registers in place of its own. What the guest stops at is
//! the second, which saves the guest's and puts the process's back.
//!
//! The two take 10 us on a Cortex-A72. A system call has another way, a hot one: its stub has borrowed two registers
//! (`inplace::call`), which is enough to save the others and to come back to the stub.
//!
//! TPIDR_EL0 is no part of what a handler gets. Stubs keep a register of the guest's in it, and Rust
//! finds its thread by it, so it is changed first thing and last thing in the handler.

use std::arch::{asm, global_asm};
use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void};
use std::marker::PhantomData;
use std::mem::offset_of;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use a64_tests::State;
use inplace::save;

use crate::Error;
use crate::memory::Mapping;

/// The status in ESR_EL1 of an access whose address is not aligned enough.
pub(crate) const UNALIGNED: u32 = 0x21;

/// Why the guest stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// At a word that the CPU does not have.
    Undefined,
    /// At a `BRK`.
    Breakpoint,
    /// Behind an `SVC`, or where its stub goes on, with none of the guest's registers borrowed: to leave the stub is only
    /// a detour.
    Call,
    /// At an access of memory. `syndrome` is ESR_EL1's.
    Fault { va: u64, syndrome: u32 },
    /// Between two instructions, as [`Interrupter::interrupt`] asked.
    Interrupted,
    /// Somewhere: it was interrupted, and its registers are still on the CPU. It goes on there with the
    /// next run, whatever [`Run::guest`] says.
    Lost,
}

/// A CPU for the guest.
pub(crate) trait Run {
    /// The guest's registers, between two calls of [`Run::run`].
    fn guest(&mut self) -> &mut Guest;

    /// Lets the guest run until it stops.
    ///
    /// # Errors
    /// What the system says.
    ///
    /// # Safety
    /// Guest code reaches no memory but the guest's, and its stubs the save area.
    unsafe fn run(&mut self) -> Result<Stop, Error>;
}

/// All that the guest has in registers.
#[derive(Clone, Debug)]
pub(crate) struct Guest {
    pub(crate) state: State,
    /// The CPU's TPIDR_EL0, where a stub has put a register. The guest's own is in the save area.
    pub(crate) lent: u64,
}

impl Guest {
    pub(crate) const NEW: Guest = Guest {
        state: State {
            x: [0; 31],
            sp: 0,
            pc: 0,
            nzcv: 0,
            v: [0; 32],
            fpcr: 0,
            fpsr: 0,
        },
        lent: 0,
    };
}

struct Running {
    guest: Guest,
    own: Own,
    /// Not 0 while the guest is on the CPU, or its registers are on their way there or back.
    inside: u32,
    stop: Stop,
    /// The guest is in the stub of a call at this address, which it left by [`rootstock_call`].
    called: Option<u64>,
    /// The process's TPIDR_EL0.
    thread: u64,
    /// Where a call's stub has put the second register that it borrows.
    borrowed: *mut u64,
}

/// What a function gives back as it was, of the one that waits for the guest, and what that one raises a signal with.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Own {
    /// X19 to X30, the last of which is where it goes on.
    x: [u64; 12],
    sp: u64,
    fpcr: u64,
    /// The lower halves of V8 to V15.
    d: [u64; 8],
    process: u64,
    thread: u64,
}

// `rootstock_enter(running, by_stub)` puts the guest on the CPU and returns when it stops: 0 if a signal's handler has
// put the rest in place, and 1 if the guest came by `rootstock_call`, whose registers are then in `running` already.
// With `by_stub` the guest goes on at its PC, which is in the stub of a call; otherwise a signal's handler puts it on.
//
// `rootstock_call` is where the stub of a call goes: X16 is where it goes on, X17 is free, and the guest's own are in
// TPIDR_EL0 and at `borrowed`.
//
// An interruption in here is for nobody, as the guest's registers are in part here and in part there: `answer` knows
// these addresses. TPIDR_EL0 may be the guest's.
global_asm!(
    ".globl rootstock_enter",
    ".hidden rootstock_enter",
    ".type rootstock_enter, %function",
    "rootstock_enter:",
    "add x9, x0, #{own}",
    "stp x19, x20, [x9]",
    "stp x21, x22, [x9, #16]",
    "stp x23, x24, [x9, #32]",
    "stp x25, x26, [x9, #48]",
    "stp x27, x28, [x9, #64]",
    "stp x29, x30, [x9, #80]",
    "mov x10, sp",
    "mrs x11, fpcr",
    "stp x10, x11, [x9, #96]",
    "stp d8, d9, [x9, #112]",
    "stp d10, d11, [x9, #128]",
    "stp d12, d13, [x9, #144]",
    "stp d14, d15, [x9, #160]",
    "cbnz x1, 2f",
    "ldp x0, x1, [x9, #176]",
    "mov x2, #{enter}",
    "mov x8, #{tgkill}",
    "svc #0",
    // The signal has come before the call returns.
    "brk #1",
    "2:",
    "mov w10, #1",
    "str w10, [x0, #{inside}]",
    "ldr x10, [x0, #{sp}]",
    "mov sp, x10",
    "ldr w10, [x0, #{nzcv}]",
    "msr nzcv, x10",
    "ldr w10, [x0, #{fpcr}]",
    "msr fpcr, x10",
    "ldr w10, [x0, #{fpsr}]",
    "msr fpsr, x10",
    "add x9, x0, #{v}",
    "ldp q0, q1, [x9]",
    "ldp q2, q3, [x9, #32]",
    "ldp q4, q5, [x9, #64]",
    "ldp q6, q7, [x9, #96]",
    "ldp q8, q9, [x9, #128]",
    "ldp q10, q11, [x9, #160]",
    "ldp q12, q13, [x9, #192]",
    "ldp q14, q15, [x9, #224]",
    "ldp q16, q17, [x9, #256]",
    "ldp q18, q19, [x9, #288]",
    "ldp q20, q21, [x9, #320]",
    "ldp q22, q23, [x9, #352]",
    "ldp q24, q25, [x9, #384]",
    "ldp q26, q27, [x9, #416]",
    "ldp q28, q29, [x9, #448]",
    "ldp q30, q31, [x9, #480]",
    "ldr x16, [x0, #{pc}]",
    "ldr x11, [x0, #{borrowed}]",
    "add x17, x0, #{x}",
    "ldp x9, x10, [x17, #128]",
    "msr tpidr_el0, x9",
    "str x10, [x11]",
    "ldp x2, x3, [x17, #16]",
    "ldp x4, x5, [x17, #32]",
    "ldp x6, x7, [x17, #48]",
    "ldp x8, x9, [x17, #64]",
    "ldp x10, x11, [x17, #80]",
    "ldp x12, x13, [x17, #96]",
    "ldp x14, x15, [x17, #112]",
    "ldp x18, x19, [x17, #144]",
    "ldp x20, x21, [x17, #160]",
    "ldp x22, x23, [x17, #176]",
    "ldp x24, x25, [x17, #192]",
    "ldp x26, x27, [x17, #208]",
    "ldp x28, x29, [x17, #224]",
    "ldr x30, [x17, #240]",
    "ldp x0, x1, [x17]",
    "br x16",
    "",
    ".globl rootstock_call",
    ".hidden rootstock_call",
    ".type rootstock_call, %function",
    "rootstock_call:",
    "adrp x17, {running}",
    "ldr x17, [x17, #:lo12:{running}]",
    "add x17, x17, #{x}",
    "stp x0, x1, [x17]",
    "stp x2, x3, [x17, #16]",
    "stp x4, x5, [x17, #32]",
    "stp x6, x7, [x17, #48]",
    "stp x8, x9, [x17, #64]",
    "stp x10, x11, [x17, #80]",
    "stp x12, x13, [x17, #96]",
    "stp x14, x15, [x17, #112]",
    "stp x18, x19, [x17, #144]",
    "stp x20, x21, [x17, #160]",
    "stp x22, x23, [x17, #176]",
    "stp x24, x25, [x17, #192]",
    "stp x26, x27, [x17, #208]",
    "stp x28, x29, [x17, #224]",
    "str x30, [x17, #240]",
    "sub x0, x17, #{x}",
    "str x16, [x0, #{pc}]",
    "ldr x10, [x0, #{borrowed}]",
    "ldr x10, [x10]",
    "mrs x9, tpidr_el0",
    "stp x9, x10, [x17, #128]",
    "ldr x10, [x0, #{thread}]",
    "msr tpidr_el0, x10",
    "mov x10, sp",
    "str x10, [x0, #{sp}]",
    "mrs x10, nzcv",
    "str w10, [x0, #{nzcv}]",
    "mrs x10, fpsr",
    "str w10, [x0, #{fpsr}]",
    "add x9, x0, #{v}",
    "stp q0, q1, [x9]",
    "stp q2, q3, [x9, #32]",
    "stp q4, q5, [x9, #64]",
    "stp q6, q7, [x9, #96]",
    "stp q8, q9, [x9, #128]",
    "stp q10, q11, [x9, #160]",
    "stp q12, q13, [x9, #192]",
    "stp q14, q15, [x9, #224]",
    "stp q16, q17, [x9, #256]",
    "stp q18, q19, [x9, #288]",
    "stp q20, q21, [x9, #320]",
    "stp q22, q23, [x9, #352]",
    "stp q24, q25, [x9, #384]",
    "stp q26, q27, [x9, #416]",
    "stp q28, q29, [x9, #448]",
    "stp q30, q31, [x9, #480]",
    "add x9, x0, #{own}",
    "ldp x19, x20, [x9]",
    "ldp x21, x22, [x9, #16]",
    "ldp x23, x24, [x9, #32]",
    "ldp x25, x26, [x9, #48]",
    "ldp x27, x28, [x9, #64]",
    "ldp x29, x30, [x9, #80]",
    "ldp x10, x11, [x9, #96]",
    "mov sp, x10",
    "msr fpcr, x11",
    "ldp d8, d9, [x9, #112]",
    "ldp d10, d11, [x9, #128]",
    "ldp d12, d13, [x9, #144]",
    "ldp d14, d15, [x9, #160]",
    "str wzr, [x0, #{inside}]",
    "mov x0, #1",
    "ret",
    ".globl rootstock_way_end",
    ".hidden rootstock_way_end",
    "rootstock_way_end:",
    own = const offset_of!(Running, own),
    inside = const offset_of!(Running, inside),
    thread = const offset_of!(Running, thread),
    borrowed = const offset_of!(Running, borrowed),
    x = const offset_of!(Running, guest.state.x),
    sp = const offset_of!(Running, guest.state.sp),
    pc = const offset_of!(Running, guest.state.pc),
    nzcv = const offset_of!(Running, guest.state.nzcv),
    v = const offset_of!(Running, guest.state.v),
    fpcr = const offset_of!(Running, guest.state.fpcr),
    fpsr = const offset_of!(Running, guest.state.fpsr),
    running = sym RUNNING,
    enter = const ENTER,
    tgkill = const libc::SYS_tgkill,
);

unsafe extern "C" {
    fn rootstock_enter(running: *mut c_void, by_stub: u64) -> u64;
    /// Not a function of C: only a stub goes there.
    fn rootstock_call();
    fn rootstock_way_end();
}

/// The addresses of the code above.
fn way() -> std::ops::Range<u64> {
    let start = rootstock_enter as *const () as u64;
    start..rootstock_way_end as *const () as u64
}

/// The kernel's record of the vector registers in a signal's frame (`struct fpsimd_context`).
#[repr(C)]
#[derive(Clone, Copy)]
struct Float {
    magic: u32,
    size: u32,
    fpsr: u32,
    fpcr: u32,
    v: [u128; 32],
}
const FLOAT: u32 = 0x4650_8001;
/// Its record of ESR_EL1, for a fault.
const SYNDROME: u32 = 0x4553_5201;

const NZCV: u64 = 0xf000_0000;
/// Signals of code that can't go on, and SIGURG, which interrupts.
const STOPS: [c_int; 6] = [
    libc::SIGILL,
    libc::SIGTRAP,
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGSYS,
    libc::SIGURG,
];
const ENTER: c_int = libc::SIGUSR1;
const STACK: usize = 256 << 10;

static RUNNING: AtomicPtr<Running> = AtomicPtr::new(ptr::null_mut());
/// The TPIDR_EL0 of the thread that runs the guest.
static THREAD: AtomicU64 = AtomicU64::new(0);

/// The CPU under a guest. There is one at a time, as signals are the whole process's.
pub(crate) struct Cpu {
    running: Box<UnsafeCell<Running>>,
    /// The signals' stack.
    _stack: Mapping,
    this_thread_only: PhantomData<*const ()>,
}

/// Stops the guest from another thread.
#[derive(Clone, Copy)]
pub struct Interrupter(usize);

impl Interrupter {
    pub(crate) fn of(thread: libc::pthread_t) -> Interrupter {
        Interrupter(thread as usize)
    }

    /// Stops the guest where it is. It does nothing while the guest is not on the CPU. The thread that
    /// runs the guest must still be there.
    pub(crate) fn interrupt(self) {
        // SAFETY: the thread is there, by the caller's word.
        unsafe { libc::pthread_kill(self.0 as libc::pthread_t, libc::SIGURG) };
    }
}

impl Cpu {
    /// Takes over the signals.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn new() -> Result<Cpu, Error> {
        let stack = Mapping::guarded(STACK)?;
        let on = libc::stack_t {
            ss_sp: stack.inside().start as *mut c_void,
            ss_size: STACK,
            ss_flags: 0,
        };
        // SAFETY: the stack lives as long as the `Cpu`, and guest code runs in no other time.
        if unsafe { libc::sigaltstack(&raw const on, ptr::null_mut()) } != 0 {
            return Err(Error::last("a stack for signals", STACK));
        }
        let handler: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = on_signal;
        // SAFETY: all-zero is a valid sigaction.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handler as usize;
        // An interruption that comes while the process works for the guest is none of what it works on.
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESTART;
        // One at a time: the handler changes what the next would look at.
        // SAFETY: the set is ours.
        unsafe { libc::sigfillset(&raw mut action.sa_mask) };
        for signal in STOPS.into_iter().chain([ENTER]) {
            // SAFETY: the handler touches its arguments, `RUNNING` and `THREAD` alone.
            if unsafe { libc::sigaction(signal, &raw const action, ptr::null_mut()) } != 0 {
                return Err(Error::last("a signal's handler", 0));
            }
        }
        Ok(Cpu {
            running: Box::new(UnsafeCell::new(Running {
                guest: Guest::NEW,
                own: Own {
                    process: u64::from(std::process::id()),
                    // SAFETY: it only asks.
                    thread: unsafe { libc::gettid() } as u64,
                    ..Own::default()
                },
                inside: 0,
                stop: Stop::Interrupted,
                called: None,
                thread: 0,
                borrowed: ptr::null_mut(),
            })),
            _stack: stack,
            this_thread_only: PhantomData,
        })
    }

    /// Lets the stubs of calls come here, whose save area is at `save`. Returns what is to be at `save::CALL` there.
    pub(crate) fn take_calls(&mut self, save: u64) -> u64 {
        self.running.get_mut().borrowed = (save + save::GENERAL as u64) as *mut u64;
        rootstock_call as *const () as u64
    }
}

impl Drop for Cpu {
    /// An interruption may come too late, and its handler's stack goes now: it runs where the thread is then.
    fn drop(&mut self) {
        let off = libc::stack_t {
            ss_sp: ptr::null_mut(),
            ss_size: 0,
            ss_flags: libc::SS_DISABLE,
        };
        // SAFETY: no handler runs now, as this is none.
        unsafe { libc::sigaltstack(&raw const off, ptr::null_mut()) };
    }
}

impl Run for Cpu {
    fn guest(&mut self) -> &mut Guest {
        &mut self.running.get_mut().guest
    }

    unsafe fn run(&mut self) -> Result<Stop, Error> {
        let running = self.running.get_mut();
        running.thread = thread();
        let by_stub = running.called.take() == Some(running.guest.state.pc);
        THREAD.store(running.thread, Ordering::SeqCst);
        let running = self.running.get();
        RUNNING.store(running, Ordering::SeqCst);
        // SAFETY: `on_signal` answers the signal that it raises, and the guest is the caller's word. With `by_stub` the
        // guest's PC is where a stub goes on that has come this way before.
        let called = unsafe { rootstock_enter(running.cast(), by_stub.into()) } != 0;
        RUNNING.store(ptr::null_mut(), Ordering::SeqCst);
        let running = self.running.get_mut();
        if called {
            running.stop = Stop::Call;
            running.called = Some(running.guest.state.pc);
            running.guest.lent = running.guest.state.x[16];
        }
        Ok(running.stop)
    }
}

/// TPIDR_EL0.
fn thread() -> u64 {
    let value;
    // SAFETY: it reads a register that every program may read.
    unsafe { asm!("mrs {}, tpidr_el0", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Writes TPIDR_EL0.
///
/// # Safety
/// Until it has the thread's own value again, nothing that uses a thread-local variable runs, any
/// function of the C library among them.
unsafe fn set_thread(value: u64) {
    // SAFETY: the caller's word.
    unsafe { asm!("msr tpidr_el0, {}", in(reg) value, options(nostack, preserves_flags)) };
}

/// The record `magic` in the frame of a signal.
fn record(context: &mut libc::mcontext_t, magic: u32) -> Option<*mut u32> {
    // They lie behind the last register, from the next multiple of 16 on. The field has no public name.
    let end = (&raw mut context.pstate).wrapping_add(1).cast::<u8>();
    let mut at = end
        .wrapping_add(end.addr().wrapping_neg() & 15)
        .cast::<u32>();
    loop {
        // SAFETY: the kernel ends the records with one of zeros, inside the frame.
        let found = unsafe { at.read() };
        if found == magic {
            return Some(at);
        }
        // SAFETY: a record's second word is its size.
        let size = unsafe { at.wrapping_add(1).read() };
        if found == 0 || size == 0 {
            return None;
        }
        // SAFETY: the next record, or the end, lies there.
        at = unsafe { at.byte_add(size as usize) };
    }
}

extern "C" fn on_signal(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    let lent = thread();
    let own = THREAD.load(Ordering::SeqCst);
    if own != 0 {
        // SAFETY: the value that this thread has when it runs Rust.
        unsafe { set_thread(own) };
    }
    if let Some(back) = answer(signal, info, context, lent) {
        // SAFETY: nothing follows but the return to the guest.
        unsafe { set_thread(back) };
    }
}

/// Swaps the registers. If the guest is what goes on, then with this in TPIDR_EL0.
fn answer(
    signal: c_int,
    info: *mut libc::siginfo_t,
    context: *mut c_void,
    lent: u64,
) -> Option<u64> {
    let context: *mut libc::ucontext_t = context.cast();
    // SAFETY: the kernel passes a valid context, which is this handler's alone.
    let context = unsafe { &mut (*context).uc_mcontext };
    // SAFETY: null, or the `Running` of the `Cpu::run` that waits for this handler.
    let running = unsafe { RUNNING.load(Ordering::SeqCst).as_mut() };
    let float = record(context, FLOAT)?.cast::<Float>();
    // SAFETY: the record that starts with this magic has this form.
    let float = unsafe { &mut *float };
    let Some(running) = running else {
        return stray(signal);
    };
    if running.inside == 0 {
        if signal != ENTER {
            return stray(signal);
        }
        running.inside = 1;
        let state = &running.guest.state;
        context.regs = state.x;
        context.sp = state.sp;
        context.pc = state.pc;
        context.pstate = context.pstate & !NZCV | u64::from(state.nzcv);
        (float.fpsr, float.fpcr, float.v) = (state.fpsr, state.fpcr, state.v);
        return Some(running.guest.lent);
    }
    if signal == libc::SIGURG && way().contains(&context.pc) {
        // The guest is not quite there, or no more. TPIDR_EL0 may be its own already.
        return Some(lent);
    }
    running.guest = Guest {
        state: State {
            x: context.regs,
            sp: context.sp,
            pc: context.pc,
            nzcv: (context.pstate & NZCV) as u32,
            v: float.v,
            // Code can't change it without a trap, and the CPU has not all of its bits.
            fpcr: running.guest.state.fpcr,
            fpsr: float.fpsr,
        },
        lent,
    };
    running.stop = match signal {
        libc::SIGILL => Stop::Undefined,
        libc::SIGTRAP => Stop::Breakpoint,
        libc::SIGSYS => Stop::Call,
        libc::SIGSEGV | libc::SIGBUS => Stop::Fault {
            va: address(info),
            syndrome: record(context, SYNDROME).map_or(0, |at| {
                // SAFETY: the record has 8 bytes of ESR behind its two words.
                let syndrome = unsafe { at.wrapping_add(2).cast::<u64>().read_unaligned() };
                syndrome as u32
            }),
        },
        _ => Stop::Interrupted,
    };
    // `rootstock_enter` returns 0.
    let own = &running.own;
    context.regs[0] = 0;
    context.regs[19..].copy_from_slice(&own.x);
    (context.sp, context.pc) = (own.sp, own.x[11]);
    float.fpcr = own.fpcr as u32;
    for (v, &d) in float.v[8..16].iter_mut().zip(&own.d) {
        *v = d.into();
    }
    running.inside = 0;
    None
}

/// The address that a memory fault's signal tells.
fn address(info: *const libc::siginfo_t) -> u64 {
    // SAFETY: the kernel gives every handler a record, which nobody else has.
    let info = unsafe { &*info };
    // SAFETY: these signals have an address.
    unsafe { info.si_addr() as u64 }
}

/// A signal that no guest is the cause of. An interruption came too late; anything else is a fault of
/// this process, which ends as it would have.
fn stray(signal: c_int) -> Option<u64> {
    if signal != libc::SIGURG && signal != ENTER {
        // SAFETY: SIG_DFL is a valid handler for any of these signals.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
    None
}
