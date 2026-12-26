//! The system calls of arm64 Linux, by the kernel's documented user interface.

use std::collections::VecDeque;
use std::fmt;
use std::io::SeekFrom;
use std::ops::Range;

use crate::load::{Process, STACK_SIZE, USER};
use crate::memory::{ADDRESS_LIMIT, Fault, Memory, Refused, Rights};
use crate::os::{Clock, Errno, Os, Status};
use crate::signals::{self, SIGKILL, SIGPIPE, SIGSTOP};

/// The one process and its one thread.
const PID: u64 = 1000;
/// Its parent, of which it sees nothing else.
const PARENT: u64 = 1;

/// How much of a file passes through one buffer.
const CHUNK: u64 = 1 << 20;
/// The most one call reads or writes, as in the kernel.
const MOST: u64 = 0x7fff_f000;
/// The most buffers `readv` and `writev` take.
const MOST_BUFFERS: u64 = 1024;
/// The most files a program is told it can open.
const MOST_FILES: u64 = 1024;
/// The longest path, with the zero byte that ends it.
const MOST_PATH: u64 = 4096;

/// Stands for the working directory.
const AT_FDCWD: i32 = -100;
/// The link by which a program finds its own file.
const ITSELF: &[u8] = b"/proc/self/exe";

/// What a system call leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The program goes on behind the SVC with this in X0, and all other registers as they were.
    Return(u64),
    /// The program is over.
    Ended(Ending),
}

/// How a program ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// It exited with this status.
    Status(u8),
    /// It sent itself a signal that ended it.
    Signal(u8),
}

/// The numbers of the calls that are answered.
mod number {
    pub(super) const IOCTL: u32 = 29;
    pub(super) const OPENAT: u32 = 56;
    pub(super) const CLOSE: u32 = 57;
    pub(super) const LSEEK: u32 = 62;
    pub(super) const READ: u32 = 63;
    pub(super) const WRITE: u32 = 64;
    pub(super) const READV: u32 = 65;
    pub(super) const WRITEV: u32 = 66;
    pub(super) const PPOLL: u32 = 73;
    pub(super) const READLINKAT: u32 = 78;
    pub(super) const NEWFSTATAT: u32 = 79;
    pub(super) const FSTAT: u32 = 80;
    pub(super) const EXIT: u32 = 93;
    pub(super) const EXIT_GROUP: u32 = 94;
    pub(super) const SET_TID_ADDRESS: u32 = 96;
    pub(super) const FUTEX: u32 = 98;
    pub(super) const SET_ROBUST_LIST: u32 = 99;
    pub(super) const CLOCK_GETTIME: u32 = 113;
    pub(super) const SCHED_YIELD: u32 = 124;
    pub(super) const KILL: u32 = 129;
    pub(super) const TKILL: u32 = 130;
    pub(super) const TGKILL: u32 = 131;
    pub(super) const SIGALTSTACK: u32 = 132;
    pub(super) const RT_SIGACTION: u32 = 134;
    pub(super) const RT_SIGPROCMASK: u32 = 135;
    pub(super) const UNAME: u32 = 160;
    pub(super) const GETPID: u32 = 172;
    pub(super) const GETPPID: u32 = 173;
    pub(super) const GETUID: u32 = 174;
    pub(super) const GETEUID: u32 = 175;
    pub(super) const GETGID: u32 = 176;
    pub(super) const GETEGID: u32 = 177;
    pub(super) const GETTID: u32 = 178;
    pub(super) const BRK: u32 = 214;
    pub(super) const MUNMAP: u32 = 215;
    pub(super) const MREMAP: u32 = 216;
    pub(super) const MMAP: u32 = 222;
    pub(super) const MPROTECT: u32 = 226;
    pub(super) const MADVISE: u32 = 233;
    pub(super) const PRLIMIT64: u32 = 261;
    pub(super) const GETRANDOM: u32 = 278;
    pub(super) const RSEQ: u32 = 293;
}

impl From<Fault> for Errno {
    fn from(Fault: Fault) -> Errno {
        Errno::EFAULT
    }
}

impl From<Refused> for Errno {
    fn from(Refused: Refused) -> Errno {
        Errno::ENOMEM
    }
}

