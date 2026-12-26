//! Pages, and files that are in memory.

use crate::sys::{self, Thread, done};

const MIB: usize = 1 << 20;
/// The smaller of the page sizes.
const PAGE: usize = 4096;

pub(super) fn churn(times: u64, _: *const u8) {
    for _ in 0..times {
        let memory = sys::map(MIB);
        for at in (0..MIB).step_by(PAGE) {
            // SAFETY: inside what was just mapped.
            unsafe { memory.wrapping_add(at).write_volatile(1) };
        }
        // SAFETY: mapped above, and nobody has it.
        unsafe { sys::unmap(memory, MIB) };
    }
}

pub(super) fn churn_threads(times: u64, path: *const u8) {
    extern "C" fn work(both: u64) {
        sys::stay_on((both >> 32) as u32);
        churn(both & 0xffff_ffff, core::ptr::null());
    }
    let others = [1, 2, 3].map(|cpu| Thread::new(work, cpu << 32 | times));
    sys::stay_on(0);
    churn(times, path);
    for other in others {
        other.join();
    }
}

/// A file of 1 MiB, all of it there, and as much memory.
fn file() -> (u64, *mut u8) {
    let memory = sys::map(MIB);
    // SAFETY: it reads the name.
    let file = unsafe { done(sys::MEMFD_CREATE, [c"speed".as_ptr() as u64, 0, 0, 0, 0, 0]) };
    write(file, memory, MIB, 1);
    (file, memory)
}

/// Pieces of the file, one after the other, from its start again after its end.
fn pieces(bytes: usize, times: u64) -> impl Iterator<Item = u64> {
    (0..times).map(move |n| n * bytes as u64 % MIB as u64)
}

fn write(file: u64, memory: *mut u8, bytes: usize, times: u64) {
    for at in pieces(bytes, times) {
        // SAFETY: it reads `bytes` of the 1 MiB.
        unsafe { done(sys::PWRITE64, [file, memory as u64, bytes as u64, at, 0, 0]) };
    }
}

fn read(file: u64, memory: *mut u8, bytes: usize, times: u64) {
    for at in pieces(bytes, times) {
        // SAFETY: it writes `bytes` of the 1 MiB.
        unsafe { done(sys::PREAD64, [file, memory as u64, bytes as u64, at, 0, 0]) };
    }
}

pub(super) fn write_small(times: u64, _: *const u8) {
    let (file, memory) = file();
    write(file, memory, PAGE, times);
}

pub(super) fn read_small(times: u64, _: *const u8) {
    let (file, memory) = file();
    read(file, memory, PAGE, times);
}

pub(super) fn write_large(times: u64, _: *const u8) {
    let (file, memory) = file();
    write(file, memory, MIB, times);
}

pub(super) fn read_large(times: u64, _: *const u8) {
    let (file, memory) = file();
    read(file, memory, MIB, times);
}
