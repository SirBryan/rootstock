//! The host's files, output, time and chance, through the standard library.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirEntryExt, FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::os::{Clock, Entry, Errno, Os, Status};

/// Kinds of [`Entry`].
const UNKNOWN: u8 = 0;
const DIRECTORY: u8 = 4;
const FILE: u8 = 8;
const LINK: u8 = 10;

/// The process this runs in: its three standard streams, its files, its clocks.
#[derive(Debug)]
pub struct StdOs {
    /// With the path each was opened by, which the standard streams have none of.
    files: BTreeMap<i32, (File, Option<PathBuf>)>,
    random: File,
    started: Instant,
}

impl StdOs {
    /// Takes copies of the standard streams, so that a program that closes its own leaves the host's.
    ///
    /// # Errors
    /// A stream can't be copied, or the host has no source of random bytes.
    pub fn new() -> io::Result<StdOs> {
        let streams = [
            io::stdin().as_fd().try_clone_to_owned()?,
            io::stdout().as_fd().try_clone_to_owned()?,
            io::stderr().as_fd().try_clone_to_owned()?,
        ];
        Ok(StdOs {
            files: (0..)
                .zip(streams.map(|stream| (stream.into(), None)))
                .collect(),
            random: File::open("/dev/urandom")?,
            started: Instant::now(),
        })
    }

    fn file(&mut self, fd: i32) -> Result<&mut File, Errno> {
        let (file, _) = self.files.get_mut(&fd).ok_or(Errno::EBADF)?;
        Ok(file)
    }

    /// Puts a file on the lowest free descriptor from `least` on.
    fn add(&mut self, file: File, path: Option<PathBuf>, least: i32) -> i32 {
        let mut fd = least;
        while self.files.contains_key(&fd) {
            fd += 1;
        }
        self.files.insert(fd, (file, path));
        fd
    }

    fn copy(&self, fd: i32) -> Result<(File, Option<PathBuf>), Errno> {
        let (file, path) = self.files.get(&fd).ok_or(Errno::EBADF)?;
        Ok((file.try_clone().map_err(|e| errno(&e))?, path.clone()))
    }
}

impl Os for StdOs {
    fn read(&mut self, fd: i32, to: &mut [u8]) -> Result<usize, Errno> {
        self.file(fd)?.read(to).map_err(|e| errno(&e))
    }

    fn read_at(&mut self, fd: i32, to: &mut [u8], at: u64) -> Result<usize, Errno> {
        self.file(fd)?.read_at(to, at).map_err(|e| errno(&e))
    }

    fn write(&mut self, fd: i32, from: &[u8]) -> Result<usize, Errno> {
        self.file(fd)?.write(from).map_err(|e| errno(&e))
    }

    fn open(&mut self, path: &[u8]) -> Result<i32, Errno> {
        let path = host_path(path);
        let file = File::open(path).map_err(|e| errno(&e))?;
        Ok(self.add(file, Some(path.to_owned()), 0))
    }

    fn duplicate(&mut self, fd: i32, least: i32) -> Result<i32, Errno> {
        let (file, path) = self.copy(fd)?;
        Ok(self.add(file, path, least))
    }

    fn duplicate_to(&mut self, fd: i32, to: i32) -> Result<(), Errno> {
        let copy = self.copy(fd)?;
        self.files.insert(to, copy);
        Ok(())
    }

    fn close(&mut self, fd: i32) -> Result<(), Errno> {
        self.files.remove(&fd).map(drop).ok_or(Errno::EBADF)
    }

    fn seek(&mut self, fd: i32, to: SeekFrom) -> Result<u64, Errno> {
        self.file(fd)?.seek(to).map_err(|e| errno(&e))
    }

    fn is_stream(&mut self, fd: i32) -> Result<bool, Errno> {
        let (_, path) = self.files.get(&fd).ok_or(Errno::EBADF)?;
        Ok(path.is_none())
    }

    fn status(&mut self, fd: i32) -> Result<Status, Errno> {
        self.file(fd)?
            .metadata()
            .map(|m| status(&m))
            .map_err(|e| errno(&e))
    }

    fn status_at(&mut self, path: &[u8], follow: bool) -> Result<Status, Errno> {
        let path = host_path(path);
        let found = if follow {
            fs::metadata(path)
        } else {
            fs::symlink_metadata(path)
        };
        found.map(|m| status(&m)).map_err(|e| errno(&e))
    }

    fn list(&mut self, fd: i32) -> Result<Vec<Entry>, Errno> {
        let (_, path) = self.files.get(&fd).ok_or(Errno::EBADF)?;
        let path = path.as_ref().ok_or(Errno::ENOTDIR)?;
        let mut entries = Vec::new();
        for name in [".", ".."] {
            let ino = fs::metadata(path.join(name)).map_err(|e| errno(&e))?.ino();
            entries.push(Entry {
                name: name.into(),
                ino,
                kind: DIRECTORY,
            });
        }
        for entry in fs::read_dir(path).map_err(|e| errno(&e))? {
            let entry = entry.map_err(|e| errno(&e))?;
            let kind = match entry.file_type().map_err(|e| errno(&e))? {
                kind if kind.is_dir() => DIRECTORY,
                kind if kind.is_file() => FILE,
                kind if kind.is_symlink() => LINK,
                _ => UNKNOWN,
            };
            entries.push(Entry {
                name: entry.file_name().into_vec(),
                ino: entry.ino(),
                kind,
            });
        }
        Ok(entries)
    }

