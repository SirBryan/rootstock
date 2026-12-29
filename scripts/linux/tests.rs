//! What the first process of the Linux that `build.sh` makes runs: without an argument it lists the tests, and with a name it runs that
//! one. Each asks something of the kernel or of the CPU whose right answer is known.

use std::io::{Read, Write, pipe};
use std::process::{Command, ExitCode};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use std::{arch::asm, ffi::c_int, ffi::c_void, ptr, thread};

unsafe extern "C" {
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
    fn signal(number: c_int, handler: extern "C" fn(c_int)) -> *mut c_void;
    fn raise(number: c_int) -> c_int;
    fn mmap(
        at: *mut c_void,
        len: usize,
        may: c_int,
        how: c_int,
        file: c_int,
        from: i64,
    ) -> *mut c_void;
    fn mprotect(at: *mut c_void, len: usize, may: c_int) -> c_int;
}

const TESTS: [(&str, fn()); 9] = [
    ("numbers", numbers),
    ("memory", memory),
    ("threads", threads),
    ("switches", switches),
    ("processes", processes),
    ("copies-on-write", copies_on_write),
    ("signals", signals),
    ("own-code", own_code),
    ("time", time),
];

fn main() -> ExitCode {
    let Some(name) = std::env::args().nth(1) else {
        TESTS.iter().for_each(|(name, _)| println!("{name}"));
        return ExitCode::SUCCESS;
    };
    // What `processes` starts.
    if name == "seven" {
        return ExitCode::from(7);
    }
    let Some((_, test)) = TESTS.iter().find(|test| test.0 == name) else {
        eprintln!("no test {name}");
        return ExitCode::FAILURE;
    };
    test();
    ExitCode::SUCCESS
}

fn numbers() {
    let sum: f64 = (1..=100_000)
        .map(|n| 1.0 / f64::from(n) / f64::from(n))
        .sum();
    assert!((sum - 1.644_924_066_9).abs() < 1e-9, "{sum}");
    let mut state = 1_u64;
    for _ in 0..1_000_000 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
    }
    let mut again = 1_u64;
    // The same by halves of the product.
    for _ in 0..1_000_000 {
        let (low, high) = (again & 0xffff_ffff, again >> 32);
        let (by_low, by_high) = (
            6_364_136_223_846_793_005 & 0xffff_ffff,
            6_364_136_223_846_793_005 >> 32,
        );
        let product = (low * by_low).wrapping_add(
            (low.wrapping_mul(by_high)
                .wrapping_add(high.wrapping_mul(by_low)))
                << 32,
        );
        again = product.wrapping_add(1_442_695_040_888_963_407);
    }
    assert_eq!(state, again);
}

fn memory() {
    for round in 1..=4_u8 {
        let mut bytes = vec![0_u8; 32 << 20];
        assert!(
            bytes.iter().all(|&byte| byte == 0),
            "new memory isn't empty"
        );
        for (at, byte) in bytes.iter_mut().enumerate().step_by(4096) {
            *byte = round.wrapping_add((at >> 12) as u8);
        }
        let is_kept = |(at, &byte): (usize, &u8)| byte == round.wrapping_add((at >> 12) as u8);
        assert!(bytes.iter().enumerate().step_by(4096).all(is_kept));
    }
}

fn threads() {
    let (count, sum) = (AtomicU64::new(0), Mutex::new(0_u64));
    thread::scope(|scope| {
        for n in 1..=8 {
            let (count, sum) = (&count, &sum);
            scope.spawn(move || {
                for _ in 0..20_000 {
                    count.fetch_add(1, Relaxed);
                    *sum.lock().unwrap() += n;
                }
            });
        }
    });
    assert_eq!(
        (count.into_inner(), sum.into_inner().unwrap()),
        (160_000, 36 * 20_000)
    );
}

