//! Memory from the system: anywhere, or at an address the guest chose.

use std::fmt;
use std::io;
use std::ops::Range;
use std::ptr::{self, NonNull};

use libc::{MAP_FAILED, PROT_NONE, PROT_READ, PROT_WRITE};

/// Memory of this process alone, of which the system promises no more than is used.
pub(crate) const FLAGS: i32 = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;

/// The host's page.
pub(crate) const PAGE: usize = 4096;

/// Why there is no host for translated code.
#[derive(Debug)]
pub enum Error {
    /// The process has something of its own at these guest addresses, or the system keeps them.
    Taken(Range<u64>),
    /// Code and tables of this many bytes do not all reach one another.
    TooLarge(usize),
    /// The system refused `attempt`.
    System {
        attempt: &'static str,
        bytes: usize,
        error: io::Error,
    },
}

impl Error {
    /// What the system says about the call that just failed.
    pub(crate) fn last(attempt: &'static str, bytes: usize) -> Error {
        Error::System {
            attempt,
            bytes,
            error: io::Error::last_os_error(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Taken(at) => write!(f, "guest addresses {at:#x?} are taken in this process"),
            Error::TooLarge(bytes) => {
                write!(f, "{bytes} bytes of code and tables are not all in reach")
            }
            Error::System {
                attempt,
                bytes,
                error,
            } => write!(f, "{attempt} ({bytes} bytes): {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::System { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// Zeroed memory of this process, given back when dropped.
pub(crate) struct Mapping {
    at: NonNull<u8>,
    len: usize,
}

impl Mapping {
    /// `len` bytes anywhere, between two pages that nobody can use.
    pub(crate) fn guarded(len: usize) -> Result<Mapping, Error> {
        let len = len.next_multiple_of(PAGE) + 2 * PAGE;
        let mapping = Mapping::map(ptr::null_mut(), len, PROT_NONE)?;
        let inside = mapping.at.as_ptr().wrapping_add(PAGE);
        // SAFETY: whole pages of the mapping just made, which nothing points into yet.
        if unsafe { libc::mprotect(inside.cast(), len - 2 * PAGE, PROT_READ | PROT_WRITE) } != 0 {
            return Err(Error::last("opening memory between guard pages", len));
        }
        Ok(mapping)
    }

    /// What [`Mapping::guarded`] put between its guard pages.
    pub(crate) fn inside(&self) -> Range<u64> {
        let start = self.at.as_ptr() as u64 + PAGE as u64;
        start..start + (self.len - 2 * PAGE) as u64
    }

    /// Its first address.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn start(&self) -> u64 {
        self.at.as_ptr() as u64
    }

    /// Keeps these addresses, both ends of which are multiples of the host's page, from anybody else.
    /// Nothing can use them.
    pub(crate) fn reserved(range: Range<u64>) -> Result<Mapping, Error> {
        let taken = || Error::Taken(range.clone());
        let len = range.end.checked_sub(range.start).ok_or_else(taken)? as usize;
        let mapping = Mapping::map(range.start as *mut u8, len, PROT_NONE)?;
        // The address was a wish; anywhere else means that it is taken.
        if mapping.at.as_ptr() as u64 != range.start {
            return Err(taken());
        }
        Ok(mapping)
    }

    /// At `at` if that is free, and elsewhere if not.
    fn map(at: *mut u8, len: usize, rights: i32) -> Result<Mapping, Error> {
        // SAFETY: without MAP_FIXED it takes no address that is in use.
        let got = unsafe { libc::mmap(at.cast(), len, rights, FLAGS, -1, 0) };
        match NonNull::new(got.cast()) {
            Some(at) if got != MAP_FAILED => Ok(Mapping { at, len }),
            _ => Err(Error::last("mapping memory", len)),
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the mapping is this value's alone. It fails for no mapping `map` made.
        unsafe { libc::munmap(self.at.as_ptr().cast(), self.len) };
    }
}
