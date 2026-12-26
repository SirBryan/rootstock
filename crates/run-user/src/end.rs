//! How a program ended.

use std::fmt;

/// How a program ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// It exited with this status.
    Status(u8),
    /// It got this signal. Handlers a program sets are never run.
    Signal {
        number: u8,
        /// The instruction it came from.
        pc: u64,
        /// The address that instruction could not access.
        va: Option<u64>,
        /// It, if it is undefined or not translated yet.
        undefined: Option<u32>,
    },
}

/// arm64 Linux's numbers.
pub(crate) const SIGILL: u8 = 4;
pub(crate) const SIGTRAP: u8 = 5;
pub(crate) const SIGBUS: u8 = 7;
pub(crate) const SIGSEGV: u8 = 11;

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            End::Status(status) => write!(f, "exited with status {status}"),
            End::Signal {
                number,
                pc,
                va,
                undefined,
            } => {
                write!(f, "ended by signal {number} at {pc:#x}")?;
                if let Some(va) = va {
                    write!(f, ", accessing {va:#x}")?;
                }
                if let Some(word) = undefined {
                    write!(f, ", where {word:#010x} is undefined")?;
                }
                Ok(())
            }
        }
    }
}