    fn directory(&mut self) -> Result<Vec<u8>, Errno> {
        let path = env::current_dir().map_err(|e| errno(&e))?;
        Ok(path.into_os_string().into_vec())
    }

    fn read_link(&mut self, path: &[u8]) -> Result<Vec<u8>, Errno> {
        let target = fs::read_link(host_path(path)).map_err(|e| errno(&e))?;
        Ok(target.into_os_string().into_vec())
    }

    fn clock(&mut self, clock: Clock) -> Result<Duration, Errno> {
        match clock {
            Clock::Real => SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_err(|_| Errno::EINVAL),
            Clock::Monotonic => Ok(self.started.elapsed()),
        }
    }

    fn random(&mut self, to: &mut [u8]) -> Result<(), Errno> {
        self.random.read_exact(to).map_err(|e| errno(&e))
    }

    fn unsupported(&mut self, what: fmt::Arguments<'_>) {
        // Where standard error is closed there is nobody left to tell.
        let _ = writeln!(io::stderr(), "linux-user: unsupported: {what}");
    }
}

fn host_path(path: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(path))
}

fn status(m: &Metadata) -> Status {
    Status {
        dev: m.dev(),
        ino: m.ino(),
        mode: m.mode(),
        // No file has more links than fit, on any file system there is.
        nlink: u32::try_from(m.nlink()).unwrap_or(u32::MAX),
        uid: m.uid(),
        gid: m.gid(),
        rdev: m.rdev(),
        size: m.size(),
        blksize: u32::try_from(m.blksize()).unwrap_or(u32::MAX),
        blocks: m.blocks(),
        atime: (m.atime(), m.atime_nsec()),
        mtime: (m.mtime(), m.mtime_nsec()),
        ctime: (m.ctime(), m.ctime_nsec()),
    }
}

