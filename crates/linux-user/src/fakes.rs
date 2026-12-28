//! Memory, a host and program files for the tests.

use std::collections::BTreeMap;
use std::fmt;
use std::io::SeekFrom;
use std::ops::Range;
use std::time::Duration;

use crate::{Clock, Entry, Errno, Fault, Machine, Memory, Os, PageSize, Refused, Rights, Status};

pub(crate) const PAGE: u64 = PageSize::K16.bytes();
pub(crate) const ARENA: Range<u64> = 0x10_0000_0000..0x10_1000_0000;

pub(crate) fn machine() -> Machine {
    Machine {
        page: PageSize::K16,
        arena: ARENA,
        hwcap: 0x103,
        hwcap2: 0x8,
    }
}

/// Memory page by page. It holds callers to the contract of [`Memory`].
#[derive(Debug, Default)]
pub(crate) struct Ram {
    pages: BTreeMap<u64, (Vec<u8>, Rights)>,
}

impl Ram {
    /// Below this is the host's own memory.
    pub(crate) const LOWEST: u64 = 0x1_0000;

    pub(crate) fn rights(&self, address: u64) -> Option<Rights> {
        self.pages.get(&(address / PAGE)).map(|page| page.1)
    }

    /// Reads whatever the rights are.
    pub(crate) fn peek<const N: usize>(&self, address: u64) -> [u8; N] {
        std::array::from_fn(|i| {
            let at = address + i as u64;
            self.pages[&(at / PAGE)].0[(at % PAGE) as usize]
        })
    }

    pub(crate) fn word(&self, address: u64) -> u64 {
        u64::from_le_bytes(self.peek(address))
    }

    /// The string at `address`, up to its zero byte.
    pub(crate) fn string(&self, address: u64) -> Vec<u8> {
        (address..)
            .map(|at| self.peek::<1>(at)[0])
            .take_while(|&byte| byte != 0)
            .collect()
    }

    fn numbers(range: &Range<u64>) -> Range<u64> {
        assert!(range.start < range.end, "an empty range");
        assert!(
            range.start.is_multiple_of(PAGE) && range.end.is_multiple_of(PAGE),
            "not whole pages"
        );
        range.start / PAGE..range.end / PAGE
    }
}

impl Memory for Ram {
    fn read(&mut self, address: u64, to: &mut [u8]) -> Result<(), Fault> {
        for (byte, i) in to.iter_mut().zip(0..) {
            let at = address.checked_add(i).ok_or(Fault)?;
            let page = self
                .pages
                .get(&(at / PAGE))
                .filter(|page| page.1.read)
                .ok_or(Fault)?;
            *byte = page.0[(at % PAGE) as usize];
        }
        Ok(())
    }

    fn write(&mut self, address: u64, from: &[u8]) -> Result<(), Fault> {
        for (byte, i) in from.iter().zip(0..) {
            let at = address.checked_add(i).ok_or(Fault)?;
            let page = self.pages.get_mut(&(at / PAGE)).filter(|page| page.1.write);
            page.ok_or(Fault)?.0[(at % PAGE) as usize] = *byte;
        }
        Ok(())
    }