impl Process {
    /// Answers the SVC of a program: `number` is X8, `arguments` are X0 to X5.
    pub fn call(
        &mut self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        number: u64,
        arguments: [u64; 6],
    ) -> Outcome {
        // The kernel looks at W8 alone.
        let number = number as u32;
        if number == number::EXIT || number == number::EXIT_GROUP {
            return Outcome::Ended(Ending::Status(arguments[0] as u8));
        }
        let result = self.answer(memory, os, number, arguments);
        if let Some(signal) = self.signals.fatal() {
            return Outcome::Ended(Ending::Signal(signal as u8));
        }
        Outcome::Return(match result {
            Ok(value) => value,
            Err(Errno(n)) => u64::from(n).wrapping_neg(),
        })
    }

    fn answer(
        &mut self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        number: u32,
        arguments: [u64; 6],
    ) -> Result<u64, Errno> {
        let [a, b, c, d, e, _] = arguments;
        // Descriptors, flags of 32 bits and the like: the kernel ignores the upper half.
        let fd = a as i32;
        match number {
            number::IOCTL => {
                os.status(fd)?;
                Err(Errno::ENOTTY)
            }
            number::OPENAT => self.openat(memory, os, fd, b, c as u32),
            number::CLOSE => os.close(fd).map(|()| 0),
            number::LSEEK => lseek(os, fd, b as i64, c as u32),
            number::READ => self.read(memory, os, fd, Buffers::one(b, c)),
            number::WRITE => self.write(memory, os, fd, Buffers::one(b, c)),
            number::READV => {
                let buffers = Buffers::listed(memory, b, c)?;
                self.read(memory, os, fd, buffers)
            }
            number::WRITEV => {
                let buffers = Buffers::listed(memory, b, c)?;
                self.write(memory, os, fd, buffers)
            }
            number::PPOLL => ppoll(memory, os, a, b as u32, c),
            number::READLINKAT => self.readlinkat(memory, os, fd, b, c, d as i32),
            number::NEWFSTATAT => self.newfstatat(memory, os, fd, b, c, d as u32),
            number::FSTAT => {
                let status = os.status(fd)?;
                Ok(memory.write(b, &stat(&status)).map(|()| 0)?)
            }
            // Both name memory that only other threads look at, once this one has ended.
            number::SET_TID_ADDRESS => Ok(PID),
            number::SET_ROBUST_LIST if b == 24 => Ok(0),
            number::SET_ROBUST_LIST => Err(Errno::EINVAL),
            number::FUTEX => futex(memory, os, a, b as u32, c as u32),
            number::CLOCK_GETTIME => clock_gettime(memory, os, a as i32, b),
            number::SCHED_YIELD => Ok(0),
            number::KILL => self.kill(os, a as i32, b as i32),
            number::TKILL if a as i32 <= 0 => Err(Errno::EINVAL),
            number::TKILL => self.kill(os, a as i32, b as i32),
            number::TGKILL if a as i32 <= 0 || b as i32 <= 0 => Err(Errno::EINVAL),
            number::TGKILL if a as i32 as u64 != PID => Err(Errno::ESRCH),
            number::TGKILL => self.kill(os, b as i32, c as i32),
            number::SIGALTSTACK => self.sigaltstack(memory, a, b),
            number::RT_SIGACTION => self.rt_sigaction(memory, os, a as u32, b, c, d),
            number::RT_SIGPROCMASK => self.rt_sigprocmask(memory, a as i32, b, c, d),
            number::UNAME => Ok(memory.write(a, &uname()).map(|()| 0)?),
            number::GETPID | number::GETTID => Ok(PID),
            number::GETPPID => Ok(PARENT),
            number::GETUID | number::GETEUID | number::GETGID | number::GETEGID => Ok(USER),
            number::BRK => Ok(self.brk(memory, a)),
            number::MUNMAP => self.munmap(memory, a, b),
            number::MREMAP => self.mremap(memory, os, a, b, c, d),
            number::MMAP => self.mmap(memory, os, a, b, c, d),
            number::MPROTECT => self.mprotect(memory, os, a, b, c),
            number::MADVISE => self.madvise(os, a, b, c as i32),
            number::PRLIMIT64 => prlimit64(memory, os, fd, b as u32, c, d),
            number::GETRANDOM => self.getrandom(memory, os, a, b, c as u32),
            // A kernel can be built without it, and every C library is ready for that.
            number::RSEQ => Err(Errno::ENOSYS),
            _ => unsupported(
                os,
                format_args!("system call {number} with {a:#x}, {b:#x}, {c:#x}, {d:#x}, {e:#x}"),
            ),
        }
    }