/// The number arm64 Linux has for an error of the host.
fn errno(e: &io::Error) -> Errno {
    // Every architecture of Linux this runs on shares arm64's numbers.
    #[cfg(target_os = "linux")]
    let same = |_| true;
    // Unix systems agree on the numbers up to EPIPE, but for this one.
    #[cfg(not(target_os = "linux"))]
    let same = |n: u16| n <= Errno::EPIPE.0 && n != Errno::EAGAIN.0;

    match (
        e.raw_os_error().and_then(|n| u16::try_from(n).ok()),
        e.kind(),
    ) {
        (Some(n), _) if same(n) => Errno(n),
        (_, io::ErrorKind::WouldBlock) => Errno::EAGAIN,
        (_, io::ErrorKind::InvalidFilename) => Errno::ENAMETOOLONG,
        // What the standard library refuses by itself: a path with a NUL in it.
        (None, io::ErrorKind::InvalidInput) => Errno::EINVAL,
        _ => Errno::EIO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory that goes away with the test.
    struct Directory(PathBuf);

    impl Directory {
        fn new(name: &str) -> Directory {
            let path = env::temp_dir().join(format!("{name}-{}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Directory(path)
        }

        fn path(&self, name: &str) -> Vec<u8> {
            self.0.join(name).into_os_string().into_vec()
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_is_opened_read_moved_in_described_and_closed() {
        let directory = Directory::new("linux-user-file");
        let path = directory.path("file");
        fs::write(host_path(&path), b"0123456789").unwrap();
        let mut os = StdOs::new().unwrap();
        let fd = os.open(&path).unwrap();
        assert_eq!(fd, 3, "after the standard streams");

        let mut bytes = [0; 4];
        assert_eq!(os.read(fd, &mut bytes), Ok(4));
        assert_eq!(&bytes, b"0123");
        assert_eq!(os.read_at(fd, &mut bytes, 5), Ok(4));
        assert_eq!(&bytes, b"5678");
        assert_eq!(os.seek(fd, SeekFrom::Current(0)), Ok(4));
        assert_eq!(os.seek(fd, SeekFrom::End(-2)), Ok(8));
        assert_eq!(os.read(fd, &mut bytes), Ok(2));
        assert_eq!(os.seek(fd, SeekFrom::Current(-20)), Err(Errno::EINVAL));
        assert_eq!(
            os.write(fd, b"x"),
            Err(Errno::EBADF),
            "it is open for reading only"
        );

        let status = os.status(fd).unwrap();
        assert_eq!(status.size, 10);
        assert!(status.is_regular());
        assert_eq!(os.status_at(&path, true), Ok(status));

        assert_eq!(os.open(&path), Ok(4));
        assert_eq!(os.close(fd), Ok(()));
        assert_eq!(os.close(fd), Err(Errno::EBADF));
        assert_eq!(os.read(fd, &mut bytes), Err(Errno::EBADF));
        assert_eq!(os.open(&path), Ok(3), "the lowest free one");
    }

    #[test]
    fn a_second_descriptor_shares_the_position() {
        let directory = Directory::new("linux-user-second");
        let path = directory.path("file");
        fs::write(host_path(&path), b"0123456789").unwrap();
        let mut os = StdOs::new().unwrap();
        let fd = os.open(&path).unwrap();
        assert_eq!(os.duplicate(fd, 10), Ok(10));
        assert_eq!(os.duplicate(fd, 0), Ok(4), "the lowest free one");
        assert_eq!(os.duplicate_to(fd, 0), Ok(()));
        let mut bytes = [0; 4];
        os.read(fd, &mut bytes).unwrap();
        os.close(fd).unwrap();
        assert_eq!(os.read(10, &mut bytes), Ok(4));
        assert_eq!(&bytes, b"4567");
        assert_eq!(os.read(0, &mut bytes), Ok(2));
        assert_eq!(os.duplicate(fd, 0), Err(Errno::EBADF));
        os.duplicate_to(1, 20).unwrap();
        assert_eq!([10, 20].map(|fd| os.is_stream(fd)), [Ok(false), Ok(true)]);
        assert_eq!(os.duplicate_to(fd, 1), Err(Errno::EBADF));
    }

    #[test]
    fn a_directory_is_listed_with_what_each_name_is() {
        let directory = Directory::new("linux-user-list");
        fs::write(host_path(&directory.path("file")), b"").unwrap();
        fs::create_dir(host_path(&directory.path("inner"))).unwrap();
        std::os::unix::fs::symlink("file", host_path(&directory.path("link"))).unwrap();
        let mut os = StdOs::new().unwrap();
        let fd = os.open(&directory.path("")).unwrap();
        let mut listed: Vec<_> = os
            .list(fd)
            .unwrap()
            .into_iter()
            .map(|entry| (entry.name, entry.kind))
            .collect();
        listed.sort();
        let wanted: [(&[u8], u8); 5] = [
            (b".", 4),
            (b"..", 4),
            (b"file", 8),
            (b"inner", 4),
            (b"link", 10),
        ];
        assert_eq!(listed, wanted.map(|(name, kind)| (name.to_vec(), kind)));
        let fd = os.open(&directory.path("file")).unwrap();
        assert_eq!(os.list(fd), Err(Errno::ENOTDIR));
        assert_eq!(os.list(99), Err(Errno::EBADF));
    }

    #[test]
    fn a_link_is_read_and_followed_only_when_asked() {
        let directory = Directory::new("linux-user-link");
        let (path, link) = (directory.path("file"), directory.path("link"));
        fs::write(host_path(&path), b"abc").unwrap();
        std::os::unix::fs::symlink(host_path(&path), host_path(&link)).unwrap();
        let mut os = StdOs::new().unwrap();
        assert_eq!(os.read_link(&link), Ok(path.clone()));
        assert_eq!(os.read_link(&path), Err(Errno::EINVAL));
        assert!(os.status_at(&link, true).unwrap().is_regular());
        assert!(!os.status_at(&link, false).unwrap().is_regular());
    }

    #[test]
    fn errors_have_the_numbers_of_arm64_linux() {
        let directory = Directory::new("linux-user-errors");
        let mut os = StdOs::new().unwrap();
        assert_eq!(os.open(&directory.path("none")), Err(Errno::ENOENT));
        // Longer than any path: a name that is too long is each file system's own to judge.
        assert_eq!(os.open(&b"/x".repeat(3000)), Err(Errno::ENAMETOOLONG));
        assert_eq!(os.open(b"a\0b"), Err(Errno::EINVAL));
        let blocked = io::Error::from(io::ErrorKind::WouldBlock);
        assert_eq!(errno(&blocked), Errno::EAGAIN);
    }

    #[test]
    fn a_closed_stream_is_closed_for_the_program_alone() {
        let mut os = StdOs::new().unwrap();
        os.close(1).unwrap();
        assert_eq!(os.write(1, b"x"), Err(Errno::EBADF));
        assert!(io::stdout().as_fd().try_clone_to_owned().is_ok());
    }

    #[test]
    fn clocks_go_forward_and_random_bytes_differ() {
        let mut os = StdOs::new().unwrap();
        let first = os.clock(Clock::Monotonic).unwrap();
        assert!(os.clock(Clock::Monotonic).unwrap() >= first);
        assert!(os.clock(Clock::Real).unwrap() > Duration::from_secs(1_600_000_000));
        let (mut a, mut b) = ([0; 32], [0; 32]);
        os.random(&mut a).unwrap();
        os.random(&mut b).unwrap();
        assert_ne!(a, b);
    }
}
