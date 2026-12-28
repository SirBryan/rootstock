//! Guest memory: at the addresses the guest uses, which are used as they are.

use std::ops::Range;
use std::ptr::NonNull;

#[cfg(target_arch = "x86_64")]
use cache::Cache;
use libc::{MAP_FAILED, MAP_FIXED, PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE};
#[cfg(target_arch = "x86_64")]
use linux_user::{Fault, Memory, Refused};
use linux_user::{Rights, Space};
#[cfg(target_arch = "x86_64")]
use runtime::PAGE_WORDS;

use crate::memory::{Error, FLAGS, Mapping, PAGE};

/// What a guest has mapped. Everything else it can name faults, or is the process's own.
///
/// The CPU checks loads and stores against the rights here, as the pages have the same ones. An x86-64
/// one is never let to run them: there a right to execute only counts in `Guest::code`.
pub(crate) struct Guest {
    /// The addresses nobody else gets, for as long as this lives.
    reserved: Vec<Mapping>,
    /// The same ones. The rights mean nothing.
    ours: Space,
    mapped: Space,
}

impl Guest {
    /// Nothing mapped yet, with `arena` kept for the guest. Its ends are multiples of 4096, as are all
    /// others here.
    ///
    /// # Errors
    /// [`Error::Taken`] if any of these addresses is in use, or none a process can have.
    pub(crate) fn new(arena: Range<u64>) -> Result<Guest, Error> {
        let mut guest = Guest {
            reserved: Vec::new(),
            ours: Space::default(),
            mapped: Space::default(),
        };
        guest.reserve(&arena)?;
        Ok(guest)
    }

