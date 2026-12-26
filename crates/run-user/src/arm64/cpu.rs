//! The way into guest code and out of it.
//!
//! The guest has every register for itself, so there is none left to come and go by. Signals do it: a
//! handler gets all registers of what it interrupted and may change them. The first signal, which the
//! process raises itself, puts the guest's registers in place of its own. What the guest stops at is
//! the second, which saves the guest's and puts the process's back.
//!
//! TPIDR_EL0 is no part of what a handler gets. Stubs keep a register of the guest's in it, and Rust
//! finds its thread by it, so it is changed first thing and last thing in the handler.

use std::arch::asm;
use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void};
use std::marker::PhantomData;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use a64_tests::State;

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
    /// Behind an `SVC`.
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
    /// The process's own registers while the guest is on the CPU.
    own: Option<Registers>,
    stop: Stop,
}

#[derive(Clone, Copy)]
struct Registers {
    general: [u64; 31],
    sp: u64,
    pc: u64,
    pstate: u64,
    float: Float,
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
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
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
                own: None,
                stop: Stop::Interrupted,
            })),
            _stack: stack,
            this_thread_only: PhantomData,
        })
    }
}

impl Run for Cpu {
    fn guest(&mut self) -> &mut Guest {
        &mut self.running.get_mut().guest
    }

    unsafe fn run(&mut self) -> Result<Stop, Error> {
        THREAD.store(thread(), Ordering::SeqCst);
        RUNNING.store(self.running.get(), Ordering::SeqCst);
        // SAFETY: it raises a signal that `on_signal` answers. The guest is the caller's word.
        unsafe { libc::raise(ENTER) };
        RUNNING.store(ptr::null_mut(), Ordering::SeqCst);
        Ok(self.running.get_mut().stop)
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

impl Registers {
    fn of(context: &libc::mcontext_t, float: &Float) -> Registers {
        Registers {
            general: context.regs,
            sp: context.sp,
            pc: context.pc,
            pstate: context.pstate,
            float: *float,
        }
    }

    fn put(&self, context: &mut libc::mcontext_t, float: &mut Float) {
        context.regs = self.general;
        context.sp = self.sp;
        context.pc = self.pc;
        context.pstate = self.pstate;
        *float = self.float;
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
    let current = Registers::of(context, float);
    let Some(own) = running.own.take() else {
        if signal != ENTER {
            return stray(signal);
        }
        running.own = Some(current);
        let state = &running.guest.state;
        let guest = Registers {
            general: state.x,
            sp: state.sp,
            pc: state.pc,
            pstate: current.pstate & !NZCV | u64::from(state.nzcv),
            float: Float {
                fpsr: state.fpsr,
                fpcr: state.fpcr,
                v: state.v,
                ..current.float
            },
        };
        guest.put(context, float);
        return Some(running.guest.lent);
    };
    running.guest = Guest {
        state: State {
            x: current.general,
            sp: current.sp,
            pc: current.pc,
            nzcv: (current.pstate & NZCV) as u32,
            v: current.float.v,
            // Code can't change it without a trap, and the CPU has not all of its bits.
            fpcr: running.guest.state.fpcr,
            fpsr: current.float.fpsr,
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
    own.put(context, float);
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