fn switches() {
    let ((mut to_here, mut from_there), (mut to_there, mut from_here)) =
        (pipe().unwrap(), pipe().unwrap());
    let there = thread::spawn(move || {
        let mut byte = [0];
        while to_there.read(&mut byte).unwrap() == 1 {
            from_there.write_all(&[byte[0].wrapping_add(1)]).unwrap();
        }
    });
    for n in 0..5000_u32 {
        let mut byte = [n as u8];
        from_here.write_all(&byte).unwrap();
        to_here.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], (n as u8).wrapping_add(1));
    }
    drop(from_here);
    there.join().unwrap();
}

fn processes() {
    for _ in 0..50 {
        let status = Command::new("/proc/self/exe")
            .arg("seven")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(7));
    }
}

fn copies_on_write() {
    let mut bytes = vec![1_u8; 4 << 20];
    for round in 2..12 {
        // SAFETY: this process has one thread, and the child only writes to memory and ends.
        let child = unsafe { fork() };
        assert!(child >= 0, "no fork");
        bytes.fill(if child == 0 { 0 } else { round });
        let is_own = bytes
            .iter()
            .all(|&byte| byte == if child == 0 { 0 } else { round });
        if child == 0 {
            // SAFETY: it ends the child at once.
            unsafe { _exit(c_int::from(!is_own)) }
        }
        let mut status = -1;
        // SAFETY: `status` is what it fills in.
        assert_eq!(unsafe { waitpid(child, &raw mut status, 0) }, child);
        assert!(is_own && status == 0, "{status:#x}");
    }
}

static TAKEN: AtomicU64 = AtomicU64::new(0);

extern "C" fn take(_: c_int) {
    TAKEN.fetch_add(1, Relaxed);
}

fn signals() {
    const SIGUSR1: c_int = 10;
    // SAFETY: the handler only counts.
    unsafe { signal(SIGUSR1, take) };
    for n in 1..=10_000 {
        // SAFETY: it has a handler.
        assert_eq!(unsafe { raise(SIGUSR1) }, 0);
        assert_eq!(TAKEN.load(Relaxed), n);
    }
}

/// Writes a function to the same place again and again, and calls it each time, as an engine for JavaScript does.
fn own_code() {
    const LEN: usize = 64 << 10;
    const READ: c_int = 1;
    const WRITE: c_int = 2;
    const EXECUTE: c_int = 4;
    const OF_ITS_OWN: c_int = 2;
    const OF_NO_FILE: c_int = 0x20;
    // SAFETY: new memory, wherever the kernel likes.
    let at = unsafe {
        mmap(
            ptr::null_mut(),
            LEN,
            READ | WRITE,
            OF_ITS_OWN | OF_NO_FILE,
            -1,
            0,
        )
    };
    assert_ne!(at.addr(), usize::MAX, "no memory");
    for n in 0..2000_u32 {
        // SAFETY: the memory is this function's own, and nobody runs it now.
        assert_eq!(unsafe { mprotect(at, LEN, READ | WRITE) }, 0);
        // MOVZ W0, #n; RET
        // SAFETY: it may be written, and is as long as that.
        unsafe {
            at.cast::<[u32; 2]>()
                .write_volatile([0x5280_0000 | n << 5, 0xd65f_03c0])
        };
        // SAFETY: as Arm's manual asks of who writes instructions.
        unsafe { asm!("dc cvau, {0}", "dsb ish", "ic ivau, {0}", "dsb ish", "isb", in(reg) at) };
        // SAFETY: as above.
        assert_eq!(unsafe { mprotect(at, LEN, READ | EXECUTE) }, 0);
        // SAFETY: that is what stands there.
        let code = unsafe { std::mem::transmute::<*mut c_void, extern "C" fn() -> u32>(at) };
        assert_eq!(code(), n);
    }
}

fn time() {
    let mut last = Instant::now();
    for _ in 0..100_000 {
        let now = Instant::now();
        assert!(now >= last, "the clock went back");
        last = now;
    }
    for wait in [1, 5, 20].map(Duration::from_millis) {
        let began = Instant::now();
        thread::sleep(wait);
        assert!(began.elapsed() >= wait);
    }
}
