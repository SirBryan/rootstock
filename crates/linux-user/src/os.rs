//! What a program reaches outside its own memory, as this crate needs it from the host.

use std::fmt;
use std::io::SeekFrom;
use std::time::Duration;

/// Files, output, time and chance. File descriptors are the guest's, with 0, 1 and 2 open from the
/// start.
pub trait Os {
    /// Reads once, as `read(2)`: all of `to` from a regular file that has as much, and what is there
    /// from anything else. 0 is the end.
    ///
    /// # Errors
    /// The error to show the guest.
    fn read(&mut self, fd: i32, to: &mut [u8]) -> Result<usize, Errno>;

    /// Writes once, and says how much of `from` was taken.
    ///
    /// # Errors
    /// The error to show the guest.
    fn write(&mut self, fd: i32, from: &[u8]) -> Result<usize, Errno>;

    /// Opens a file for reading, on the lowest free descriptor.
    ///
    /// # Errors
    /// The error to show the guest.
    fn open(&mut self, path: &[u8]) -> Result<i32, Errno>;

    /// Closes a descriptor.
    ///
    /// # Errors
    /// EBADF, if it isn't open.
    fn close(&mut self, fd: i32) -> Result<(), Errno>;

    /// Moves in a file, and says where that is.
    ///
    /// # Errors
    /// The error to show the guest.
    fn seek(&mut self, fd: i32, to: SeekFrom) -> Result<u64, Errno>;

    /// Describes an open file.
    ///
    /// # Errors
    /// EBADF, if it isn't open.
    fn status(&mut self, fd: i32) -> Result<Status, Errno>;

    /// Describes the file at `path`: a link itself, or, with `follow`, what it leads to.
    ///
    /// # Errors
    /// The error to show the guest.
    fn status_at(&mut self, path: &[u8], follow: bool) -> Result<Status, Errno>;

    /// Where a symbolic link leads.
    ///
    /// # Errors
    /// The error to show the guest.
    fn read_link(&mut self, path: &[u8]) -> Result<Vec<u8>, Errno>;

    /// The time on a clock.
    ///
    /// # Errors
    /// The host doesn't know it.
    fn clock(&mut self, clock: Clock) -> Result<Duration, Errno>;

    /// Fills `to` with bytes nobody can guess.
    ///
    /// # Errors
    /// The host has none.
    fn random(&mut self, to: &mut [u8]) -> Result<(), Errno>;

    /// Tells the user that the program asked for something this crate doesn't do.
    fn unsupported(&mut self, what: fmt::Arguments<'_>);
}

/// A clock of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// Time since 1970.
    Real,
    /// Time since some moment before the program started, never set back.
    Monotonic,
}

/// A file, as `fstat` describes it: each field is the one of Linux's `struct stat` with its name, and
/// the numbers mean what they do there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub size: u64,
    pub blksize: u32,
    pub blocks: u64,
    /// Seconds, then nanoseconds, as are the two after it.
    pub atime: (i64, i64),
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

impl Status {
    /// Whether it is a regular file, and not a pipe, a terminal or the like.
    pub(crate) fn is_regular(&self) -> bool {
        self.mode & 0o170_000 == 0o100_000
    }
}

/// An error number of arm64 Linux. The constants have Linux's own names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub u16);

impl Errno {
    pub const ENOENT: Errno = Errno(2);
    pub const ESRCH: Errno = Errno(3);
    pub const EIO: Errno = Errno(5);
    pub const EBADF: Errno = Errno(9);
    pub const EAGAIN: Errno = Errno(11);
    pub const ENOMEM: Errno = Errno(12);
    pub const EFAULT: Errno = Errno(14);
    pub const EEXIST: Errno = Errno(17);
    pub const EINVAL: Errno = Errno(22);
    pub const ENOTTY: Errno = Errno(25);
    pub const EPIPE: Errno = Errno(32);
    pub const ENAMETOOLONG: Errno = Errno(36);
    pub const ENOSYS: Errno = Errno(38);
}