    /// Puts zeroed pages at `range`, in place of any the guest had there.
    ///
    /// # Errors
    /// [`Error::Taken`] if the process has something of its own there, or what the system says.
    pub(crate) fn map(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Error> {
        self.reserve(&range)?;
        fresh(&range, access(rights))?;
        self.mapped.set(range, Some(rights));
        Ok(())
    }

    /// Takes away the pages in `range`, whose addresses stay the guest's.
    ///
    /// # Errors
    /// [`Error::Taken`] if part of it never was the guest's, or what the system says.
    pub(crate) fn unmap(&mut self, range: Range<u64>) -> Result<(), Error> {
        self.has(&self.ours, &range)?;
        fresh(&range, PROT_NONE)?;
        self.mapped.set(range, None);
        Ok(())
    }

    /// Changes what the guest may do with pages it has mapped.
    ///
    /// # Errors
    /// [`Error::Taken`] if part of it is not mapped, or what the system says.
    pub(crate) fn protect(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Error> {
        self.has(&self.mapped, &range)?;
        let len = (range.end - range.start) as usize;
        // SAFETY: pages of the guest, into which no reference points.
        if unsafe { libc::mprotect(range.start as *mut _, len, access(rights)) } != 0 {
            return Err(Error::last("protecting guest memory", len));
        }
        self.mapped.set(range, Some(rights));
        Ok(())
    }

    /// Takes the pages at `from` to `to`, of which the guest has mapped nothing, with zeroed ones behind
    /// them if it is longer. No byte is copied: the system changes its page tables.
    ///
    /// # Errors
    /// [`Error::Taken`] if `from` is not mapped with the same rights throughout or part of `to` is the
    /// process's, or what the system says. Then nothing changed.
    #[cfg(target_os = "linux")]
    pub(crate) fn relocate(&mut self, from: Range<u64>, to: Range<u64>) -> Result<(), Error> {
        use libc::{MREMAP_FIXED, MREMAP_MAYMOVE};
        let rights = self.mapped.rights(&from);
        let rights = rights.ok_or_else(|| Error::Taken(from.clone()))?;
        self.reserve(&to)?;
        let old = (from.end - from.start) as usize;
        let new = (to.end - to.start) as usize;
        let at = to.start as *mut libc::c_void;
        let flags = MREMAP_MAYMOVE | MREMAP_FIXED;
        // SAFETY: both are the guest's own addresses, into which no reference points, and what is at `to`
        // only keeps others away.
        let got = unsafe { libc::mremap(from.start as *mut _, old, new, flags, at) };
        if got == MAP_FAILED {
            let error = Error::last("moving guest memory", old);
            // It may have made room there first.
            fresh(&to, PROT_NONE)?;
            return Err(error);
        }
        self.mapped.set(from.clone(), None);
        self.mapped.set(to, Some(rights));
        // Nobody has taken these addresses since: the system gives out higher ones by itself, and only this
        // guest names them.
        fresh(&from, PROT_NONE)
    }

    /// Only Linux has a call for it.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn relocate(&mut self, from: Range<u64>, _: Range<u64>) -> Result<(), Error> {
        Err(Error::Taken(from))
    }

    /// Copies from memory the guest may read.
    ///
    /// # Errors
    /// The first address it may not. Then nothing is copied.
    pub(crate) fn read(&self, va: u64, to: &mut [u8]) -> Result<(), u64> {
        self.check(va, to.len(), |rights| rights.read)?;
        let Some(from) = NonNull::new(va as *mut u8) else {
            return Err(va);
        };
        // SAFETY: mapped to be read, as was just checked, and no reference points into guest memory, `to`
        // included.
        unsafe { from.copy_to_nonoverlapping(NonNull::from(&mut *to).cast(), to.len()) };
        Ok(())
    }

    /// Copies to memory the guest may write.
    ///
    /// # Errors
    /// The first address it may not. Then nothing is copied.
    pub(crate) fn write(&mut self, va: u64, from: &[u8]) -> Result<(), u64> {
        self.check(va, from.len(), |rights| rights.write)?;
        let Some(to) = NonNull::new(va as *mut u8) else {
            return Err(va);
        };
        // SAFETY: mapped to be written, as was just checked, and no reference points into guest memory,
        // `from` included.
        unsafe { to.copy_from_nonoverlapping(NonNull::from(from).cast(), from.len()) };
        Ok(())
    }

    /// The bytes themselves, if the guest may write them all. It doesn't run while they are borrowed.
    pub(crate) fn bytes(&mut self, va: u64, len: usize) -> Option<&mut [u8]> {
        self.check(va, len, |rights| rights.write).ok()?;
        let at = NonNull::new(va as *mut u8)?;
        // SAFETY: mapped to be written, as was just checked, and new pages are zeroed. Nobody else accesses them: a guest
        // has one thread, which is this one, and every other access here borrows `self`.
        Some(unsafe { std::slice::from_raw_parts_mut(at.as_ptr(), len) })
    }

    /// Stores the lowest `bytes` of `new` if memory has those of `old`, in one step. Returns what it had.
    /// All of them lie inside 16 aligned ones.
    ///
    /// # Errors
    /// The first address the guest may not write.
    pub(crate) fn exchange(
        &mut self,
        va: u64,
        bytes: usize,
        old: u128,
        new: u128,
    ) -> Result<u128, u64> {
        self.check(va, bytes, |rights| rights.write)?;
        // SAFETY: mapped to be written, as was just checked, and so are the 16 bytes around it, which are
        // on the same page. No reference points into guest memory. ARM code needs the instruction as well.
        Ok(unsafe { runtime::exchange(va as *mut u8, bytes, old, new) })
    }

    /// Whether the guest may run the whole page at `page`.
    ///
    /// # Errors
    /// The first address it may not.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn may_run(&self, page: u64) -> Result<(), u64> {
        self.check(page, PAGE_WORDS * size_of::<u32>(), |rights| rights.execute)
    }