    /// The first of the buffers' bytes that the program can store to, or load from, itself. As in the
    /// kernel, a bad address behind good ones only makes the call shorter. That is found out before
    /// the file is touched, so its position is right as well.
    fn usable(&self, buffers: Buffers, allowed: impl Fn(Rights) -> bool) -> Result<Buffers, Errno> {
        let asked = buffers.total;
        let mut usable = Buffers::default();
        for (address, length) in buffers.list {
            let length = length.min(MOST - usable.total);
            let good = self.space.usable(address, length, &allowed);
            usable.push(address, good);
            if good < length || usable.total == MOST {
                break;
            }
        }
        if usable.total == 0 && asked != 0 {
            Err(Errno::EFAULT)
        } else {
            Ok(usable)
        }
    }

    fn read(
        &self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        fd: i32,
        buffers: Buffers,
    ) -> Result<u64, Errno> {
        let mut buffers = self.usable(buffers, |r| r.write)?;
        let mut bytes = vec![0; buffers.total.min(CHUNK) as usize];
        let mut done = 0;
        loop {
            let want = buffers.total.min(CHUNK) as usize;
            let got = match os.read(fd, &mut bytes[..want]) {
                Ok(got) => got,
                Err(error) if done == 0 => return Err(error),
                Err(_) => return Ok(done),
            };
            let mut rest = &bytes[..got];
            for (address, length) in buffers.take(got as u64) {
                let (part, after) = rest.split_at(length as usize);
                memory.write(address, part)?;
                rest = after;
            }
            done += got as u64;
            // A pipe or a terminal that gave exactly this much may have no more, and would wait.
            if got < want || buffers.total == 0 || !os.status(fd).is_ok_and(|s| s.is_regular()) {
                return Ok(done);
            }
        }
    }

    fn write(
        &mut self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        fd: i32,
        buffers: Buffers,
    ) -> Result<u64, Errno> {
        let mut buffers = self.usable(buffers, |r| r.read)?;
        let mut bytes = Vec::new();
        let mut done = 0;
        loop {
            bytes.clear();
            for (address, length) in buffers.take(CHUNK) {
                let start = bytes.len();
                bytes.resize(start + length as usize, 0);
                memory.read(address, &mut bytes[start..])?;
            }
            let put = match os.write(fd, &bytes) {
                Ok(put) => put,
                Err(error) => {
                    if error == Errno::EPIPE {
                        // The report says why it wasn't sent, if so. The call's own error stands.
                        let _ = self.send(os, SIGPIPE);
                    }
                    return if done == 0 { Err(error) } else { Ok(done) };
                }
            };
            done += put as u64;
            if put < bytes.len() || buffers.total == 0 {
                return Ok(done);
            }
        }
    }

    /// The path at `address`, seen from the descriptor `dir`.
    fn path(
        &self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        dir: i32,
        address: u64,
    ) -> Result<Vec<u8>, Errno> {
        let length = self.space.usable(address, MOST_PATH, |r| r.read);
        let mut path = vec![0; length as usize];
        memory.read(address, &mut path)?;
        let Some(end) = path.iter().position(|&byte| byte == 0) else {
            return Err(if length == MOST_PATH {
                Errno::ENAMETOOLONG
            } else {
                Errno::EFAULT
            });
        };
        path.truncate(end);
        if path.starts_with(b"/proc/") && path != ITSELF {
            // The host's says nothing true about the guest: another program, another CPU.
            let _ = unsupported(os, format_args!("the file {}", path.escape_ascii()));
            return Err(Errno::ENOENT);
        }
        if dir != AT_FDCWD && !path.is_empty() && !path.starts_with(b"/") {
            let path = path.escape_ascii();
            unsupported(
                os,
                format_args!("the path {path}, relative to descriptor {dir}"),
            )?;
        }
        Ok(path)
    }

    /// The host's path for one of the guest's.
    fn behind<'a>(&'a self, path: &'a [u8]) -> &'a [u8] {
        if path == ITSELF { &self.path } else { path }
    }

