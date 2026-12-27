//! The memory for translated code and lookup tables, and the stubs through which code leaves.
//!
//! All of it is one range: the stubs, then the code, then the tables, so each reaches the others with
//! 4 bytes of displacement. It lives as long as the process, as the areas handed out name no owner.

use std::mem::offset_of;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU64, Ordering};

use cache::{Addresses, Area, Level};
use libc::{MAP_FAILED, PROT_EXEC, PROT_READ, PROT_WRITE};
use state::{BIAS, Shown, Vcpu};
use unit::{Ctx, Stub};

use crate::memory::{Error, PAGE};
use crate::thread::{LEFT, way_from_call, way_from_jump};

/// Code that translated code can be placed in, and the stubs it calls.
#[derive(Clone, Copy)]
pub struct Code {
    /// Where the stubs are written.
    write: NonNull<u8>,
    /// Where they are run.
    run: u64,
    /// The addresses units run at.
    units: (u64, u64),
}

// SAFETY: the stubs live for ever, and are written with atomic stores.
unsafe impl Send for Code {}
// SAFETY: as above.
unsafe impl Sync for Code {}

/// The stubs with a name, by their number.
const NAMED: [Stub; 24] = [
    Stub::Lookup,
    Stub::Link,
    Stub::Svc,
    Stub::Hvc,
    Stub::Brk,
    Stub::Undefined,
    Stub::Eret,
    Stub::SysRead,
    Stub::SysWrite,
    Stub::Tlbi,
    Stub::Ic,
    Stub::Dc,
    Stub::At,
    Stub::DsbIsh,
    Stub::Wfi,
    Stub::Wfe,
    Stub::Sev,
    Stub::Yield,
    Stub::FloatTrapped,
    Stub::Walk,
    Stub::Moved,
    Stub::Tables,
    Stub::Site,
    Stub::Quick,
];
/// The numbers of `Op(0)` and `Mem(0)`.
const OP: u32 = 1 << 16;
const MEM: u32 = 2 << 16;

/// Bytes of a stub: `mov dword [rbp + LEFT], number; jmp [WAY]`.
const STUB: usize = 16;
/// Where the addresses are that stubs jump to: first for a call, then for a
/// jump. No stub has the number.
const WAYS: usize = 0xffff * STUB;
/// Where [`look_up`] is, which has no stub's number either.
const LOOK_UP: usize = 0xfff0 * STUB;
const LOOK_UP_LEN: usize = 64;
/// How far in the code starts, and where its jump is from there. Zen 4 guesses the jumps of an interpreter's loop worse, 12.5 of 1,000
/// instructions for 7.6, where the last byte of this one is 4 to 7 bytes into 16. Of nine other programs none is better off there.
const LOOK_UP_FROM: usize = 4;
const LOOK_UP_JUMP: usize = 51;
const _: () = assert!((LOOK_UP + LOOK_UP_FROM + LOOK_UP_JUMP + 1) & 12 != 4);
/// The bytes for all stubs. The system gives memory only for the pages that are written.
const STUBS: usize = (MEM as usize + (1 << 16)) * STUB;

fn number(stub: Stub) -> Option<u32> {
    match stub {
        Stub::Op(number) => Some(OP + u32::from(number)),
        Stub::Mem(number) => Some(MEM + u32::from(number)),
        named => (0..)
            .zip(NAMED)
            .find_map(|(number, stub)| (stub == named).then_some(number)),
    }
}

/// The stub with this number.
pub(crate) fn stub(number: u32) -> Option<Stub> {
    let low = number as u16;
    match number & !0xffff {
        0 => NAMED.get(usize::from(low)).copied(),
        OP => Some(Stub::Op(low)),
        MEM => Some(Stub::Mem(low)),
        _ => None,
    }
}

impl Code {
    /// Room for `code` bytes of units and `tables` bytes of lookup tables, at EL0. EL1 gets no room, as
    /// a process has one privilege level.
    ///
    /// The memory is never given back.
    ///
    /// # Errors
    /// [`Error::TooLarge`] if it is 2 GiB or more, or what the system says.
    pub fn new(code: usize, tables: usize) -> Result<(Code, [Level; 2]), Error> {
        let (code, tables) = (whole_pages(code)?, whole_pages(tables)?);
        let len = STUBS
            .checked_add(code)
            .and_then(|len| len.checked_add(tables))
            .filter(|&len| len < 1 << 31)
            .ok_or(Error::TooLarge(code.saturating_add(tables)))?;
        let (write, run) = map(STUBS + code, len)?;
        let area = |at: usize, len: usize| {
            // SAFETY: inside the mapping.
            let write = unsafe { write.add(at) };
            // SAFETY: mapped for ever, and no other area has these bytes.
            unsafe { Area::new(write, run + at as u64, len) }.ok_or(Error::TooLarge(len))
        };
        let user = Level {
            code: area(STUBS, code)?,
            tables: area(STUBS + code, tables)?,
        };
        let kernel = Level {
            code: area(STUBS, 0)?,
            tables: area(STUBS, 0)?,
        };
        let start = run + STUBS as u64;
        let this = Code {
            write,
            run,
            units: (start, start + code as u64),
        };
        for (at, way) in [way_from_call(), way_from_jump()].into_iter().enumerate() {
            this.word(WAYS + at * 8).store(way, Ordering::Release);
        }
        this.address(Stub::Lookup);
        for (at, bytes) in look_up().as_chunks().0.iter().enumerate() {
            let half = u64::from_le_bytes(*bytes);
            this.word(LOOK_UP + at * 8).store(half, Ordering::Release);
        }
        Ok((this, [user, kernel]))
    }

