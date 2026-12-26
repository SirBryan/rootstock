//! Pages, and files that are in memory.

use core::sync::atomic::{
    AtomicBool,
    Ordering::{Relaxed, SeqCst},
};

use crate::sys::{self, Thread, done};

const MIB: usize = 1 << 20;
/// The smaller of the page sizes.
const PAGE: usize = 4096;
/// The larger, which holds one page of each.
const LARGE_PAGE: usize = 16 << 10;

/// `times` is a multiple of the 64 pages that are mapped at once: fewer than a huge page has.
pub(super) fn fault(times: u64, _: *const u8) {
    for _ in 0..times / (MIB / LARGE_PAGE) as u64 {
        let memory = sys::map(MIB);
        for at in (0..MIB).step_by(LARGE_PAGE) {
            // SAFETY: inside what was just mapped.
            unsafe { memory.wrapping_add(at).read_volatile() };
        }
        // SAFETY: mapped above, and nobody has it.
        unsafe { sys::unmap(memory, MIB) };
    }
}

pub(super) fn map(times: u64, _: *const u8) {
    for _ in 0..times {
        let memory = sys::map(LARGE_PAGE);
        // SAFETY: just mapped.
        unsafe { memory.write_volatile(1) };
        // SAFETY: as above, and nobody has it.
        unsafe { sys::unmap(memory, LARGE_PAGE) };
    }
}

/// The other CPU has the same address space, so it is to forget each page too.
pub(super) fn map_beside(times: u64, path: *const u8) {
    beside(|| map(times, path));
}

/// Runs `work` on one CPU while a thread of this process runs on another, and makes no call.
pub(super) fn beside(work: impl FnOnce()) {
    static OVER: AtomicBool = AtomicBool::new(false);
    static THERE: AtomicBool = AtomicBool::new(false);
    extern "C" fn run(_: u64) {
        sys::stay_on(1);
        THERE.store(true, SeqCst);
        #[expect(
            clippy::missing_spin_loop,
            reason = "many hints in a row leave a virtual machine"
        )]
        while !OVER.load(Relaxed) {}
    }
    OVER.store(false, SeqCst);
    THERE.store(false, SeqCst);
    let other = Thread::new(run, 0);
    sys::stay_on(0);
    while !THERE.load(Relaxed) {
        core::hint::spin_loop();
    }
    work();
    OVER.store(true, SeqCst);
    other.join();
}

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

pub(super) fn write_byte(times: u64, _: *const u8) {
    let (file, memory) = file();
    write(file, memory, 1, times);
}

pub(super) fn read_byte(times: u64, _: *const u8) {
    let (file, memory) = file();
    read(file, memory, 1, times);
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
