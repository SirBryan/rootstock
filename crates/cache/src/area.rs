//! Memory with two addresses: one the cache writes through, and one that is handed out.

use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::extents::Extents;

/// A range of memory for code or for tables, at most 2 GiB less one grain.
pub struct Area {
    write: NonNull<u8>,
    run: u64,
    len: u32,
}

// SAFETY: the memory is the area's alone (`Area::new`), and has no tie to a thread.
unsafe impl Send for Area {}

/// A lookup table's entry: an ARM address and its host code. Translated code reads it with one
/// 16-byte load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C, align(16))]
pub struct Entry {
    pub pc: u64,
    pub host: u64,
}

impl Entry {
    /// What the entry `offset` bytes into its table is while it holds no code: that of an address which
    /// belongs to another entry, so nobody finds it here. An address that no instruction can have would
    /// not do, as a branch may go to any.
    #[must_use]
    pub const fn empty(offset: u32) -> Entry {
        let pc = if offset == 0 { 4 } else { 0 };
        Entry { pc, host: 0 }
    }
}

impl Area {
    /// `len` bytes that are written at `write` and read or run at `run`, by this or another CPU.
    /// `None` if it is too long, or either address is not a multiple of 64.
    ///
    /// # Safety
    ///
    /// `write` is good for writes of `len` bytes for as long as the area lives, and nothing else
    /// writes them.
    #[must_use]
    pub unsafe fn new(write: NonNull<u8>, run: u64, len: usize) -> Option<Area> {
        let len = u32::try_from(len)
            .ok()
            .filter(|&len| len <= i32::MAX as u32 - 63)?;
        let aligned = write.as_ptr() as usize % 64 == 0 && run.is_multiple_of(64);
        (aligned && run.checked_add(u64::from(len)).is_some()).then_some(Area { write, run, len })
    }

    /// The address handed out for its first byte.
    #[must_use]
    pub fn start(&self) -> u64 {
        self.run
    }

    /// Its entries, for whoever only reads them.
    pub(crate) fn entries(&self) -> Entries {
        Entries {
            from: self.write,
            run: self.run,
            len: self.len,
        }
    }

    pub(crate) fn len(&self) -> u32 {
        self.len
    }

    pub(crate) fn extents(&self) -> Extents {
        Extents::new(self.len)
    }

    /// The address handed out for the byte at `at`.
    pub(crate) fn run(&self, at: u32) -> u64 {
        self.run + u64::from(at)
    }

    /// Where `run` is in the area.
    pub(crate) fn offset(&self, run: u64) -> Option<u32> {
        let at = u32::try_from(run.checked_sub(self.run)?).ok()?;
        (at < self.len).then_some(at)
    }

    /// Copies `bytes` to `at`, where nothing runs or reads.
    pub(crate) fn copy(&mut self, at: u32, bytes: &[u8]) {
        let to = self.at(at, bytes.len());
        // SAFETY: `at` checked the range, and `bytes` is no part of the area, whose memory no
        // reference points into.
        unsafe { to.copy_from_nonoverlapping(NonNull::from(bytes).cast(), bytes.len()) };
    }

    /// Writes 4 bytes in one store, while other CPUs may be running or reading them.
    pub(crate) fn store(&mut self, at: u32, value: u32) {
        assert!(at.is_multiple_of(4), "a displacement is not aligned");
        let to = self.at(at, 4).cast::<AtomicU32>();
        // SAFETY: `at` checked the range, it is aligned, and an atomic may be shared.
        unsafe { to.as_ref() }.store(value, Ordering::Release);
    }

    /// Writes an entry in one 16-byte store, while other CPUs may be reading it.
    pub(crate) fn store_entry(&mut self, at: u32, entry: Entry) {
        assert!(at.is_multiple_of(16), "an entry is not aligned");
        let to = self.at(at, 16).cast::<Entry>();
        // SAFETY: `at` checked the range and it is aligned; only this area's holder writes it.
        unsafe { store_16(to, entry) };
    }

    /// Fills a lookup table of `len` bytes with empty entries. No CPU uses it yet.
    pub(crate) fn empty_entries(&mut self, at: u32, len: u32) {
        assert!(at.is_multiple_of(16), "an entry is not aligned");
        let to = self.at(at, len as usize).cast::<Entry>();
        for index in 0..len / size_of::<Entry>() as u32 {
            // SAFETY: `at` checked the range, which this stays in.
            let to = unsafe { to.add(index as usize) };
            // SAFETY: it is aligned, and only this area's holder writes it. Nobody reads it before the
            // caller hands the table out.
            unsafe { to.write(Entry::empty(index * size_of::<Entry>() as u32)) };
        }
    }

    /// Writes `empty` to `at` if `entry` is there.
    pub(crate) fn clear_entry(&mut self, at: u32, entry: Entry, empty: Entry) {
        assert!(at.is_multiple_of(16), "an entry is not aligned");
        let from = self.at(at, 16).cast::<Entry>();
        // SAFETY: `at` checked the range and it is aligned. Only this area's holder writes it, so the
        // read races with no write.
        if unsafe { from.read() } == entry {
            self.store_entry(at, empty);
        }
    }

    fn at(&self, at: u32, len: usize) -> NonNull<u8> {
        assert!(
            at as usize + len <= self.len as usize,
            "a write outside the area"
        );
        // SAFETY: inside the area, which `new` was given whole.
        unsafe { self.write.add(at as usize) }
    }
}

/// The memory of an [`Area`] of tables, to read entries of while the area's holder and other CPUs write
/// them.
pub(crate) struct Entries {
    from: NonNull<u8>,
    run: u64,
    len: u32,
}

