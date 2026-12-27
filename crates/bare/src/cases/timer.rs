//! The virtual timer as a kernel uses it that has one alone: each write of its distance puts the deadline off, until one
//! comes that is earlier.
use super::measure;
use crate::gic::{self, NONE, VIRTUAL, acknowledge, end};

/// Some seconds, so that it never comes.
const FAR: u64 = 100_000_000;

pub(crate) fn run() {
    gic::start();
    gic::join();
    gic::mark(gic::ENABLE, VIRTUAL);
    set!("cntv_tval_el0", FAR);
    set!("cntv_ctl_el0", 1);
    measure("a deadline put off", 1_000, || {
        for _ in 0..1_000 {
            set!("cntv_tval_el0", FAR);
        }
    });
    // Before any deadline that was asked for above.
    let mut left = FAR / 2;
    measure("an earlier deadline", 100, || {
        for _ in 0..100 {
            // More than the time that one takes.
            left -= 400;
            set!("cntv_tval_el0", left);
        }
    });
    measure(
        "a deadline that comes, taken, ended and put off",
        20,
        || {
            for _ in 0..20 {
                set!("cntv_tval_el0", 1);
                let taken = loop {
                    let taken = acknowledge();
                    if taken < NONE {
                        break taken;
                    }
                };
                // As a kernel's handler does it, so that its line goes down.
                set!("cntv_tval_el0", FAR);
                end(taken);
            }
        },
    );
}
