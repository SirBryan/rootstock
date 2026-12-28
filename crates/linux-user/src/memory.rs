//! Guest memory, as this crate needs it from whoever runs the program.

use std::ops::Range;

/// The end of the addresses a program can use: 47 bits, the half an x86-64 process has.
pub const ADDRESS_LIMIT: u64 = 1 << 47;

/// The memory a program sees. An implementation sees every change of a mapping here, so it is also
/// told here which translated code to forget.
///
/// Ranges are never empty, and their ends are multiples of the guest's page size.
pub trait Memory {
    /// Copies from memory the guest may read.
    ///
    /// # Errors
    /// Some byte can't be read; `to` may be filled in part.
    fn read(&mut self, address: u64, to: &mut [u8]) -> Result<(), Fault>;

    /// Copies to memory the guest may write.
    ///
    /// # Errors
    /// Some byte can't be written; the others may have been.
    fn write(&mut self, address: u64, from: &[u8]) -> Result<(), Fault>;

    /// The bytes themselves, where the guest may write them and they are this process's memory as well: what is read
    /// from a file needs no second copy then.
    fn bytes(&mut self, _address: u64, _length: usize) -> Option<&mut [u8]> {
        None
    }

    /// Puts zeroed pages at `range`, in place of any the guest had there.
    ///
    /// # Errors
    /// There is no memory, or the range isn't the guest's to use: a program may name any address
    /// below [`ADDRESS_LIMIT`], so an implementation keeps its own memory safe here. Nothing changed.
    fn map(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused>;

    /// Takes away pages, all of which `map` gave. Using them is a fault from here on.
    ///
    /// # Errors
    /// The host could not do it. Nothing changed.
    fn unmap(&mut self, range: Range<u64>) -> Result<(), Refused>;

    /// Changes what the guest may do with pages, all of which `map` gave.
    ///
    /// # Errors
    /// The host could not do it. Nothing changed.
    fn protect(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused>;

    /// Takes the pages at `from` to `to`, where the guest has nothing yet, with their contents and their
    /// rights, of which running code is none and which are the same for all. `to` has as many pages, or
    /// more, of which the last ones are zeroed.
    ///
    /// # Errors
    /// The host could not do it, or can't without a copy, which the program makes as well itself.
    /// Nothing changed.
    fn relocate(&mut self, from: Range<u64>, to: Range<u64>) -> Result<(), Refused>;
}

/// An access the guest itself could not make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault;

/// A mapping the host can't make or change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused;

/// What a program may do with a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rights {
    /// Load from it.
    pub read: bool,
    /// Store to it.
    pub write: bool,
    /// Run code from it.
    pub execute: bool,
}

impl Rights {
    /// Pages for data.
    pub const READ_WRITE: Rights = Rights::new(true, true, false);

    /// Writing and running each bring reading with them, as on arm64 Linux.
    pub(crate) const fn new(read: bool, write: bool, execute: bool) -> Rights {
        Rights {
            read: read || write || execute,
            write,
            execute,
        }
    }
}

/// The guest's page size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageSize {
    /// 4 KiB.
    K4,
    /// 16 KiB, as macOS has.
    #[default]
    K16,
    /// 64 KiB.
    K64,
}

impl PageSize {
    /// The size in bytes.
    #[must_use]
    pub const fn bytes(self) -> u64 {
        match self {
            PageSize::K4 => 4 << 10,
            PageSize::K16 => 16 << 10,
            PageSize::K64 => 64 << 10,
        }
    }

    /// The start of the page `address` is on.
    pub(crate) const fn floor(self, address: u64) -> u64 {
        address & !(self.bytes() - 1)
    }

    /// The first page start at or after `address`, if there is one.
    pub(crate) fn ceil(self, address: u64) -> Option<u64> {
        address.checked_next_multiple_of(self.bytes())
    }
}