// SAFETY: it has no tie to a thread, and reads with one atomic access what is written with one.
unsafe impl Send for Entries {}
// SAFETY: the same.
unsafe impl Sync for Entries {}

impl Entries {
    /// The entry whose address for others is `run`, if the area has it.
    ///
    /// # Safety
    ///
    /// The area lives.
    pub(crate) unsafe fn load(&self, run: u64) -> Option<Entry> {
        let at = u32::try_from(run.checked_sub(self.run)?).ok()?;
        if !at.is_multiple_of(16) || self.len.checked_sub(16)? < at {
            return None;
        }
        // SAFETY: inside the area, by the check above.
        let from = unsafe { self.from.add(at as usize) };
        // SAFETY: it is aligned, as the area and `at` are, and the area lives by the caller's word.
        Some(unsafe { read_16(from.cast()) })
    }
}

/// Reads with `lock cmpxchg16b`, for the reason that [`store_16`] writes with it. Where it finds zeros, it
/// writes them again.
///
/// # Safety
///
/// As for [`store_16`].
#[cfg(target_arch = "x86_64")]
unsafe fn read_16(from: NonNull<Entry>) -> Entry {
    let (pc, host);
    // SAFETY: the caller's word. `rbx`, which the compiler keeps for itself, gets its value back.
    unsafe {
        core::arch::asm!(
            "xchg rsi, rbx",
            "lock cmpxchg16b [rdi]",
            "mov rbx, rsi",
            in("rdi") from.as_ptr(),
            inout("rsi") 0u64 => _,
            in("rcx") 0u64,
            inout("rax") 0u64 => pc,
            inout("rdx") 0u64 => host,
            options(nostack),
        );
    }
    Entry { pc, host }
}

/// For the tests on an ARM host: one `ldp`, atomic with LSE2.
///
/// # Safety
///
/// `from` is aligned and good for reads.
#[cfg(target_arch = "aarch64")]
unsafe fn read_16(from: NonNull<Entry>) -> Entry {
    let (pc, host);
    // SAFETY: the caller's word. The barrier orders the entry before the code's bytes.
    unsafe {
        core::arch::asm!(
            "ldp {pc}, {host}, [{from}]", "dmb ishld",
            pc = out(reg) pc, host = out(reg) host, from = in(reg) from.as_ptr(),
            options(nostack, preserves_flags),
        );
    }
    Entry { pc, host }
}

/// `lock cmpxchg16b`, as the monitor is built without SSE: the guest's V registers are live in xmm.
/// It is written out because `core::arch`'s function calls a library in builds without optimization.
///
/// # Safety
///
/// `to` is aligned and good for reads and writes, and the CPU has `cmpxchg16b`, as every one with AVX
/// does.
#[cfg(target_arch = "x86_64")]
unsafe fn store_16(to: NonNull<Entry>, entry: Entry) {
    // SAFETY: the caller's word. `rbx`, which the compiler keeps for itself, gets its value back.
    unsafe {
        core::arch::asm!(
            "xchg rsi, rbx",
            // One that finds other bytes than rdx:rax loads them there, so the next one fits.
            "2: lock cmpxchg16b [rdi]",
            "jne 2b",
            "mov rbx, rsi",
            in("rdi") to.as_ptr(),
            inout("rsi") entry.pc => _,
            in("rcx") entry.host,
            inout("rax") 0u64 => _,
            inout("rdx") 0u64 => _,
            options(nostack),
        );
    }
}

/// For the tests on an ARM host: one `stp`, atomic with LSE2, which every Mac has.
///
/// # Safety
///
/// `to` is aligned and good for writes.
#[cfg(target_arch = "aarch64")]
unsafe fn store_16(to: NonNull<Entry>, entry: Entry) {
    // SAFETY: the caller's word. The barrier orders the code's bytes before the entry.
    unsafe {
        core::arch::asm!(
            "dmb ish", "stp {pc}, {host}, [{to}]", "dmb ish",
            pc = in(reg) entry.pc, host = in(reg) entry.host, to = in(reg) to.as_ptr(),
            options(nostack, preserves_flags),
        );
    }
}

/// Reads an entry as translated code does.
///
/// # Safety
///
/// `from` is aligned and good for reads.
#[cfg(test)]
pub(crate) unsafe fn load_16(from: NonNull<Entry>) -> Entry {
    #[cfg(target_arch = "x86_64")]
    {
        let mut entry = Entry::empty(0);
        // SAFETY: the caller's word, and `entry` is aligned.
        unsafe {
            core::arch::asm!(
                "movdqa {x}, [{from}]", "movdqa [{to}], {x}",
                x = out(xmm_reg) _, from = in(reg) from.as_ptr(), to = in(reg) &raw mut entry,
                options(nostack, preserves_flags),
            );
        }
        entry
    }
    // SAFETY: the caller's word.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        read_16(from)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use core::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn an_entry_is_never_seen_half_written() {
        let mut area = crate::tests::area(64);
        let (from, entries) = (area.run(16), area.entries());
        area.store_entry(16, Entry { pc: 0, host: 0 });
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        // SAFETY: an entry of the area, which outlives the scope.
                        let entry = unsafe { load_16(NonNull::new(from as *mut Entry).unwrap()) };
                        assert_eq!(entry.pc, entry.host);
                        // SAFETY: the same.
                        let entry = unsafe { entries.load(from) }.unwrap();
                        assert_eq!(entry.pc, entry.host);
                    }
                });
            }
            for value in 0..1_000_000 {
                area.store_entry(
                    16,
                    Entry {
                        pc: value,
                        host: value,
                    },
                );
            }
            done.store(true, Ordering::Relaxed);
        });
    }
}
