//! The ways out that translated code does not choose. A signal's handler copies the CPU's registers
//! from the signal's context into the frame, and returns to the end of the way out.

use std::cell::{Cell, OnceCell};
use std::ops::Range;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{Ordering, compiler_fence};

use libc::{SIGBUS, SIGFPE, SIGSEGV, SIGTRAP, c_int, c_void, siginfo_t};
use runtime::Left;

use super::context::Context;
use super::way::Way;
use super::{RETURNS, Thread, empty_returns};
use crate::memory::{Error, Mapping};

/// Sent to a thread to interrupt it. Its usual effect is none, so one that comes late harms nobody.
const INTERRUPT: c_int = libc::SIGURG;
const SIGNALS: [c_int; 5] = [SIGSEGV, SIGBUS, SIGTRAP, SIGFPE, INTERRUPT];

/// EFLAGS' resume flag.
const RESUME_FLAG: u64 = 1 << 16;

/// Bytes of the stack the handlers run on: `rsp` is the return stack's.
const STACK: usize = 1 << 16;

/// The entry a thread is in, for its signal handlers.
pub(crate) struct Inside {
    way: *mut Way,
    /// Where translated code is.
    units: Range<u64>,
    /// The return stack.
    returns: Range<u64>,
    /// `rsp` when it is empty.
    empty: u64,
    /// [`upper_vectors`](super::context::upper_vectors), if units use them.
    upper: Option<usize>,
    /// How many instructions are still to run, each with a trap behind it. 0: no trap was asked for.
    pub(crate) traps: Cell<u32>,
    /// The instruction to stop at, whatever is left of them.
    until: Option<u64>,
    /// Why it ended, if it was a signal.
    pub(crate) left: Cell<Option<Left>>,
}

thread_local! {
    static INSIDE: Cell<*const Inside> = const { Cell::new(ptr::null()) };
    /// Goes back to the system when the thread ends.
    static HANDLERS_STACK: OnceCell<HandlersStack> = const { OnceCell::new() };
}

/// What was done with each of [`SIGNALS`] before.
static BEFORE: OnceLock<Vec<libc::sigaction>> = OnceLock::new();

impl Inside {
    pub(crate) fn new(thread: &Thread, way: *mut Way, traps: u32, until: Option<u64>) -> Inside {
        Inside {
            way,
            traps: Cell::new(traps),
            until,
            units: thread.code.units(),
            returns: thread.returns.inside(),
            empty: empty_returns(&thread.returns),
            upper: thread.upper,
            left: Cell::new(None),
        }
    }

    /// Lets signal handlers on this thread see it, until [`Inside::withdraw`].
    pub(crate) fn publish(&self) {
        // A handler runs on this thread, so the order of the instructions is all that counts.
        compiler_fence(Ordering::SeqCst);
        INSIDE.set(self);
        compiler_fence(Ordering::SeqCst);
    }

    pub(crate) fn withdraw() {
        compiler_fence(Ordering::SeqCst);
        INSIDE.set(ptr::null());
    }

    /// Ends the entry: the registers go into the frame, and the thread out of translated code.
    fn leave(&self, cpu: &mut Context<'_>, left: Left) {
        // SAFETY: `prepare` filled it for the entry this thread is in.
        let frame = unsafe { (*self.way).frame };
        // SAFETY: that entry has it alone, and is waiting for this handler.
        let frame = unsafe { &mut *frame };
        cpu.store(frame, self.upper);
        // The CPU sets it in the copy it saves, so that a fault's instruction does not stop at a
        // breakpoint twice. The code never had it set.
        frame.eflags &= !RESUME_FLAG;
        self.left.set(Some(left));
        cpu.leave();
    }

    /// `rsp` for the same access to an emptied return stack, if `va` is in one of the pages around it
    /// and `rsp` got there too.
    ///
    /// The stack holds whole pairs, so the first half of one is what finds no room, and starts over in
    /// an empty stack. `rsp` may already have moved for it.
    fn emptied(&self, va: u64, rsp: u64) -> Option<u64> {
        let Range { start, end } = self.returns;
        let near = |va: u64, of: u64| va.abs_diff(of) <= 16;
        let below = va < start && near(va, start) && near(rsp, start);
        let above = va >= end && near(va, end) && near(rsp, end);
        let edge = if below {
            start
        } else if above {
            end
        } else {
            return None;
        };
        Some(self.empty.wrapping_add(rsp).wrapping_sub(edge))
    }
}

const _: () = assert!(
    RETURNS.is_multiple_of(16),
    "a return stack holds whole pairs"
);

/// Makes the current thread ready for signals from translated code, and the process, once.
pub(crate) fn install() -> Result<(), Error> {
    HANDLERS_STACK.with(|stack| {
        if stack.get().is_none() {
            // Nothing else sets it on this thread.
            let _ = stack.set(HandlersStack::new()?);
        }
        Ok(())
    })?;
    let mut failed = None;
    BEFORE.get_or_init(|| {
        SIGNALS
            .into_iter()
            .map(|signal| {
                let before = handle_with_ours(signal);
                before.unwrap_or_else(|error| {
                    failed = Some(error);
                    default_action()
                })
            })
            .collect()
    });
    failed.map_or(Ok(()), Err)
}

