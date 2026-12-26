//! The CPU's counters, by Linux's `perf_event_open`: this process's own instructions and cycles, and the
//! places where cycles went. A system that forbids them gives none.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

/// `PERF_COUNT_HW_CPU_CYCLES` and `PERF_COUNT_HW_INSTRUCTIONS`.
pub(crate) const CYCLES: u64 = 0;
pub(crate) const INSTRUCTIONS: u64 = 1;

/// The thread that asks, where the number of a process is wanted.
pub(crate) const THIS: u32 = 0;

/// `struct perf_event_attr`, as far as its version 5 goes.
#[derive(Default)]
#[repr(C)]
struct Attributes {
    /// `PERF_TYPE_HARDWARE` is 0.
    kind: u32,
    size: u32,
    config: u64,
    period: u64,
    sample: u64,
    read: u64,
    flags: u64,
    rest: [u64; 8],
}
/// Not the kernel's part, nor a hypervisor's.
const EXCLUDE_KERNEL: u64 = 1 << 5 | 1 << 6;
/// The children that this process starts from then on, too.
const INHERIT: u64 = 1 << 1;
/// `PERF_SAMPLE_IP`.
const SAMPLE_ADDRESS: u64 = 1;

fn open(process: u32, config: u64, period: u64, flags: u64) -> io::Result<File> {
    let attributes = Attributes {
        size: size_of::<Attributes>() as u32,
        config,
        period,
        sample: if period == 0 { 0 } else { SAMPLE_ADDRESS },
        flags: EXCLUDE_KERNEL | flags,
        ..Attributes::default()
    };
    // One thread, on any CPU, in no group, without flags.
    // SAFETY: the structure says its own size, and is only read.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_perf_event_open,
            &raw const attributes,
            process,
            -1,
            -1,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just opened, and nothing else has it.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

/// Counts from when it was made.
pub(crate) struct Counter(Option<File>);

impl Counter {
    pub(crate) fn new(what: u64) -> Counter {
        Counter(open(THIS, what, 0, 0).ok())
    }

    /// Of this process, which does little meanwhile, and of the children it starts and waits for.
    pub(crate) fn of_children(what: u64) -> Counter {
        Counter(open(THIS, what, 0, INHERIT).ok())
    }

    pub(crate) fn read(&mut self) -> Option<u64> {
        let mut value = [0; 8];
        self.0.as_mut()?.read_exact(&mut value).ok()?;
        Some(u64::from_ne_bytes(value))
    }
}

/// Bytes of records: with the page before them, what Linux lets any user have.
const RECORDS: usize = 512 << 10;
const PAGE: usize = 4096;
/// Where the first page says how many bytes of records were written.
const HEAD: usize = 1024;

/// Notes where a thread is every `period` cycles, until it has noted [`RECORDS`] / 16 places.
pub(crate) struct Sampler {
    _file: File,
    page: *mut u8,
}

impl Sampler {
    /// Of the first thread of a process.
    pub(crate) fn new(process: u32, period: u64) -> io::Result<Sampler> {
        let file = open(process, CYCLES, period, 0)?;
        let rights = libc::PROT_READ | libc::PROT_WRITE;
        let fd = file.as_raw_fd();
        // SAFETY: at an address of the system's choice, so nothing else is there.
        let page = unsafe {
            libc::mmap(
                ptr::null_mut(),
                PAGE + RECORDS,
                rights,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if page == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Sampler {
            _file: file,
            page: page.cast(),
        })
    }

    /// The addresses.
    pub(crate) fn places(&self) -> Vec<u64> {
        /// `PERF_RECORD_SAMPLE`.
        const SAMPLE: u32 = 9;
        // SAFETY: in the first page, aligned.
        let head = unsafe { &*self.page.wrapping_add(HEAD).cast::<AtomicU64>() }
            .load(Ordering::Acquire) as usize;
        let mut places = Vec::new();
        let mut at = 0;
        while at + 16 <= head.min(RECORDS) {
            // SAFETY: a record that was written, at a multiple of 8, whose first word is its header.
            let header = unsafe { self.page.wrapping_add(PAGE + at).cast::<u64>().read() };
            if header as u32 == SAMPLE {
                // SAFETY: as above; a sample's address follows.
                places.push(unsafe { self.page.wrapping_add(PAGE + at + 8).cast::<u64>().read() });
            }
            at += ((header >> 48) as usize).max(8);
        }
        places
    }
}