    fn openat(
        &self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        dir: i32,
        path: u64,
        flags: u32,
    ) -> Result<u64, Errno> {
        /// O_NOCTTY, O_LARGEFILE and O_CLOEXEC, in arm64's numbers: they change nothing for a program
        /// without a terminal of its own that starts no other.
        const NO_EFFECT: u32 = 0o400 | 0o400_000 | 0o2_000_000;
        let path = self.path(memory, os, dir, path)?;
        if flags & !NO_EFFECT != 0 {
            let path = path.escape_ascii();
            unsupported(os, format_args!("opening {path} with flags {flags:#o}"))?;
        }
        if path.is_empty() {
            return Err(Errno::ENOENT);
        }
        Ok(os.open(self.behind(&path))? as u64)
    }

    fn readlinkat(
        &self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        dir: i32,
        path: u64,
        buffer: u64,
        size: i32,
    ) -> Result<u64, Errno> {
        let size = usize::try_from(size)
            .ok()
            .filter(|&size| size > 0)
            .ok_or(Errno::EINVAL)?;
        let link = self.path(memory, os, dir, path)?;
        let mut target = match &link[..] {
            b"" => return Err(Errno::ENOENT),
            ITSELF => self.path.clone(),
            link => os.read_link(link)?,
        };
        target.truncate(size);
        memory.write(buffer, &target)?;
        Ok(target.len() as u64)
    }

    fn newfstatat(
        &self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        dir: i32,
        path: u64,
        to: u64,
        flags: u32,
    ) -> Result<u64, Errno> {
        const SYMLINK_NOFOLLOW: u32 = 0x100;
        const NO_AUTOMOUNT: u32 = 0x800;
        const EMPTY_PATH: u32 = 0x1000;
        if flags & !(SYMLINK_NOFOLLOW | NO_AUTOMOUNT | EMPTY_PATH) != 0 {
            return Err(Errno::EINVAL);
        }
        let path = self.path(memory, os, dir, path)?;
        let status = if !path.is_empty() {
            os.status_at(self.behind(&path), flags & SYMLINK_NOFOLLOW == 0)?
        } else if flags & EMPTY_PATH == 0 {
            return Err(Errno::ENOENT);
        } else if dir == AT_FDCWD {
            os.status_at(b".", true)?
        } else {
            os.status(dir)?
        };
        Ok(memory.write(to, &stat(&status)).map(|()| 0)?)
    }

    /// Sends a signal to a process or thread, which can only be this one.
    fn kill(&mut self, os: &mut impl Os, to: i32, signal: i32) -> Result<u64, Errno> {
        let signal = u32::try_from(signal).map_err(|_| Errno::EINVAL)?;
        if signal > signals::COUNT {
            return Err(Errno::EINVAL);
        }
        if to <= 0 {
            return unsupported(
                os,
                format_args!("signal {signal} to the process group {to}"),
            );
        }
        if to as u64 != PID {
            return Err(Errno::ESRCH);
        }
        // Signal 0 only asks whether there is such a process.
        if signal == 0 {
            Ok(0)
        } else {
            self.send(os, signal)
        }
    }

    fn send(&mut self, os: &mut impl Os, signal: u32) -> Result<u64, Errno> {
        match self.signals.send(signal) {
            Ok(()) => Ok(0),
            Err(signals::Unsupported) => unsupported(
                os,
                format_args!("signal {signal}, which has a handler or stops the process"),
            ),
        }
    }

    fn rt_sigaction(
        &mut self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        signal: u32,
        new: u64,
        old: u64,
        set_size: u64,
    ) -> Result<u64, Errno> {
        if set_size != 8 {
            return Err(Errno::EINVAL);
        }
        let before = self.signals.action(signal)?;
        if new != 0 {
            let action = words(memory, new)?;
            if signal == SIGKILL || signal == SIGSTOP {
                return Err(Errno::EINVAL);
            }
            if self.signals.set_action(signal, action) == Err(signals::Unsupported) {
                unsupported(
                    os,
                    format_args!("a handler for signal {signal}, which waits"),
                )?;
            }
        }
        if old != 0 {
            put_words(memory, old, &before)?;
        }
        Ok(0)
    }

    fn rt_sigprocmask(
        &mut self,
        memory: &mut impl Memory,
        how: i32,
        new: u64,
        old: u64,
        set_size: u64,
    ) -> Result<u64, Errno> {
        if set_size != 8 {
            return Err(Errno::EINVAL);
        }
        let before = self.signals.blocked();
        if new != 0 {
            let [set] = words(memory, new)?;
            self.signals.block(match how {
                0 => before | set,
                1 => before & !set,
                2 => set,
                _ => return Err(Errno::EINVAL),
            });
        }
        if old != 0 {
            put_words(memory, old, &[before])?;
        }
        Ok(0)
    }

