//! Memory from the system: anywhere, or at an address the guest chose.

use std::fmt;
use std::io;
use std::ops::Range;
use std::ptr::{self, NonNull};

use libc::{MAP_ANON, MAP_FAILED, MAP_PRIVATE, PROT_NONE, PROT_READ, PROT_WRITE};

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

    /// At `at` if that is free, and elsewhere if not.
    fn map(at: *mut u8, len: usize, rights: i32) -> Result<Mapping, Error> {
        // SAFETY: without MAP_FIXED it takes no address that is in use.
        let got = unsafe { libc::mmap(at.cast(), len, rights, MAP_PRIVATE | MAP_ANON, -1, 0) };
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

/// Guest memory, at the address the guest uses, which is used as it is.
pub struct Region(Mapping);

impl Region {
    /// `len` zeroed bytes at `at`, both multiples of 4096.
    ///
    /// # Errors
    /// [`Error::Taken`] if any of these addresses is in use, or none a process can have.
    pub fn new(at: u64, len: usize) -> Result<Region, Error> {
        let mapping = Mapping::map(at as *mut u8, len, PROT_READ | PROT_WRITE)?;
        if mapping.at.as_ptr() as u64 != at {
            return Err(Error::Taken(at..at.saturating_add(len as u64)));
        }
        Ok(Region(mapping))
    }

    /// Copies from guest memory.
    ///
    /// # Errors
    /// The first address outside the region. Then nothing is copied.
    pub fn read(&self, va: u64, to: &mut [u8]) -> Result<(), u64> {
        let from = self.find(va, to.len())?;
        // SAFETY: `find` checked the range, and no reference points into guest memory, `to` included.
        unsafe { from.copy_to_nonoverlapping(NonNull::from(&mut *to).cast(), to.len()) };
        Ok(())
    }

    /// Copies to guest memory.
    ///
    /// # Errors
    /// The first address outside the region. Then nothing is copied.
    pub fn write(&mut self, va: u64, from: &[u8]) -> Result<(), u64> {
        let to = self.find(va, from.len())?;
        // SAFETY: `find` checked the range, and no reference points into guest memory, `from` included.
        unsafe { to.copy_from_nonoverlapping(NonNull::from(from).cast(), from.len()) };
        Ok(())
    }

    fn find(&self, va: u64, len: usize) -> Result<NonNull<u8>, u64> {
        let Mapping { at, len: size } = self.0;
        let offset = va
            .checked_sub(at.as_ptr() as u64)
            .filter(|&offset| offset < size as u64)
            .ok_or(va)? as usize;
        if len > size - offset {
            return Err(va + (size - offset) as u64);
        }
        // SAFETY: inside the mapping.
        Ok(unsafe { at.add(offset) })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// A guest address with nothing of the process around it, and another one for each call, as tests
    /// may share a process.
    pub(crate) fn nowhere() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(0x200_0000_0000);
        NEXT.fetch_add(1 << 30, Ordering::Relaxed)
    }

    #[test]
    fn a_region_is_where_the_guest_wants_it() {
        let at = nowhere();
        let mut region = Region::new(at, 8192).unwrap();
        region.write(at + 8190, &[1, 2]).unwrap();
        // SAFETY: the region is mapped, and nothing writes it now.
        assert_eq!(unsafe { ((at + 8191) as *const u8).read() }, 2);
        let mut two = [0; 2];
        region.read(at + 8190, &mut two).unwrap();
        assert_eq!(two, [1, 2]);
    }

    #[test]
    fn an_access_past_an_end_names_the_first_address_outside() {
        let at = nowhere();
        let mut region = Region::new(at, 4096).unwrap();
        assert_eq!(region.read(at + 4094, &mut [0; 4]), Err(at + 4096));
        assert_eq!(region.write(at - 2, &[1; 4]), Err(at - 2));
        assert_eq!(region.write(u64::MAX, &[1; 4]), Err(u64::MAX));
        let mut first = [9; 2];
        region.read(at, &mut first).unwrap();
        assert_eq!(first, [0; 2], "nothing was written");
    }

    #[test]
    fn a_taken_address_is_refused_and_what_is_there_stays() {
        let at = nowhere();
        let mut region = Region::new(at, 8192).unwrap();
        region.write(at + 4096, &[7]).unwrap();
        for other in [at, at + 4096, at - 4096] {
            let refused = Region::new(other, 8192);
            assert!(matches!(refused, Err(Error::Taken(_))), "{other:#x}");
        }
        assert!(matches!(Region::new(0, 4096), Err(Error::Taken(_))));
        let mut byte = [0];
        region.read(at + 4096, &mut byte).unwrap();
        assert_eq!(byte, [7]);
        drop(region);
        assert!(Region::new(at, 8192).is_ok(), "free again");
    }
}