    /// Copies the words of the page at `page`, if the guest may run them.
    ///
    /// # Errors
    /// The first address it may not. Then nothing is copied.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn code(&self, page: u64, to: &mut [u32; PAGE_WORDS]) -> Result<(), u64> {
        self.may_run(page)?;
        // SAFETY: as in `read`; who may run it may read it. Every whole page is aligned.
        unsafe { (page as *const [u32; PAGE_WORDS]).copy_to_nonoverlapping(to, 1) };
        Ok(())
    }

    /// Whether the guest may run what is at `va`.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn runs(&self, va: u64) -> bool {
        self.check(va, 1, |rights| rights.execute).is_ok()
    }

    fn check(&self, va: u64, len: usize, allowed: fn(Rights) -> bool) -> Result<(), u64> {
        let usable = self.mapped.usable(va, len as u64, allowed);
        if usable == len as u64 {
            Ok(())
        } else {
            Err(va + usable)
        }
    }

    fn has(&self, space: &Space, range: &Range<u64>) -> Result<(), Error> {
        let len = range.end.saturating_sub(range.start);
        if len != 0 && space.usable(range.start, len, |_| true) == len {
            Ok(())
        } else {
            Err(Error::Taken(range.clone()))
        }
    }

    /// Makes what is not the guest's yet of `range` its own, or nothing.
    fn reserve(&mut self, range: &Range<u64>) -> Result<(), Error> {
        let whole = |at: u64| at.is_multiple_of(PAGE as u64);
        if range.is_empty() || !whole(range.start) || !whole(range.end) {
            return Err(Error::Taken(range.clone()));
        }
        let mut new = Vec::new();
        let mut at = range.start;
        let end = range.end..range.end;
        for ours in self.ours.mapped(range).into_iter().chain([end]) {
            if at < ours.start {
                new.push(Mapping::reserved(at..ours.start)?);
            }
            at = ours.end;
        }
        self.reserved.append(&mut new);
        self.ours.set(range.clone(), Some(Rights::READ_WRITE));
        Ok(())
    }
}

/// What the CPU is told of the guest's rights.
fn access(rights: Rights) -> i32 {
    let run = if cfg!(target_arch = "aarch64") && rights.execute {
        PROT_EXEC
    } else {
        0
    };
    match rights {
        Rights { write: true, .. } => PROT_READ | PROT_WRITE | run,
        Rights { read: false, .. } => PROT_NONE,
        _ => PROT_READ | run,
    }
}

/// Puts new pages at `range`, which is reserved.
fn fresh(range: &Range<u64>, access: i32) -> Result<(), Error> {
    let len = (range.end - range.start) as usize;
    let at = range.start as *mut _;
    // SAFETY: the guest's own addresses, into which no reference points.
    let got = unsafe { libc::mmap(at, len, access, FLAGS | MAP_FIXED, -1, 0) };
    if got == MAP_FAILED {
        return Err(Error::last("mapping guest memory", len));
    }
    Ok(())
}

/// Guest memory whose code is translated. An address is its page's frame as well, so whoever changes what
/// one means says that its bytes may have changed.
#[cfg(target_arch = "x86_64")]
pub(crate) struct Translated<'a> {
    pub(crate) guest: Guest,
    pub(crate) cache: &'a Cache,
}

#[cfg(target_arch = "x86_64")]
impl Translated<'_> {
    fn changed(&self, range: &Range<u64>) {
        // Nobody waits for the units to be free: the vCPU is out of them until it asks for one again.
        let _ = self
            .cache
            .drop_frames(range.start & !(cache::PAGE - 1)..=range.end - 1);
    }
}