    /// Notes the stack that handlers are to run on.
    fn sigaltstack(&mut self, memory: &mut impl Memory, new: u64, old: u64) -> Result<u64, Errno> {
        const ONSTACK: u32 = 1;
        const DISABLE: u32 = 2;
        const AUTODISARM: u32 = 1 << 31;
        const LEAST: u64 = 5120;
        let before = self.signals.stack;
        if new != 0 {
            // `struct sigaltstack`: address, flags of 32 bits, which padding follows, size.
            let [address, flags, size] = words(memory, new)?;
            let flags = flags as u32;
            self.signals.stack = match flags & !AUTODISARM {
                DISABLE => [0, u64::from(flags), 0],
                0 | ONSTACK if size < LEAST => return Err(Errno::ENOMEM),
                0 | ONSTACK => [address, u64::from(flags & AUTODISARM), size],
                _ => return Err(Errno::EINVAL),
            };
        }
        if old != 0 {
            put_words(memory, old, &before)?;
        }
        Ok(0)
    }

    /// Moves the end of the heap, and says where it is now: where it was, if it can't move.
    fn brk(&mut self, memory: &mut impl Memory, to: u64) -> u64 {
        if self.move_heap_end(memory, to).is_some() {
            self.heap.end = to;
        }
        self.heap.end
    }

    fn move_heap_end(&mut self, memory: &mut impl Memory, to: u64) -> Option<()> {
        if to < self.heap.start || to > self.mappings_end {
            return None;
        }
        let (old, new) = (self.page.ceil(self.heap.end)?, self.page.ceil(to)?);
        if new > old {
            let more = old..new;
            if !self.space.mapped(&more).is_empty() {
                return None;
            }
            memory.map(more.clone(), Rights::READ_WRITE).ok()?;
            self.space.set(more, Some(Rights::READ_WRITE));
        } else if new < old {
            self.unmap(memory, &(new..old)).ok()?;
        }
        Some(())
    }

    /// Unmaps what is mapped in `range`. The host hears of nothing else: a program may name memory
    /// that was never its own.
    fn unmap(&mut self, memory: &mut impl Memory, range: &Range<u64>) -> Result<(), Errno> {
        for part in self.space.mapped(range) {
            memory.unmap(part.clone())?;
            self.space.set(part, None);
        }
        Ok(())
    }

    /// The pages of a call's `address` and `length`, neither of them checked. A length of 0 gives an
    /// empty range.
    fn pages(&self, address: u64, length: u64) -> Result<Range<u64>, Errno> {
        if self.page.floor(address) != address {
            return Err(Errno::EINVAL);
        }
        self.page
            .ceil(length)
            .and_then(|length| address.checked_add(length))
            .filter(|&end| end <= ADDRESS_LIMIT)
            .map(|end| address..end)
            .ok_or(Errno::ENOMEM)
    }

    fn munmap(
        &mut self,
        memory: &mut impl Memory,
        address: u64,
        length: u64,
    ) -> Result<u64, Errno> {
        let range = self.pages(address, length).map_err(|_| Errno::EINVAL)?;
        if range.is_empty() {
            return Err(Errno::EINVAL);
        }
        self.unmap(memory, &range).map(|()| 0)
    }

    /// Makes a mapping smaller, or says that there is no memory to make it larger. A kernel may always
    /// say so, and C libraries then copy to a mapping of the new size themselves.
    fn mremap(
        &mut self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        address: u64,
        old_length: u64,
        new_length: u64,
        flags: u64,
    ) -> Result<u64, Errno> {
        const MAY_MOVE: u64 = 1;
        if flags & !MAY_MOVE != 0 || old_length == 0 {
            return unsupported(
                os,
                format_args!("mremap of {old_length:#x} bytes with flags {flags:#x}"),
            );
        }
        let old = self.pages(address, old_length).map_err(|_| Errno::EINVAL)?;
        let new = self.pages(address, new_length)?;
        if new.is_empty() {
            return Err(Errno::EINVAL);
        }
        self.all_mapped(&old).map_err(|_| Errno::EFAULT)?;
        if new.end > old.end {
            return Err(Errno::ENOMEM);
        }
        self.unmap(memory, &(new.end..old.end))?;
        Ok(address)
    }

