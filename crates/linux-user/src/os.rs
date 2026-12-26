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

    /// Reads once from the byte `at` of a file, whose position it leaves as it is.
    ///
    /// # Errors
    /// The error to show the guest.
    fn read_at(&mut self, fd: i32, to: &mut [u8], at: u64) -> Result<usize, Errno>;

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

    /// Makes a second descriptor for an open file, which shares its position: the lowest free one from
    /// `least` on.
    ///
    /// # Errors
    /// EBADF, if it isn't open.
    fn duplicate(&mut self, fd: i32, least: i32) -> Result<i32, Errno>;

    /// Makes `to` a second descriptor for the open file `fd`, and closes what it was before.
    ///
    /// # Errors
    /// EBADF, if `fd` isn't open.
    fn duplicate_to(&mut self, fd: i32, to: i32) -> Result<(), Errno>;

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

    /// Whether it is, or was made from, one of the three that are open from the start. Those can be
    /// written to; files are open for reading only.
    ///
    /// # Errors
    /// EBADF, if it isn't open.
    fn is_stream(&mut self, fd: i32) -> Result<bool, Errno>;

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

    /// What is in an open directory, itself and the one above it included.
    ///
    /// # Errors
    /// ENOTDIR, if it isn't one, and any other the host has.
    fn list(&mut self, fd: i32) -> Result<Vec<Entry>, Errno>;

    /// The full path of the working directory.
    ///
    /// # Errors
    /// The error to show the guest.
    fn directory(&mut self) -> Result<Vec<u8>, Errno>;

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

/// A name in a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: Vec<u8>,
    pub ino: u64,
    /// What it is, by the numbers of `d_type` in Linux's `struct dirent64`; 0 is unknown.
    pub kind: u8,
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
    pub(crate) fn is_directory(&self) -> bool {
        self.mode & 0o170_000 == 0o040_000
    }

    pub(crate) fn is_link(&self) -> bool {
        self.mode & 0o170_000 == 0o120_000
    }

    /// Whether it is a regular file, and not a pipe, a terminal or the like.
    pub(crate) fn is_regular(&self) -> bool {
        self.mode & 0o170_000 == 0o100_000
    }
}

/// An error number of arm64 Linux. The constants have Linux's own names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub u16);

impl Errno {
    pub const EPERM: Errno = Errno(1);
    pub const ENOENT: Errno = Errno(2);
    pub const ESRCH: Errno = Errno(3);
    pub const EIO: Errno = Errno(5);
    pub const EBADF: Errno = Errno(9);
    pub const EAGAIN: Errno = Errno(11);
    pub const ENOMEM: Errno = Errno(12);
    pub const EACCES: Errno = Errno(13);
    pub const EFAULT: Errno = Errno(14);
    pub const EEXIST: Errno = Errno(17);
    pub const ENOTDIR: Errno = Errno(20);
    pub const EINVAL: Errno = Errno(22);
    pub const ENOTTY: Errno = Errno(25);
    pub const EROFS: Errno = Errno(30);
    pub const EPIPE: Errno = Errno(32);
    pub const ERANGE: Errno = Errno(34);
    pub const ENAMETOOLONG: Errno = Errno(36);
    pub const ENOSYS: Errno = Errno(38);
    pub const ELOOP: Errno = Errno(40);
}
