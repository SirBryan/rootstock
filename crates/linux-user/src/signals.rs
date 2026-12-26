//! Signals, as far as a program can send them to itself: what it wants done with each, which it
//! holds back, and which wait. Handlers are noted but never run.

use crate::os::Errno;

/// How many signals there are; they count from 1.
pub(crate) const COUNT: u32 = 64;
pub(crate) const SIGKILL: u32 = 9;
pub(crate) const SIGPIPE: u32 = 13;
pub(crate) const SIGALRM: u32 = 14;
pub(crate) const SIGSTOP: u32 = 19;

const DEFAULT: u64 = 0;
const IGNORE: u64 = 1;

/// SIGCHLD, SIGCONT, SIGURG and SIGWINCH do nothing by default.
const HARMLESS: u64 = bit(17) | bit(18) | bit(23) | bit(28);
/// SIGSTOP, SIGTSTP, SIGTTIN and SIGTTOU stop the process by default.
const STOPPING: u64 = bit(SIGSTOP) | bit(20) | bit(21) | bit(22);
const UNBLOCKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP);

/// arm64's `struct sigaction` as the kernel has it: handler, flags, restorer, mask.
pub(crate) type Action = [u64; 4];

#[derive(Debug)]
pub(crate) struct Signals {
    actions: [Action; COUNT as usize],
    blocked: u64,
    /// Sent, and not yet acted on. None of them has a handler.
    pending: u64,
    /// The stack for handlers, as arm64's `struct sigaltstack` has it: address, flags, size.
    pub(crate) stack: [u64; 3],
}

/// A signal can't be acted on here: it has a handler, or would stop the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unsupported;

impl Signals {
    pub(crate) fn new() -> Signals {
        Signals {
            actions: [[0; 4]; COUNT as usize],
            blocked: 0,
            pending: 0,
            stack: [0, 2, 0],
        }
    }

    pub(crate) fn action(&self, signal: u32) -> Result<Action, Errno> {
        let index = signal.checked_sub(1).ok_or(Errno::EINVAL)?;
        self.actions
            .get(index as usize)
            .copied()
            .ok_or(Errno::EINVAL)
    }

    /// Sets the action of a signal that has one.
    pub(crate) fn set_action(&mut self, signal: u32, action: Action) -> Result<(), Unsupported> {
        match action[0] {
            DEFAULT => {}
            IGNORE => self.pending &= !bit(signal),
            _ if self.pending & bit(signal) != 0 => return Err(Unsupported),
            _ => {}
        }
        self.actions[signal as usize - 1] = action;
        Ok(())
    }

    pub(crate) fn blocked(&self) -> u64 {
        self.blocked
    }

    pub(crate) fn block(&mut self, signals: u64) {
        self.blocked = signals & !UNBLOCKABLE;
    }

    /// Sends a signal that has an action. It takes effect with [`Signals::fatal`].
    pub(crate) fn send(&mut self, signal: u32) -> Result<(), Unsupported> {
        match self.actions[signal as usize - 1][0] {
            IGNORE => Ok(()),
            DEFAULT if bit(signal) & HARMLESS != 0 => Ok(()),
            DEFAULT if bit(signal) & STOPPING == 0 => {
                self.pending |= bit(signal);
                Ok(())
            }
            _ => Err(Unsupported),
        }
    }

    /// The signal that ends the process now. Every one that waits does, once it isn't held back.
    pub(crate) fn fatal(&self) -> Option<u32> {
        let due = self.pending & !self.blocked;
        (due != 0).then(|| due.trailing_zeros() + 1)
    }
}

const fn bit(signal: u32) -> u64 {
    1 << (signal - 1)
}