    fn mmap(
        &mut self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        address: u64,
        length: u64,
        protection: u64,
        flags: u64,
    ) -> Result<u64, Errno> {
        const PRIVATE: u64 = 0x2;
        const FIXED: u64 = 0x10;
        const ANONYMOUS: u64 = 0x20;
        const FIXED_NOREPLACE: u64 = 0x10_0000;
        /// MAP_NORESERVE, MAP_POPULATE and MAP_STACK: promises about when memory is taken, which every
        /// mapping here keeps.
        const NO_EFFECT: u64 = 0x4000 | 0x8000 | 0x2_0000;
        if length == 0 {
            return Err(Errno::EINVAL);
        }
        let known = PRIVATE | FIXED | ANONYMOUS | FIXED_NOREPLACE | NO_EFFECT;
        let needed = PRIVATE | ANONYMOUS;
        let rights = rights(protection);
        let (Some(rights), true) = (rights, flags & needed == needed && flags & !known == 0) else {
            return unsupported(
                os,
                format_args!("mmap with protection {protection:#x} and flags {flags:#x}"),
            );
        };
        let range = if flags & (FIXED | FIXED_NOREPLACE) != 0 {
            let range = self.pages(address, length)?;
            if flags & FIXED_NOREPLACE != 0 && !self.space.mapped(&range).is_empty() {
                return Err(Errno::EEXIST);
            }
            range
        } else {
            // Without MAP_FIXED the address is a hint, which a kernel need not follow.
            let length = self.page.ceil(length).ok_or(Errno::ENOMEM)?;
            let room = self.heap.start..self.mappings_end;
            let start = self.space.gap(&room, length).ok_or(Errno::ENOMEM)?;
            start..start + length
        };
        memory.map(range.clone(), rights)?;
        self.space.set(range.clone(), Some(rights));
        Ok(range.start)
    }

    fn mprotect(
        &mut self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        address: u64,
        length: u64,
        protection: u64,
    ) -> Result<u64, Errno> {
        let range = self.pages(address, length)?;
        let Some(rights) = rights(protection) else {
            return unsupported(os, format_args!("mprotect with protection {protection:#x}"));
        };
        if range.is_empty() {
            return Ok(0);
        }
        self.all_mapped(&range)?;
        memory.protect(range.clone(), rights)?;
        self.space.set(range, Some(rights));
        Ok(0)
    }

    fn all_mapped(&self, range: &Range<u64>) -> Result<(), Errno> {
        let length = range.end - range.start;
        let mapped = self.space.usable(range.start, length, |_| true) == length;
        if mapped { Ok(()) } else { Err(Errno::ENOMEM) }
    }

    /// The advice that only speaks of speed is taken and changes nothing: MADV_NORMAL, RANDOM,
    /// SEQUENTIAL and WILLNEED, and FREE, which lets the kernel keep the pages as they are.
    fn madvise(
        &self,
        os: &mut impl Os,
        address: u64,
        length: u64,
        advice: i32,
    ) -> Result<u64, Errno> {
        let range = self.pages(address, length).map_err(|_| Errno::EINVAL)?;
        if !matches!(advice, 0..=3 | 8) {
            return unsupported(os, format_args!("madvise with advice {advice}"));
        }
        self.all_mapped(&range).map(|()| 0)
    }

    fn getrandom(
        &self,
        memory: &mut impl Memory,
        os: &mut impl Os,
        address: u64,
        length: u64,
        flags: u32,
    ) -> Result<u64, Errno> {
        // GRND_NONBLOCK, GRND_RANDOM and GRND_INSECURE; the last two exclude each other.
        if flags > 7 || flags & 6 == 6 {
            return Err(Errno::EINVAL);
        }
        let mut buffers = self.usable(Buffers::one(address, length), |r| r.write)?;
        let total = buffers.total;
        let mut bytes = vec![0; total.min(CHUNK) as usize];
        while buffers.total != 0 {
            for (address, length) in buffers.take(CHUNK) {
                let part = &mut bytes[..length as usize];
                os.random(part)?;
                memory.write(address, part)?;
            }
        }
        Ok(total)
    }
}

/// Tells the user of something this crate doesn't do, and the program that there is no such call.
fn unsupported(os: &mut impl Os, what: fmt::Arguments<'_>) -> Result<u64, Errno> {
    os.unsupported(what);
    Err(Errno::ENOSYS)
}

