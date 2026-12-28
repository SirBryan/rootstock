//! Code that one CPU puts in place and others run, by the steps that [`cache::Cache`] takes: it is written where code was before, once all
//! have been quiet since the last way there was cut and have run a serializing instruction behind that; and then a store of 4 aligned bytes, the
//! distance of a jump that the others run all the time, leads to it. Nobody runs a mix of the old and the new.
//!
//! `SEEN=60` has it run for so many seconds in place of one.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Relaxed, Release, SeqCst},
};
use std::time::{Duration, Instant};

const PAGE: usize = 4096;
/// Bytes of a place for code: some lines, and the next place right behind it, which a CPU may well fetch as it comes to the end of one.
const PLACE: usize = 256;
const PLACES: usize = 8;
/// Additions in a piece of code, all of one number.
const ADDS: usize = 40;
const RUNNERS: usize = 3;
/// A runner is quiet once in so many runs.
const RUNS: u32 = 64;
/// Fewer pieces of code than this say nothing.
const ENOUGH: u32 = 1000;

struct Memory(*mut u8);
// SAFETY: it is only used by atomics, by whoever has a place to write to, and by CPUs that fetch.
unsafe impl Sync for Memory {}

impl Memory {
    fn new() -> Memory {
        let (len, all) = (
            2 * PAGE,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        );
        // SAFETY: new memory, wherever there is room.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                all,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(at, libc::MAP_FAILED);
        let memory = Memory(at.cast());
        // `jmp` by a distance at 4, which is aligned.
        memory.write(3, &[0xe9]);
        memory
    }

    fn write(&self, at: usize, bytes: &[u8]) {
        assert!(at + bytes.len() <= 2 * PAGE);
        // SAFETY: it is inside, and nobody can be in there, by the steps of the test.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.0.wrapping_add(at), bytes.len())
        };
    }

    /// Writes the code that gives `number` times [`ADDS`].
    fn put(&self, place: usize, number: u32) {
        let mut code = vec![0x31, 0xc0]; // xor eax, eax
        for _ in 0..ADDS {
            code.push(0x05); // add eax, number
            code.extend(number.to_le_bytes());
        }
        code.push(0xc3); // ret
        assert!(code.len() <= PLACE);
        self.write(PAGE + place * PLACE, &code);
    }

    fn lead_to(&self, place: usize) {
        // SAFETY: it is inside and aligned, and nobody writes there in another way.
        let distance = unsafe { AtomicU32::from_ptr(self.0.wrapping_add(4).cast()) };
        distance.store((PAGE + place * PLACE - 8) as u32, Release);
    }

    fn run(&self) -> u32 {
        // SAFETY: the jump leads to a function without arguments that changes no register but its result's.
        let code: extern "C" fn() -> u32 = unsafe { std::mem::transmute(self.0.wrapping_add(3)) };
        code()
    }
}

#[test]
fn who_comes_to_new_code_by_its_last_store_runs_all_of_it() {
    let seconds = std::env::var("SEEN").ok().and_then(|n| n.parse().ok());
    let end = Instant::now() + Duration::from_secs(seconds.unwrap_or(1));
    let memory = &Memory::new();
    // Where the first round takes it to be, or nobody waits for who is still in there when its place is written again.
    memory.put(1, 1);
    memory.lead_to(1);
    // How many ways were cut, what each runner has been quiet since, and whether it ended.
    let (cuts, over) = (&AtomicU64::new(0), &AtomicBool::new(false));
    let quiet = &[const { AtomicU64::new(0) }; RUNNERS];
    let numbers = std::thread::scope(|scope| {
        for quiet in quiet {
            scope.spawn(move || {
                let mut last = 1;
                while !over.load(Relaxed) {
                    quiet.store(cuts.load(SeqCst), SeqCst);
                    // It serializes, as `iret` does.
                    let _ = std::arch::x86_64::__cpuid(0);
                    for _ in 0..RUNS {
                        let sum = memory.run();
                        let number = sum / ADDS as u32;
                        let is_whole = sum.is_multiple_of(ADDS as u32) && number >= last;
                        if !is_whole {
                            over.store(true, Relaxed);
                            quiet.store(u64::MAX, SeqCst);
                            panic!("{sum} behind {last} times {ADDS}");
                        }
                        last = number;
                    }
                }
                quiet.store(u64::MAX, SeqCst);
            });
        }
        // When the way to each place was cut.
        let mut cut = [0; PLACES];
        let mut number = 1;
        // On a full machine a second is not enough for the pieces that the test wants to have seen.
        while (Instant::now() < end || number <= ENOUGH) && !over.load(Relaxed) {
            for _ in 0..100 {
                let (from, to) = (number as usize % PLACES, (number as usize + 1) % PLACES);
                while quiet.iter().any(|quiet| quiet.load(SeqCst) < cut[to]) {
                    std::hint::spin_loop();
                }
                number += 1;
                memory.put(to, number);
                memory.lead_to(to);
                cut[from] = cuts.fetch_add(1, SeqCst) + 1;
            }
        }
        over.store(true, Relaxed);
        number
    });
    println!("{numbers} pieces of code");
    assert!(numbers > ENOUGH, "too few to say anything: {numbers}");
}
