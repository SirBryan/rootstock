//! What a thread needs to run translated code: the way in and out, a return stack, and the ways out
//! that code does not choose, a fault and an interruption.
//!
//! [`Thread::enter`] is a hot path.

mod context;
mod signals;
#[cfg(test)]
mod tests;
mod way;

use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use runtime::{Frame, Left};
use state::Vcpu;
use unit::Stub;

use crate::code::{self, Code};
use crate::memory::{Error, Mapping};
use signals::Inside;
use way::Way;
pub(crate) use way::{LEFT, way_from_call, way_from_jump};

/// Bytes of a return stack: 4096 pairs. A push into the page below empties it.
const RETURNS: usize = 1 << 16;

/// Runs translated code on the thread that made it.
///
/// It keeps its own data in the last [`Thread::REGS`] of [`state::Private::regs`].
pub struct Thread {
    code: Code,
    returns: Mapping,
    selectors: [u64; 2],
    shared: Arc<Shared>,
    /// The signals' stack, and the thread to interrupt, are the current thread's.
    this_thread_only: PhantomData<*const ()>,
}

/// Interrupts a [`Thread`] from any other one.
#[derive(Clone)]
pub struct Interrupter(Arc<Shared>);

struct Shared {
    /// Asked for, and not yet reported by [`Thread::enter`].
    interrupt: AtomicBool,
    /// Whom to send the signal, while there is a [`Thread`].
    thread: Mutex<Option<libc::pthread_t>>,
}

impl Interrupter {
    /// Makes [`Thread::enter`] return [`Left::Interrupted`]: the call that runs now, or else the next
    /// one. Several of these before that are one.
    pub fn interrupt(&self) {
        self.0.interrupt.store(true, Ordering::SeqCst);
        let thread = self.0.thread.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(thread) = *thread {
            signals::interrupt(thread);
        }
    }
}

impl Thread {
    /// How many of a vCPU's [`state::Private::regs`] this takes, from the end.
    pub const REGS: usize = way::REGS;

    /// For the current thread and the units in `code`.
    ///
    /// The first call in a process takes over SIGSEGV, SIGBUS, SIGTRAP and SIGURG. What does not come
    /// from translated code still goes to who had them before.
    ///
    /// # Errors
    /// What the system says.
    pub fn new(code: Code) -> Result<Thread, Error> {
        let returns = Mapping::guarded(RETURNS)?;
        let lookup = code.address(Stub::Lookup).unwrap_or_default();
        let empty = empty_returns(&returns) as *mut [u64; 2];
        // SAFETY: the last 16 bytes of the stack, which nobody uses yet. No instruction has address 1.
        unsafe { empty.write([1, lookup]) };
        signals::install()?;
        // SAFETY: it only asks who is running.
        let this = unsafe { libc::pthread_self() };
        Ok(Thread {
            code,
            returns,
            selectors: way::selectors(),
            shared: Arc::new(Shared {
                interrupt: AtomicBool::new(false),
                thread: Mutex::new(Some(this)),
            }),
            this_thread_only: PhantomData,
        })
    }

    #[must_use]
    pub fn interrupter(&self) -> Interrupter {
        Interrupter(Arc::clone(&self.shared))
    }

    /// [`runtime::Host::empty_returns`], for the one stack there is.
    #[must_use]
    pub fn empty_returns(&self) -> u64 {
        empty_returns(&self.returns)
    }

    /// [`runtime::Host::enter`]. It sets `rbp` itself, and leaves [`Frame::v`] alone from `xmm16` on.
    /// [`Frame::TRAP`] is good for one entry and comes back clear.
    ///
    /// A fault whose address the CPU does not tell has [`u64::MAX`] for it, and counts as a load. x86
    /// tells none when the address is not canonical (bits 63 to 47 differ), nor when an instruction
    /// that wants an aligned address gets another one.
    ///
    /// # Safety
    ///
    /// `frame.rip` is in a unit that keeps to docs/interfaces.md, and the other registers are what it
    /// is entered with. All it reads and writes beside the vCPU and the return stack is guest memory.
    pub unsafe fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left {
        let state = way::state(vcpu);
        frame.gpr[usize::from(state::host::STATE)] = state as u64;
        let trap = frame.eflags & Frame::TRAP != 0;
        // SAFETY: the vCPU is borrowed for the whole of this call.
        let way = unsafe { Way::prepare(state, frame, self.selectors) };
        let inside = Inside::new(self, way, trap);
        inside.publish();
        // An interruption that comes later finds `inside`, and turns the thread back on its way in.
        if !self.shared.interrupt.load(Ordering::SeqCst) {
            // SAFETY: `prepare` was just called, and the rest is the caller's word.
            unsafe { way::enter(state) };
        }
        Inside::withdraw();
        // SAFETY: `prepare` filled it, and nobody uses it now.
        let number = unsafe { (*way).left } as u32;
        let left = match (inside.left.get(), code::stub(number)) {
            (Some(left), _) => left,
            (None, Some(stub)) => Left::Stub(stub),
            // It never got in, and the frame is as it was.
            (None, None) => Left::Interrupted,
        };
        if left == Left::Interrupted {
            self.shared.interrupt.store(false, Ordering::SeqCst);
        }
        frame.eflags &= !Frame::TRAP;
        left
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        let thread = &self.shared.thread;
        *thread.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// The last pair of the stack.
fn empty_returns(returns: &Mapping) -> u64 {
    returns.inside().end - 16
}