    /// Whether translated code runs there, and is on no way out: a unit, or [`look_up`].
    pub(crate) fn is_inside(&self, at: u64) -> bool {
        (self.units.0..self.units.1).contains(&at)
            || at.wrapping_sub(self.run + LOOK_UP as u64) < LOOK_UP_LEN as u64
    }

    /// The stub's address. Its code is written when it is first asked for.
    pub(crate) fn address(&self, stub: Stub) -> Option<u64> {
        let number = number(stub)?;
        let at = number as usize * STUB;
        let first = self.word(at);
        if first.load(Ordering::Acquire) == 0 {
            let way = match stub {
                Stub::Lookup => WAYS + 8,
                _ => WAYS,
            };
            let mut bytes = [0; STUB];
            bytes[..2].copy_from_slice(&[0xc7, 0x85]);
            bytes[2..6].copy_from_slice(&LEFT.to_le_bytes());
            bytes[6..10].copy_from_slice(&number.to_le_bytes());
            bytes[10..12].copy_from_slice(&[0xff, 0x25]);
            let distance = (way as i32).wrapping_sub((at + STUB) as i32);
            bytes[12..].copy_from_slice(&distance.to_le_bytes());
            let [low, high] = [0, 8].map(|from| {
                let mut half = [0; 8];
                half.copy_from_slice(&bytes[from..from + 8]);
                u64::from_le_bytes(half)
            });
            // Who else makes the same stub writes the same bytes, and who finds the first half
            // finds the second one too.
            self.word(at + 8).store(high, Ordering::Release);
            first.store(low, Ordering::Release);
        }
        Some(self.run + at as u64)
    }

    /// Where code goes on with an ARM address in `rax`: [`look_up`].
    pub(crate) fn look_up(&self) -> u64 {
        self.run + (LOOK_UP + LOOK_UP_FROM) as u64
    }

    /// 8 bytes of the stubs' memory.
    fn word(&self, at: usize) -> &AtomicU64 {
        assert!(at < STUBS && at.is_multiple_of(8), "no part of a stub");
        // SAFETY: inside the mapping, as was just checked.
        let word = unsafe { self.write.add(at) };
        // SAFETY: aligned, mapped for ever, and only ever written as an atomic.
        unsafe { word.cast().as_ref() }
    }
}

impl Addresses for Code {
    fn stub(&self, stub: Stub, ctx: Ctx) -> Option<u64> {
        if ctx.has(Ctx::EL1) {
            return None;
        }
        match stub {
            Stub::Lookup => Some(self.look_up()),
            stub => self.address(stub),
        }
    }

    fn known(&self, _: u32, _: Ctx) -> Option<u64> {
        None
    }
}

/// Goes to the unit that the lookup table has for the ARM address in `rax`, and if it has none leaves by [`Stub::Lookup`]'s
/// stub, which is the first of all. An entry is read as one, as another thread may be writing it. The code's address comes sooner by a
/// load of its own, and counts if the entry says the same.
fn look_up() -> [u8; LOOK_UP_LEN] {
    let field = |at: usize| ((offset_of!(Vcpu, shown) + at - BIAS) as u32).to_le_bytes();
    let mut code = [0xcc; LOOK_UP_LEN];
    let mut len = LOOK_UP_FROM;
    let mut put = |bytes: &[u8]| {
        code[len..len + bytes.len()].copy_from_slice(bytes);
        len += bytes.len();
    };
    put(&[0x48, 0x8d, 0x0c, 0x85, 0, 0, 0, 0]); // lea rcx, [rax * 4]
    put(&[0x48, 0x23, 0x8d]); // and rcx, [rbp + mask]
    put(&field(offset_of!(Shown, lookup_mask)));
    put(&[0x48, 0x03, 0x8d]); // add rcx, [rbp + table]
    put(&field(offset_of!(Shown, lookup)));
    put(&[0x48, 0x8b, 0x51, 8]); // mov rdx, [rcx + 8]
    put(&[0xc5, 0xf9, 0x6f, 0x01]); // vmovdqa xmm0, [rcx]
    put(&[0xc4, 0xe1, 0xf9, 0x7e, 0xc1]); // vmovq rcx, xmm0
    put(&[0x48, 0x39, 0xc1]); // cmp rcx, rax
    put(&[0x75, 13]); // jne behind the jump
    put(&[0xc4, 0xe3, 0xf9, 0x16, 0xc1, 1]); // vpextrq rcx, xmm0, 1
    put(&[0x48, 0x39, 0xd1]); // cmp rcx, rdx
    put(&[0x75, 2]); // jne behind the jump
    put(&[0xff, 0xe2]); // jmp rdx
    let end = (LOOK_UP + LOOK_UP_FROM + LOOK_UP_JUMP + 2 + 5) as i32;
    put(&[0xe9]); // jmp to the first stub
    put(&(-end).to_le_bytes());
    let jump = LOOK_UP_FROM + LOOK_UP_JUMP;
    assert_eq!(code[jump..jump + 2], [0xff, 0xe2], "the jump is elsewhere");
    code
}