#[cfg(target_arch = "x86_64")]
impl Memory for Translated<'_> {
    fn read(&mut self, address: u64, to: &mut [u8]) -> Result<(), Fault> {
        self.guest.read(address, to).map_err(|_| Fault)
    }

    fn write(&mut self, address: u64, from: &[u8]) -> Result<(), Fault> {
        self.guest.write(address, from).map_err(|_| Fault)
    }

    fn bytes(&mut self, address: u64, length: usize) -> Option<&mut [u8]> {
        self.guest.bytes(address, length)
    }

    fn map(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused> {
        self.guest.map(range.clone(), rights).map_err(|_| Refused)?;
        self.changed(&range);
        Ok(())
    }

    fn unmap(&mut self, range: Range<u64>) -> Result<(), Refused> {
        self.guest.unmap(range.clone()).map_err(|_| Refused)?;
        self.changed(&range);
        Ok(())
    }

    fn protect(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused> {
        self.guest
            .protect(range.clone(), rights)
            .map_err(|_| Refused)?;
        self.changed(&range);
        Ok(())
    }

    fn relocate(&mut self, from: Range<u64>, to: Range<u64>) -> Result<(), Refused> {
        self.guest
            .relocate(from.clone(), to.clone())
            .map_err(|_| Refused)?;
        self.changed(&from);
        self.changed(&to);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    const RW: Rights = Rights::READ_WRITE;
    const NONE: Rights = Rights {
        read: false,
        write: false,
        execute: false,
    };
    const READ: Rights = Rights { read: true, ..NONE };
    const CODE: Rights = Rights {
        execute: true,
        ..READ
    };

    /// A guest address with nothing of the process around it, and another one for each call, as tests
    /// may share a process.
    pub(crate) fn nowhere() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(0x60_0000_0000);
        NEXT.fetch_add(1 << 30, Ordering::Relaxed)
    }

    /// One mapping to read and write, and all of its guest's.
    pub(crate) fn data(at: u64, len: u64) -> Guest {
        let mut guest = Guest::new(at..at + len).unwrap();
        guest.map(at..at + len, RW).unwrap();
        guest
    }

    #[test]
    fn memory_is_where_the_guest_wants_it() {
        let at = nowhere();
        let mut guest = data(at, 8192);
        guest.write(at + 4095, &[1, 2]).unwrap();
        // SAFETY: mapped, and nothing writes it now.
        assert_eq!(unsafe { ((at + 4096) as *const u8).read() }, 2);
        let mut two = [0; 2];
        guest.read(at + 4095, &mut two).unwrap();
        assert_eq!(two, [1, 2]);
    }

    #[test]
    fn an_access_without_the_right_names_the_first_such_address() {
        let at = nowhere();
        let mut guest = Guest::new(at..at + 0x10000).unwrap();
        guest.map(at + 0x1000..at + 0x2000, RW).unwrap();
        guest.map(at + 0x2000..at + 0x3000, READ).unwrap();
        guest.map(at + 0x3000..at + 0x4000, NONE).unwrap();
        assert_eq!(guest.write(at + 0x1ffe, &[1; 4]), Err(at + 0x2000));
        assert_eq!(guest.read(at + 0x1ffe, &mut [0; 4]), Ok(()));
        assert_eq!(guest.read(at + 0x2ffe, &mut [0; 4]), Err(at + 0x3000));
        assert_eq!(guest.read(at + 0xffe, &mut [0; 4]), Err(at + 0xffe));
        assert_eq!(guest.read(u64::MAX, &mut [0; 4]), Err(u64::MAX));
        assert_eq!(guest.read(0, &mut [0; 4]), Err(0));
        let mut last = [9; 2];
        guest.read(at + 0x1ffe, &mut last).unwrap();
        assert_eq!(last, [0; 2], "nothing was written");
        assert!(guest.bytes(at + 0x1ffe, 4).is_none());
        guest.bytes(at + 0x1ffe, 2).unwrap().fill(7);
        guest.read(at + 0x1ffe, &mut last).unwrap();
        assert_eq!(last, [7; 2]);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn only_a_page_the_guest_may_run_is_code() {
        let at = nowhere();
        let mut guest = data(at, 0x8000);
        guest.write(at + 4, &7u32.to_le_bytes()).unwrap();
        let mut words = [0; PAGE_WORDS];
        assert_eq!(guest.code(at, &mut words), Err(at));
        guest.protect(at..at + 0x4000, CODE).unwrap();
        assert_eq!(guest.code(at, &mut words), Ok(()));
        assert_eq!(words[..3], [0, 7, 0]);
        assert_eq!(guest.write(at, &[1]), Err(at), "no right to write");
    }

    #[test]
    fn new_pages_are_zero_and_taken_ones_stay_the_guests() {
        let at = nowhere();
        let mut guest = data(at, 0x3000);
        for page in [at, at + 0x1000, at + 0x2000] {
            guest.write(page, &[7]).unwrap();
        }
        guest.unmap(at..at + 0x1000).unwrap();
        guest.map(at + 0x1000..at + 0x2000, RW).unwrap();
        assert_eq!(guest.read(at, &mut [0]), Err(at));
        assert!(
            matches!(Guest::new(at..at + 0x1000), Err(Error::Taken(_))),
            "still reserved"
        );
        let mut bytes = [9; 2];
        guest.read(at + 0x1000, &mut bytes[..1]).unwrap();
        guest.read(at + 0x2000, &mut bytes[1..]).unwrap();
        assert_eq!(bytes, [0, 7]);
        drop(guest);
        assert!(Guest::new(at..at + 0x3000).is_ok(), "free again");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pages_move_with_what_is_in_them() {
        let at = nowhere();
        let mut guest = Guest::new(at..at + 0x10000).unwrap();
        guest.map(at..at + 0x3000, RW).unwrap();
        guest.write(at + 0xfff, &[1, 2]).unwrap();
        let (from, to) = (at..at + 0x2000, at + 0x4000..at + 0x8000);
        guest.relocate(from.clone(), to.clone()).unwrap();
        let mut bytes = [9; 3];
        guest.read(at + 0x4fff, &mut bytes[..2]).unwrap();
        guest.read(at + 0x7fff, &mut bytes[2..]).unwrap();
        assert_eq!(bytes, [1, 2, 0]);
        guest.write(at + 0x7fff, &[3]).unwrap();
        assert_eq!(guest.read(at + 0x1fff, &mut [0]), Err(at + 0x1fff));
        assert!(
            matches!(Guest::new(from.clone()), Err(Error::Taken(_))),
            "still reserved"
        );
        // Longer once more.
        let back = at + 0x8000..at + 0x10000;
        guest.relocate(to, back.clone()).unwrap();
        guest.read(at + 0xbfff, &mut bytes[..1]).unwrap();
        assert_eq!(bytes[0], 3);
        // Two kinds of rights, and no mapping at all.
        guest.protect(at + 0x9000..at + 0xa000, READ).unwrap();
        let refused = |result| matches!(result, Err(Error::Taken(_)));
        assert!(refused(guest.relocate(back, at + 0x20000..at + 0x40000)));
        assert!(refused(guest.relocate(from, at + 0x3000..at + 0x8000)));
    }

    #[test]
    fn memory_of_the_process_is_refused_and_nothing_changes() {
        let at = nowhere();
        let process = data(at + 0x4000, 0x1000);
        let mut guest = Guest::new(at..at + 0x1000).unwrap();
        // Outside the arena there is room as well, up to what the process has.
        guest.map(at..at + 0x3000, RW).unwrap();
        guest.write(at + 0x2000, &[7]).unwrap();
        let refused = |result| matches!(result, Err(Error::Taken(_)));
        assert!(refused(guest.map(at..at + 0x6000, RW)));
        assert!(refused(guest.map(at + 0x4000..at + 0x5000, RW)));
        assert!(refused(guest.unmap(at + 0x3000..at + 0x5000)));
        assert!(refused(guest.protect(at + 0x2000..at + 0x4000, RW)));
        assert!(refused(guest.map(0..0x1000, RW)));
        assert!(refused(guest.map(at + 1..at + 0x1000, RW)));
        assert!(refused(guest.map(at..at, RW)));
        let mut byte = [0];
        guest.read(at + 0x2000, &mut byte).unwrap();
        assert_eq!(byte, [7]);
        drop(process);
        guest.map(at + 0x3000..at + 0x6000, RW).unwrap();
    }

    #[test]
    fn a_page_faults_as_its_rights_say() {
        let run = if cfg!(target_arch = "aarch64") {
            PROT_EXEC
        } else {
            0
        };
        for (rights, expected) in [
            (NONE, PROT_NONE),
            (READ, PROT_READ),
            (CODE, PROT_READ | run),
            (RW, PROT_READ | PROT_WRITE),
        ] {
            assert_eq!(access(rights), expected, "{rights:?}");
        }
    }
}
