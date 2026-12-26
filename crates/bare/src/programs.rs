//! The programs, one to a file.
mod exceptions;
mod floating;
mod paging;
mod psci;
mod registers;

use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use bare::PROGRAMS;

use crate::mmu::Granule;
use crate::start::Started;

/// The program that runs.
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Runs a program on the first vCPU.
pub(crate) fn run(number: usize, name: &str) {
    RUNNING.store(number, SeqCst);
    match name {
        "exceptions" => exceptions::run(),
        "registers" => registers::run(),
        "psci" => psci::run(),
        "floating" => floating::run(),
        "paging-16k" => paging::run(Granule::K16),
        "paging-4k" => paging::run(Granule::K4),
        _ => say!("{name} is listed and not there"),
    }
}

/// What the other vCPUs do once started.
pub(crate) fn other(number: usize, started: &Started) -> ! {
    match PROGRAMS[RUNNING.load(SeqCst)].name {
        "psci" => psci::other(number, started),
        name => {
            say!("{name} has nothing to do for vCPU {number}");
            crate::psci::off()
        }
    }
}