/// The places of a transfer, in order, as addresses and lengths.
#[derive(Debug, Default)]
struct Buffers {
    list: VecDeque<(u64, u64)>,
    total: u64,
}

impl Buffers {
    fn one(address: u64, length: u64) -> Buffers {
        let mut buffers = Buffers::default();
        buffers.push(address, length);
        buffers
    }

    /// The `count` buffers of the `struct iovec`s at `address`.
    fn listed(memory: &mut impl Memory, address: u64, count: u64) -> Result<Buffers, Errno> {
        if count > MOST_BUFFERS {
            return Err(Errno::EINVAL);
        }
        let mut raw = vec![0; count as usize * 16];
        memory.read(address, &mut raw)?;
        let mut buffers = Buffers::default();
        for pair in raw.as_chunks::<16>().0 {
            let pair = u128::from_le_bytes(*pair);
            let length = (pair >> 64) as u64;
            // The lengths and their sum are signed in the kernel.
            if length
                .checked_add(buffers.total)
                .is_none_or(|sum| sum > i64::MAX as u64)
            {
                return Err(Errno::EINVAL);
            }
            buffers.push(pair as u64, length);
        }
        Ok(buffers)
    }

    fn push(&mut self, address: u64, length: u64) {
        self.total += length;
        self.list.push_back((address, length));
    }

    /// Takes the first `most` bytes away, or as many as there are.
    fn take(&mut self, most: u64) -> Vec<(u64, u64)> {
        let mut left = most.min(self.total);
        self.total -= left;
        let mut taken = Vec::new();
        while left != 0
            && let Some((address, length)) = self.list.pop_front()
        {
            let part = length.min(left);
            left -= part;
            taken.push((address, part));
            if part < length {
                self.list.push_front((address + part, length - part));
            }
        }
        taken
    }
}

/// Says which descriptors aren't open. Programs ask that as they start, without naming an event;
/// waiting for one isn't done here, nor is a hang-up told, which could come at any time.
fn ppoll(
    memory: &mut impl Memory,
    os: &mut impl Os,
    address: u64,
    count: u32,
    timeout: u64,
) -> Result<u64, Errno> {
    const NOT_OPEN: i16 = 0x20;
    if u64::from(count) > MOST_FILES {
        return Err(Errno::EINVAL);
    }
    // `struct pollfd`: the descriptor in 32 bits, the events and the answer in 16 each.
    let mut raw = vec![0; count as usize * 8];
    memory.read(address, &mut raw)?;
    let at_once = timeout != 0 && words(memory, timeout)? == [0, 0];
    let mut answers = 0;
    let mut events = 0;
    for entry in raw.as_chunks_mut::<8>().0 {
        let [a, b, c, d, wanted @ .., _, _] = *entry;
        let fd = i32::from_le_bytes([a, b, c, d]);
        events |= u16::from_le_bytes(wanted);
        let missing = fd >= 0 && os.status(fd) == Err(Errno::EBADF);
        answers += u64::from(missing);
        entry[6..].copy_from_slice(&if missing { NOT_OPEN } else { 0 }.to_le_bytes());
    }
    if events != 0 || (answers == 0 && !at_once) {
        return unsupported(os, format_args!("ppoll that waits, for events {events:#x}"));
    }
    memory.write(address, &raw)?;
    Ok(answers)
}

fn lseek(os: &mut impl Os, fd: i32, offset: i64, whence: u32) -> Result<u64, Errno> {
    let to = match whence {
        0 => SeekFrom::Start(u64::try_from(offset).map_err(|_| Errno::EINVAL)?),
        1 => SeekFrom::Current(offset),
        2 => SeekFrom::End(offset),
        3 | 4 => return unsupported(os, format_args!("lseek to data or a hole")),
        _ => return Err(Errno::EINVAL),
    };
    os.seek(fd, to)
}

fn futex(
    memory: &mut impl Memory,
    os: &mut impl Os,
    address: u64,
    operation: u32,
    value: u32,
) -> Result<u64, Errno> {
    /// Whether the word is shared with other processes: there are none.
    const PRIVATE: u32 = 128;
    const WAIT: u32 = 0;
    const WAKE: u32 = 1;
    if !address.is_multiple_of(4) {
        return Err(Errno::EINVAL);
    }
    match operation & !PRIVATE {
        // Nobody else runs, so nobody waits.
        WAKE => Ok(0),
        WAIT => {
            let mut word = [0; 4];
            memory.read(address, &mut word)?;
            if u32::from_le_bytes(word) != value {
                return Err(Errno::EAGAIN);
            }
            unsupported(
                os,
                format_args!("waiting on a futex, which no other thread can wake"),
            )
        }
        _ => unsupported(os, format_args!("futex operation {operation}")),
    }
}

