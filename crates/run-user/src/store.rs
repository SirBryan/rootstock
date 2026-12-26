//! The translation file as an ordinary file.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use cache::store::{ALIGN, Digest, Identity, Sink};
use sha2::{Digest as _, Sha256};
use state::Plan;

/// A translation file, as it was when it was opened, and batches behind that.
pub struct StoreFile {
    file: File,
    size: usize,
    /// Where the next batch goes. [`FULL`]: nowhere.
    end: AtomicU64,
}

const FULL: u64 = u64::MAX;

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
        let size = file.metadata()?.len();
        let end = if alone { size } else { FULL };
        Ok(StoreFile {
            file,
            size: size as usize,
            end: AtomicU64::new(end),
        })
    }
}

impl cache::store::File for StoreFile {
    fn size(&self) -> usize {
        self.size
    }

    fn read(&self, at: usize, to: &mut [u8]) -> bool {
        self.file.read_exact_at(to, at as u64).is_ok()
    }

    fn digest(&self, bytes: &[u8]) -> Digest {
        Sha256::digest(bytes).into()
    }
}

impl Sink for StoreFile {
    fn ready(&self) -> bool {
        self.end.load(Ordering::Relaxed) != FULL
    }

    fn append(&self, batch: Vec<u8>) {
        let at = self
            .end
            .load(Ordering::Relaxed)
            .next_multiple_of(ALIGN as u64);
        let end = match self.file.write_all_at(&batch, at) {
            Ok(()) => at + batch.len() as u64,
            Err(error) => {
                eprintln!("run-user: nothing more is added to the translation file: {error}");
                FULL
            }
        };
        // One batch at a time comes here.
        self.end.store(end, Ordering::Relaxed);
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
    fn batches_go_to_multiples_behind_what_was_there() {
        let path = std::env::temp_dir().join(format!("rootstock-store-{}", std::process::id()));
        std::fs::write(&path, b"torn").unwrap();
        let file = StoreFile::open(&path).unwrap();
        file.append(vec![1; ALIGN]);
        file.append(vec![2; ALIGN]);
        assert_eq!(file.size(), 4, "as it was at the start");
        let other = StoreFile::open(&path).unwrap();
        assert!(file.ready() && !other.ready(), "one process adds to it");
        assert_eq!(other.size(), 3 * ALIGN);
        let mut bytes = [0; 2];
        assert!(other.read(2 * ALIGN - 1, &mut bytes));
        assert_eq!(bytes, [1, 2]);
        assert!(!other.read(3 * ALIGN - 1, &mut bytes));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_digest_is_sha_256() {
        let path = std::env::temp_dir().join(format!("rootstock-digest-{}", std::process::id()));
        let file = StoreFile::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let digest = file.digest(b"abc");
        assert_eq!(digest[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(digest[28..], [0xf2, 0x00, 0x15, 0xad]);
    }
}