fn whole_pages(len: usize) -> Result<usize, Error> {
    len.checked_next_multiple_of(PAGE)
        .ok_or(Error::TooLarge(len))
}

/// Maps `len` bytes twice, to write and to read, and says where. The first `code` of them can be run.
#[cfg(target_os = "linux")]
fn map(code: usize, len: usize) -> Result<(NonNull<u8>, u64), Error> {
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd};

    // SAFETY: the name is a C string.
    let fd = unsafe { libc::memfd_create(c"translated code".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(Error::last("making memory for code", len));
    }
    // SAFETY: just opened, and nothing else has it.
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(len as u64).map_err(|error| Error::System {
        attempt: "sizing memory for code",
        bytes: len,
        error,
    })?;
    let view = |rights| {
        let (any, fd) = (ptr::null_mut(), file.as_raw_fd());
        // SAFETY: at an address of the system's choice, so nothing else is there.
        let at = unsafe { libc::mmap(any, len, rights, libc::MAP_SHARED, fd, 0) };
        NonNull::new(at.cast::<u8>())
            .filter(|_| at != MAP_FAILED)
            .ok_or_else(|| Error::last("mapping memory for code", len))
    };
    let write = view(PROT_READ | PROT_WRITE)?;
    let run = view(PROT_READ)?;
    // SAFETY: the mapping just made, whose tables nobody may run.
    if unsafe { libc::mprotect(run.as_ptr().cast(), code, PROT_READ | PROT_EXEC) } != 0 {
        return Err(Error::last("making memory for code executable", code));
    }
    Ok((write, run.as_ptr() as u64))
}

/// Maps `len` bytes once, to write and to read at the same address. The first `code` of them can be
/// run.
///
/// Rosetta, which runs x86-64 code on an ARM Mac, translates a page of code when it first runs, and
/// notices that it changed only by a write through the address it runs at. Through a second one, the
/// old code would go on running.
#[cfg(target_os = "macos")]
fn map(code: usize, len: usize) -> Result<(NonNull<u8>, u64), Error> {
    let (rights, flags) = (PROT_READ | PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON);
    // SAFETY: at an address of the system's choice, so nothing else is there.
    let at = unsafe { libc::mmap(ptr::null_mut(), len, rights, flags, -1, 0) };
    let memory = NonNull::new(at.cast::<u8>())
        .filter(|_| at != MAP_FAILED)
        .ok_or_else(|| Error::last("mapping memory for code", len))?;
    // SAFETY: the mapping just made, whose tables nobody may run.
    if unsafe { libc::mprotect(at, code, rights | PROT_EXEC) } != 0 {
        return Err(Error::last("making memory for code executable", code));
    }
    Ok((memory, at as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stub_has_a_number_of_its_own() {
        for named in NAMED {
            assert_eq!(number(named).and_then(stub), Some(named));
        }
        for n in [0, 1, 0xffff] {
            for rare in [Stub::Op(n), Stub::Mem(n)] {
                assert_eq!(number(rare).and_then(stub), Some(rare));
            }
        }
        assert_eq!(stub(NAMED.len() as u32), None);
        assert_eq!(stub(u32::MAX), None);
    }

    #[test]
    fn stubs_and_tables_are_in_reach_of_all_code() {
        let (code, [user, _]) = Code::new(1 << 20, 1 << 16).unwrap();
        let first = code.stub(Stub::Lookup, Ctx(0)).unwrap();
        let last = code.stub(Stub::Mem(u16::MAX), Ctx(0)).unwrap();
        let end = user.tables.start() + (1 << 16);
        assert!(first < last && last < user.code.start() && user.code.start() < end);
        assert!(end - first < 1 << 31);
        assert_eq!(
            code.stub(Stub::Lookup, Ctx::EL1),
            None,
            "a process has no EL1"
        );
    }

    #[test]
    fn what_would_not_all_be_in_reach_is_refused() {
        for (code, tables) in [(1 << 31, 4096), (4096, 1 << 31), (usize::MAX, usize::MAX)] {
            assert!(matches!(Code::new(code, tables), Err(Error::TooLarge(_))));
        }
    }
}