    fn map(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused> {
        if range.start < Ram::LOWEST {
            return Err(Refused);
        }
        for n in Ram::numbers(&range) {
            self.pages.insert(n, (vec![0; PAGE as usize], rights));
        }
        Ok(())
    }

    fn unmap(&mut self, range: Range<u64>) -> Result<(), Refused> {
        for n in Ram::numbers(&range) {
            assert!(self.pages.remove(&n).is_some(), "unmaps what isn't mapped");
        }
        Ok(())
    }

    fn protect(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused> {
        for n in Ram::numbers(&range) {
            self.pages
                .get_mut(&n)
                .expect("protects what isn't mapped")
                .1 = rights;
        }
        Ok(())
    }

    fn relocate(&mut self, from: Range<u64>, to: Range<u64>) -> Result<(), Refused> {
        let (from, to) = (Ram::numbers(&from), Ram::numbers(&to));
        assert!(from.clone().count() <= to.clone().count(), "no room");
        let rights = self.pages[&from.start].1;
        assert!(!rights.execute, "moves code");
        let zeroed = std::iter::repeat_with(|| (vec![0; PAGE as usize], rights));
        let pages: Vec<_> = from
            .map(|n| self.pages.remove(&n).expect("moves what isn't mapped"))
            .chain(zeroed)
            .zip(to)
            .collect();
        for (page, n) in pages {
            assert_eq!(page.1, rights, "one block, one kind of rights");
            assert!(self.pages.insert(n, page).is_none(), "something is there");
        }
        Ok(())
    }
}

/// A host whose files are in memory. Descriptor 0 is a pipe with `input` in it, 1 and 2 add to
/// `output`.
#[derive(Default)]
pub(crate) struct Desk {
    pub(crate) files: BTreeMap<Vec<u8>, Vec<u8>>,
    pub(crate) links: BTreeMap<Vec<u8>, Vec<u8>>,
    pub(crate) open: BTreeMap<i32, (Vec<u8>, usize)>,
    /// Time since it was started.
    pub(crate) passed: Duration,
    /// What is in the directory.
    pub(crate) listing: Vec<Entry>,
    pub(crate) input: Vec<u8>,
    /// How often the pipe was read.
    pub(crate) input_reads: usize,
    pub(crate) output: Vec<u8>,
    /// Nobody reads the output any more.
    pub(crate) output_broken: bool,
    /// The most one write takes, if there is a limit.
    pub(crate) output_step: Option<usize>,
    pub(crate) reports: Vec<String>,
}

impl Desk {
    /// The one path that is a directory, if it is among `files`.
    pub(crate) const DIRECTORY: &[u8] = b"/directory";

    fn describe_at(path: &[u8], content: &[u8]) -> Status {
        let status = Desk::describe(content);
        if path == Desk::DIRECTORY {
            Status {
                mode: 0o040_755,
                ..status
            }
        } else {
            status
        }
    }

    fn describe(content: &[u8]) -> Status {
        Status {
            dev: 1,
            ino: 2,
            mode: 0o100_644,
            nlink: 3,
            uid: 4,
            gid: 5,
            rdev: 6,
            size: content.len() as u64,
            blksize: 4096,
            blocks: 8,
            atime: (9, 10),
            mtime: (11, 12),
            ctime: (-13, 14),
        }
    }
}

impl Os for Desk {
    fn read(&mut self, fd: i32, to: &mut [u8]) -> Result<usize, Errno> {
        if fd == 0 {
            self.input_reads += 1;
            let got = to.len().min(self.input.len());
            to[..got].copy_from_slice(&self.input[..got]);
            self.input.drain(..got);
            return Ok(got);
        }
        let (path, at) = self.open.get_mut(&fd).ok_or(Errno::EBADF)?;
        let rest = &self.files[path][*at..];
        let got = to.len().min(rest.len());
        to[..got].copy_from_slice(&rest[..got]);
        *at += got;
        Ok(got)
    }

    fn read_at(&mut self, fd: i32, to: &mut [u8], at: u64) -> Result<usize, Errno> {
        let (path, _) = self.open.get(&fd).ok_or(Errno::EBADF)?;
        let content = &self.files[path];
        let rest = &content[content.len().min(at as usize)..];
        let got = to.len().min(rest.len());
        to[..got].copy_from_slice(&rest[..got]);
        Ok(got)
    }

    fn write(&mut self, fd: i32, from: &[u8]) -> Result<usize, Errno> {
        if fd != 1 && fd != 2 {
            return Err(Errno::EBADF);
        }
        if self.output_broken {
            return Err(Errno::EPIPE);
        }
        let put = self.output_step.unwrap_or(usize::MAX).min(from.len());
        self.output.extend_from_slice(&from[..put]);
        Ok(put)
    }

    fn open(&mut self, path: &[u8]) -> Result<i32, Errno> {
        if !self.files.contains_key(path) {
            return Err(Errno::ENOENT);
        }
        let fd = (3..).find(|fd| !self.open.contains_key(fd)).unwrap();
        self.open.insert(fd, (path.to_vec(), 0));
        Ok(fd)
    }

    fn duplicate(&mut self, fd: i32, least: i32) -> Result<i32, Errno> {
        let file = match fd {
            1 | 2 => (Vec::new(), 0),
            _ => self.open.get(&fd).ok_or(Errno::EBADF)?.clone(),
        };
        let new = (least.max(3)..).find(|fd| !self.open.contains_key(fd));
        self.open.insert(new.unwrap(), file);
        Ok(new.unwrap())
    }

    fn duplicate_to(&mut self, fd: i32, to: i32) -> Result<(), Errno> {
        let file = self.open.get(&fd).ok_or(Errno::EBADF)?.clone();
        self.open.insert(to, file);
        Ok(())
    }

    fn close(&mut self, fd: i32) -> Result<(), Errno> {
        self.open.remove(&fd).map(drop).ok_or(Errno::EBADF)
    }

    fn seek(&mut self, fd: i32, to: SeekFrom) -> Result<u64, Errno> {
        let (path, at) = self.open.get_mut(&fd).ok_or(Errno::EBADF)?;
        let new = match to {
            SeekFrom::Start(n) => i64::try_from(n).unwrap(),
            SeekFrom::Current(n) => *at as i64 + n,
            SeekFrom::End(n) => self.files[path].len() as i64 + n,
        };
        *at = usize::try_from(new).map_err(|_| Errno::EINVAL)?;
        Ok(*at as u64)
    }

    fn is_stream(&mut self, fd: i32) -> Result<bool, Errno> {
        if self.open.contains_key(&fd) {
            return Ok(false);
        }
        (0..3).contains(&fd).then_some(true).ok_or(Errno::EBADF)
    }

    fn status(&mut self, fd: i32) -> Result<Status, Errno> {
        if (0..3).contains(&fd) {
            return Ok(Status {
                mode: 0o010_600,
                ..Status::default()
            });
        }
        let (path, _) = self.open.get(&fd).ok_or(Errno::EBADF)?;
        Ok(Desk::describe_at(path, &self.files[path]))
    }

    fn status_at(&mut self, path: &[u8], follow: bool) -> Result<Status, Errno> {
        let target = self.links.get(path);
        if target.is_some() && !follow {
            return Ok(Status {
                mode: 0o120_777,
                ..Status::default()
            });
        }
        let path = target.map_or(path, Vec::as_slice);
        let content = self.files.get(path);
        content
            .map(|content| Desk::describe_at(path, content))
            .ok_or(Errno::ENOENT)
    }

    fn list(&mut self, fd: i32) -> Result<Vec<Entry>, Errno> {
        let (path, _) = self.open.get(&fd).ok_or(Errno::EBADF)?;
        if path != Desk::DIRECTORY {
            return Err(Errno::ENOTDIR);
        }
        Ok(self.listing.clone())
    }

    fn directory(&mut self) -> Result<Vec<u8>, Errno> {
        Ok(b"/work".to_vec())
    }

    fn read_link(&mut self, path: &[u8]) -> Result<Vec<u8>, Errno> {
        self.links.get(path).cloned().ok_or(Errno::EINVAL)
    }

    fn clock(&mut self, clock: Clock) -> Result<Duration, Errno> {
        Ok(match clock {
            Clock::Real => Duration::new(1_700_000_000, 5),
            Clock::Monotonic => Duration::new(77, 6) + self.passed,
        })
    }

    fn random(&mut self, to: &mut [u8]) -> Result<(), Errno> {
        to.fill(0xa5);
        Ok(())
    }

    fn unsupported(&mut self, what: fmt::Arguments<'_>) {
        self.reports.push(what.to_string());
    }
}

/// A program header, in the order of its fields but for the physical address.
#[derive(Clone, Copy)]
pub(crate) struct Header {
    pub(crate) kind: u32,
    pub(crate) flags: u32,
    pub(crate) offset: u64,
    pub(crate) address: u64,
    pub(crate) file_size: u64,
    pub(crate) size: u64,
    pub(crate) align: u64,
}

pub(crate) const EXEC: u16 = 2;
pub(crate) const DYN: u16 = 3;

/// Code with the headers, then data that begins in the middle of a page and ends in zeros on the next.
pub(crate) fn two_segments(base: u64) -> [Header; 2] {
    let code = Header {
        kind: 1,
        flags: 5,
        offset: 0,
        address: base,
        file_size: 0x1000,
        size: 0x1000,
        align: 0x1_0000,
    };
    let data = Header {
        flags: 6,
        offset: 0x1100,
        address: base + 0x1_1100,
        file_size: 0x200,
        size: 0x3f00,
        ..code
    };
    [code, data]
}

/// A file of 0x1300 bytes with these headers. Behind them, each byte tells where it is.
pub(crate) fn elf(kind: u16, entry: u64, headers: &[Header]) -> Vec<u8> {
    let mut file = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    for half in [kind, 183] {
        file.extend(half.to_le_bytes());
    }
    file.extend(1u32.to_le_bytes());
    for long in [entry, 64, 0] {
        file.extend(long.to_le_bytes());
    }
    file.extend(0u32.to_le_bytes());
    for half in [64, 56, headers.len() as u16, 64, 0, 0] {
        file.extend(half.to_le_bytes());
    }
    for h in headers {
        file.extend(h.kind.to_le_bytes());
        file.extend(h.flags.to_le_bytes());
        for long in [h.offset, h.address, h.address, h.file_size, h.size, h.align] {
            file.extend(long.to_le_bytes());
        }
    }
    file.extend((file.len()..0x1300).map(byte_at));
    file
}

/// What [`elf`] puts at an offset.
pub(crate) fn byte_at(offset: usize) -> u8 {
    (offset ^ (offset >> 8)) as u8
}
