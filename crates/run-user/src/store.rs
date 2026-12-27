//! The translation file as an ordinary file.

use std::fs::{File, OpenOptions};
use std::io;
use std::ops::Range;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use cache::store::{Act, Identity, Sink};
use sha2::{Digest, Sha256};
use state::Plan;

/// A translation file: a sparse one that always has this length, unless it was longer.
pub struct StoreFile {
    file: File,
    size: usize,
    /// Another process has the file, or it takes nothing more.
    done: AtomicBool,
    /// It took the last list.
    took: AtomicBool,
}

const SIZE: u64 = 1 << 30;

impl StoreFile {
    /// Opens the file, or makes it. While another process has it open, nothing is added to it.
    ///
    /// # Errors
    /// What the system says.
    pub fn open(path: &Path) -> io::Result<StoreFile> {
        let mut options = OpenOptions::new();
        // It holds the program's code, translated, so it is the user's alone.
        options.read(true).write(true).create(true).mode(0o600);
        let file = options.open(path)?;
        let alone = file.try_lock().is_ok();
        let mut size = file.metadata()?.len();
        if alone && size < SIZE {
            file.set_len(SIZE)?;
            size = SIZE;
        }
        Ok(StoreFile {
            file,
            size: size as usize,
            done: AtomicBool::new(!alone),
            took: AtomicBool::new(true),
        })
    }

    /// Whether the list was done.
    fn act(&self, acts: Vec<Act>) -> io::Result<()> {
        acts.into_iter().try_for_each(|act| match act {
            Act::Write { to, bytes } => self.file.write_all_at(&bytes, to as u64),
            Act::GiveBack(range) => self.give_back(range),
            // The kernel does that by itself.
            Act::ReadAhead(_) => Ok(()),
        })
    }

    #[cfg(target_os = "linux")]
    fn give_back(&self, range: Range<usize>) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let how = libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE;
        let (at, len) = (range.start as i64, range.len() as i64);
        // SAFETY: it touches no memory.
        let done = unsafe { libc::fallocate(self.file.as_raw_fd(), how, at, len) };
        (done == 0)
            .then_some(())
            .ok_or_else(io::Error::last_os_error)
    }

    /// Only if it is the whole file.
    #[cfg(not(target_os = "linux"))]
    fn give_back(&self, range: Range<usize>) -> io::Result<()> {
        if range == (0..self.size) {
            self.file.set_len(0)?;
            self.file.set_len(self.size as u64)?;
        }
        Ok(())
    }
}

impl cache::store::File for StoreFile {
    fn size(&self) -> usize {
        self.size
    }

    fn read(&self, at: usize, to: &mut [u8]) -> bool {
        self.file.read_exact_at(to, at as u64).is_ok()
    }
}

impl Sink for StoreFile {
    fn ready(&self) -> bool {
        !self.done.load(Ordering::Relaxed)
    }

    fn took(&self) -> bool {
        self.took.load(Ordering::Relaxed)
    }

    fn hand(&self, acts: Vec<Act>) {
        if !self.ready() {
            return;
        }
        let did = self.act(acts);
        self.took.store(did.is_ok(), Ordering::Relaxed);
        if let Err(error) = did {
            eprintln!("run-user: nothing more is added to the translation file: {error}");
            self.done.store(true, Ordering::Relaxed);
        }
    }
}

/// What this program's units are made by and for. Another build of it is another translator.
///
/// # Errors
/// What the system says of this program's own file.
pub fn identity(plan: &Plan, hwcap: [u64; 2]) -> io::Result<Identity> {
    let program = std::fs::read(std::env::current_exe()?)?;
    let [a, b, c, d, ..] = <[u8; 32]>::from(Sha256::digest(program));
    Ok(Identity {
        translator: u32::from_le_bytes([a, b, c, d]),
        plan: plan.id,
        host_features: plan.features.0,
        guest_features: hwcap[0] ^ hwcap[1].rotate_left(32),
    })
}

#[cfg(test)]
mod tests {
    use cache::store::File as _;

    use super::*;

    #[test]
    fn one_process_writes_and_each_reads_what_is_there() {
        const BLOCK: usize = cache::store::ALIGN;
        let path = std::env::temp_dir().join(format!("rootstock-store-{}", std::process::id()));
        let file = StoreFile::open(&path).unwrap();
        assert_eq!(file.size() as u64, SIZE);
        let write = |to, byte| Act::Write {
            to,
            bytes: vec![byte; BLOCK],
        };
        file.hand(vec![write(BLOCK, 1), write(2 * BLOCK, 2)]);
        let other = StoreFile::open(&path).unwrap();
        assert!(file.ready() && file.took() && !other.ready());
        let read = |file: &StoreFile, at| {
            let mut bytes = [9; 2];
            assert!(file.read(at, &mut bytes));
            bytes
        };
        for file in [&file, &other] {
            assert_eq!(read(file, 2 * BLOCK - 1), [1, 2]);
            assert_eq!(read(file, BLOCK - 1), [0, 1]);
            assert!(!file.read(file.size() - 1, &mut [0; 2]));
        }
        other.hand(vec![write(BLOCK, 3)]);
        assert_eq!(read(&file, BLOCK), [1, 1]);
        file.hand(vec![Act::GiveBack(0..file.size())]);
        assert_eq!(read(&file, 2 * BLOCK - 1), [0, 0]);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_longer_file_stays_as_long() {
        let path = std::env::temp_dir().join(format!("rootstock-long-{}", std::process::id()));
        File::create(&path).unwrap().set_len(2 * SIZE).unwrap();
        assert_eq!(StoreFile::open(&path).unwrap().size() as u64, 2 * SIZE);
        std::fs::remove_file(&path).unwrap();
    }
}
