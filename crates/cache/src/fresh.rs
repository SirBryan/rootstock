//! Code that another CPU has just written: what a vCPU does before it goes there.
//!
//! A CPU may have fetched the bytes at an address before they were written, by a wrong guess of where a branch goes, and run
//! those later. Both makers' manuals say what to do where one CPU writes code and another one runs it (Intel SDM, volume 3A,
//! "Handling Self- and Cross-Modifying Code"; AMD64 APM, volume 2, "Cross-Modifying Code"): the one that writes says so in a
//! variable when it is done, and the other one, once it has seen that, runs a *serializing* instruction before it goes there. A
//! locked one is not enough, and neither names `sysret` or a jump as one. `iret` is one for both.
//!
//! So the cache counts what it writes ([`Fresh::wrote`]) before anybody can find it, and a vCPU that goes into translated code
//! looks whether that has changed ([`Fresh::take_in`]). To have run such an instruction when it was last quiet would not do: memory
//! is written again only after that.
//!
//! **It counts as well what it changes where a vCPU may be**, if the code must not run as it was: a link that is cut or goes to a gate
//! again, and the number that a gate asks for. A CPU may have fetched the old jump. Who has to have let go of it learns that outside of
//! translated code, by a moment that has come or a mark that it gets, and so it goes in behind that. An interrupt
//! has it come out, but neither manual says that this serializes. A link that is made, or goes straight from then on, may run as it was.
//!
//! **In translated code nobody looks.** There a vCPU gets to new code by a link, a gate or a table's entry, each one aligned
//! store, made after the code's bytes. AMD's manual describes this and asks for nothing more, as long as nobody could get to
//! those bytes before that store: nobody could, as they were free or never reached. Intel's says nothing of the case.
//!
//! `take_in` is on the hot path: two loads, unless something was written.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::lock::Line;

pub(crate) struct Fresh {
    /// How often code was written.
    written: Line<AtomicU64>,
    /// What each vCPU last saw of that. Each writes its own.
    seen: Box<[Line<AtomicU64>]>,
}

impl Fresh {
    pub(crate) fn new(cpus: usize) -> Fresh {
        Fresh {
            written: Line(AtomicU64::new(0)),
            seen: (0..cpus).map(|_| Line(AtomicU64::new(0))).collect(),
        }
    }

    /// Code was written that nobody can get to yet, or changed, before anybody is told that the old one is gone.
    pub(crate) fn wrote(&self) {
        self.written.0.fetch_add(1, Ordering::Release);
    }

    /// vCPU `cpu` goes into translated code next, and has found where. Whether something was written since the last time.
    pub(crate) fn take_in(&self, cpu: usize) -> bool {
        let written = self.written.0.load(Ordering::Acquire);
        let seen = &self.seen[cpu].0;
        if seen.load(Ordering::Relaxed) == written {
            return false;
        }
        seen.store(written, Ordering::Relaxed);
        serialize();
        true
    }
}

/// Has the CPU forget what it has fetched. Not by `cpuid`, which leaves a virtual machine.
#[cfg(target_arch = "x86_64")]
fn serialize() {
    // SAFETY: goes on right behind itself, at the same privilege, with the same stack and flags. It writes to the stack below
    // `rsp`, where nothing is, as it isn't said to be `nostack`.
    unsafe {
        core::arch::asm!(
            "mov {at}, rsp",
            "mov {segment:e}, ss",
            "push {segment}",
            "push {at}",
            "pushfq",
            "mov {segment:e}, cs",
            "push {segment}",
            "lea {at}, [rip + 2f]",
            "push {at}",
            "iretq",
            "2:",
            at = out(reg) _, segment = out(reg) _,
            options(preserves_flags),
        );
    }
}

/// The same, for the tests on an ARM host.
#[cfg(target_arch = "aarch64")]
fn serialize() {
    // SAFETY: it changes nothing that a program sees.
    unsafe { core::arch::asm!("isb", options(nostack, preserves_flags)) };
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::time::Instant;

    use super::*;

    #[test]
    fn a_vcpu_serializes_once_for_all_that_was_written_since_it_went_in_last() {
        let fresh = Fresh::new(2);
        assert!(!fresh.take_in(0));
        fresh.wrote();
        fresh.wrote();
        assert!(fresh.take_in(0));
        assert!(!fresh.take_in(0));
        assert!(fresh.take_in(1), "each for itself");
    }

    /// Not a test, but what a way in costs: `cargo nextest run --run-ignored only -p cache a_way_in --no-capture`.
    #[test]
    #[ignore = "it only measures"]
    fn a_way_in_costs() {
        const TIMES: u32 = 10_000_000;
        let fresh = Fresh::new(1);
        for (name, writes) in [("nothing written", false), ("written", true)] {
            let start = Instant::now();
            for _ in 0..TIMES {
                if writes {
                    fresh.wrote();
                }
                core::hint::black_box(fresh.take_in(0));
            }
            std::println!(
                "{name}: {:.2} ns",
                start.elapsed().as_nanos() as f64 / f64::from(TIMES)
            );
        }
    }
}