fn default_action() -> libc::sigaction {
    // SAFETY: plain numbers, for which zero is a value: the default action, no flags and no mask.
    unsafe { std::mem::zeroed() }
}

fn handle_with_ours(signal: c_int) -> Result<libc::sigaction, Error> {
    let mut before = default_action();
    let mut ours = default_action();
    let handler: unsafe extern "C" fn(c_int, *mut siginfo_t, *mut c_void) = handle;
    ours.sa_sigaction = handler as libc::sighandler_t;
    ours.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESTART;
    // One handler at a time on the one stack they have.
    // SAFETY: the mask is `ours`'s own.
    unsafe { libc::sigfillset(&raw mut ours.sa_mask) };
    // SAFETY: `handle` does only what a handler may, and both structures are here.
    if unsafe { libc::sigaction(signal, &raw const ours, &raw mut before) } != 0 {
        return Err(Error::last("handling a signal", 0));
    }
    Ok(before)
}

pub(crate) fn interrupt(thread: libc::pthread_t) {
    // SAFETY: the caller holds the lock under which a thread says that it is about to end.
    unsafe { libc::pthread_kill(thread, INTERRUPT) };
}

/// Runs on a stack of its own, with all signals held back. It may have interrupted anything, so it
/// neither allocates nor locks.
unsafe extern "C" fn handle(signal: c_int, _: *mut siginfo_t, context: *mut c_void) {
    // SAFETY: if it is set, `enter` is on this thread's stack and has not come back.
    let inside = unsafe { INSIDE.get().as_ref() };
    // SAFETY: the system's own, for this handler alone to use until it returns.
    let mut cpu = unsafe { Context::new(context) };
    let Some(inside) = inside else {
        // An interruption is remembered for the next entry.
        if signal != INTERRUPT {
            as_before(signal);
        }
        return;
    };
    let in_unit = inside.units.contains(&cpu.rip());
    match signal {
        INTERRUPT if in_unit => inside.leave(&mut cpu, Left::Interrupted),
        // SAFETY: the way of this entry. Whoever sent the signal set the flag for the next one, for the
        // case that this one is already on its way out.
        INTERRUPT => unsafe { Way::turn_back(inside.way) },
        SIGTRAP if inside.traps.get() > 1 && in_unit && inside.until != Some(cpu.rip()) => {
            inside.traps.update(|left| left - 1);
        }
        SIGTRAP if inside.traps.get() != 0 && in_unit => inside.leave(&mut cpu, Left::Interrupted),
        // The one instruction went to a stub, or was the way back itself: that is why it leaves.
        SIGTRAP if inside.traps.get() != 0 => cpu.clear_trap(),
        SIGSEGV | SIGBUS if in_unit => {
            let access = cpu.fault();
            match access.and_then(|access| inside.emptied(access.va, cpu.rsp())) {
                Some(rsp) => cpu.set_rsp(rsp),
                None => inside.leave(&mut cpu, Left::Fault(access)),
            }
        }
        SIGFPE if in_unit && cpu.is_float() => inside.leave(&mut cpu, Left::Float),
        _ => as_before(signal),
    }
}

/// Not ours: from here on the signal does what it did before.
fn as_before(signal: c_int) {
    let before = SIGNALS
        .into_iter()
        .zip(BEFORE.get().into_iter().flatten())
        .find_map(|(ours, before)| (ours == signal).then_some(*before))
        .unwrap_or_else(default_action);
    // SAFETY: what the system gave us, or its default.
    unsafe { libc::sigaction(signal, &raw const before, ptr::null_mut()) };
    // The instruction that faulted runs again and faults again. A trap comes after its instruction, so
    // it is sent again, and arrives when this handler returns.
    if signal == SIGTRAP {
        // SAFETY: it sends this thread a signal.
        unsafe { libc::raise(signal) };
    }
}

/// The stack the current thread's handlers run on.
struct HandlersStack {
    _memory: Mapping,
}

impl HandlersStack {
    fn new() -> Result<HandlersStack, Error> {
        let memory = Mapping::guarded(STACK)?;
        let stack = libc::stack_t {
            ss_sp: memory.inside().start as *mut c_void,
            ss_size: STACK,
            ss_flags: 0,
        };
        set_stack(&stack)?;
        Ok(HandlersStack { _memory: memory })
    }
}

impl Drop for HandlersStack {
    fn drop(&mut self) {
        let none = libc::stack_t {
            ss_sp: ptr::null_mut(),
            // macOS checks it even here.
            ss_size: STACK,
            ss_flags: libc::SS_DISABLE,
        };
        // It cannot fail outside a handler.
        let _ = set_stack(&none);
    }
}

fn set_stack(stack: &libc::stack_t) -> Result<(), Error> {
    // SAFETY: the memory is a `HandlersStack`'s, which takes it back from the system before it goes.
    if unsafe { libc::sigaltstack(stack, ptr::null_mut()) } != 0 {
        return Err(Error::last("setting the stack for signals", STACK));
    }
    Ok(())
}