fn clock_gettime(
    memory: &mut impl Memory,
    os: &mut impl Os,
    clock: i32,
    to: u64,
) -> Result<u64, Errno> {
    let time = match clock {
        // CLOCK_REALTIME and its coarse form.
        0 | 5 => os.clock(Clock::Real)?,
        // CLOCK_MONOTONIC, its raw and coarse forms, and CLOCK_BOOTTIME.
        1 | 4 | 6 | 7 => os.clock(Clock::Monotonic)?,
        _ => return unsupported(os, format_args!("clock {clock}")),
    };
    put_words(
        memory,
        to,
        &[time.as_secs(), u64::from(time.subsec_nanos())],
    )?;
    Ok(0)
}

fn prlimit64(
    memory: &mut impl Memory,
    os: &mut impl Os,
    pid: i32,
    resource: u32,
    new: u64,
    old: u64,
) -> Result<u64, Errno> {
    const CORE: u32 = 4;
    const STACK: u32 = 3;
    const FILES: u32 = 7;
    const COUNT: u32 = 16;
    const INFINITY: u64 = u64::MAX;
    if resource >= COUNT {
        return Err(Errno::EINVAL);
    }
    if pid != 0 && pid as u64 != PID {
        return Err(Errno::ESRCH);
    }
    if new != 0 {
        return unsupported(os, format_args!("setting the resource limit {resource}"));
    }
    if old != 0 {
        let limit = match resource {
            STACK => STACK_SIZE,
            FILES => MOST_FILES,
            CORE => 0,
            _ => INFINITY,
        };
        put_words(memory, old, &[limit, limit])?;
    }
    Ok(0)
}

/// The rights a program asks for, if they are ones there are: PROT_READ, PROT_WRITE, PROT_EXEC.
fn rights(protection: u64) -> Option<Rights> {
    (protection < 8).then(|| {
        Rights::new(
            protection & 1 != 0,
            protection & 2 != 0,
            protection & 4 != 0,
        )
    })
}

/// arm64's `struct stat`.
fn stat(s: &Status) -> [u8; 128] {
    let mut raw = [0; 128];
    let mut put = |at: usize, bytes: &[u8]| raw[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, &s.dev.to_le_bytes());
    put(8, &s.ino.to_le_bytes());
    put(16, &s.mode.to_le_bytes());
    put(20, &s.nlink.to_le_bytes());
    put(24, &s.uid.to_le_bytes());
    put(28, &s.gid.to_le_bytes());
    put(32, &s.rdev.to_le_bytes());
    put(48, &s.size.to_le_bytes());
    put(56, &s.blksize.to_le_bytes());
    put(64, &s.blocks.to_le_bytes());
    for (at, (seconds, nanoseconds)) in [(72, s.atime), (88, s.mtime), (104, s.ctime)] {
        put(at, &seconds.to_le_bytes());
        put(at + 8, &nanoseconds.to_le_bytes());
    }
    raw
}

/// `struct utsname`: the system, the host's name, the release, the version, the machine and the
/// domain. The release is one that every C library accepts.
fn uname() -> [u8; 6 * 65] {
    let fields = ["Linux", "localhost", "6.12.0", "#1", "aarch64", "(none)"];
    let mut raw = [0; 6 * 65];
    for (to, from) in raw.as_chunks_mut::<65>().0.iter_mut().zip(fields) {
        to[..from.len()].copy_from_slice(from.as_bytes());
    }
    raw
}

fn words<const N: usize>(memory: &mut impl Memory, address: u64) -> Result<[u64; N], Fault> {
    let mut raw = [[0; 8]; N];
    memory.read(address, raw.as_flattened_mut())?;
    Ok(raw.map(u64::from_le_bytes))
}

fn put_words(memory: &mut impl Memory, address: u64, words: &[u64]) -> Result<(), Fault> {
    let raw: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    memory.write(address, &raw)
}

#[cfg(test)]
mod tests;
