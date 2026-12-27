//! Programs that measure, one to a file. Each repeats the shape of something that is slow in a real system: how many pages,
//! tables and vCPUs, in which order. `cargo xtask case` runs them, and compares monitors by what they say.
//!
//! A case has parts, each with a name. It writes `begin NAME` where a part begins that is measured, and `NAME: MIDDLE ns, LEAST to
//! MOST, of COUNT` behind it, both by [`Samples`]. Between them stands `end TIMES`: how often it was done since, for what the CPU
//! has counted from the one line to the other. All parts together take a few seconds. What a case does for the first time is
//! in no sample, as it is translated then.
mod all;
mod branches;
mod calls;
mod click;
pub(crate) mod common;
mod exits;
mod far;
mod fill;
mod kernel_calls;
mod kicks;
mod lookup;
mod own_page;
mod page;
mod range;
mod switch;
mod visits;

use core::sync::atomic::Ordering::SeqCst;

use crate::programs::RUNNING;

/// Runs a case on the first vCPU.
pub(crate) fn run(number: usize, name: &str) {
    RUNNING.store(number, SeqCst);
    match name {
        "all" => all::run(),
        "branches" => branches::run(),
        "calls" => calls::run(),
        "exits" => exits::run(),
        "far" => far::run(),
        "kernel-calls" => kernel_calls::run(),
        "kicks" => kicks::run(),
        "lookup" => lookup::run(),
        "own-page" => own_page::run(),
        "click" => click::click(),
        "opening" => click::opening(),
        "switch" => switch::run(),
        "page" => page::run(),
        "range" => range::run(),
        "fill" => fill::run(),
        _ => say!("{name} is listed and not there"),
    }
}

/// What the other vCPUs do once started.
pub(crate) fn other(number: usize, name: &str) -> ! {
    match name {
        "click" | "opening" => click::other(number),
        "kicks" => kicks::other(),
        "own-page" => own_page::other(),
        "page" => page::other(),
        "fill" => fill::other(number),
        _ => {
            say!("{name} has nothing to do for vCPU {number}");
            crate::psci::off()
        }
    }
}

/// The virtual counter.
pub(crate) fn now() -> u64 {
    // SAFETY: only waits, so that the counter is read neither before nor after its turn.
    unsafe { core::arch::asm!("isb", options(nomem, nostack)) };
    read!("cntvct_el0")
}

const MOST: usize = 256;

/// How long something took, each time.
pub(crate) struct Samples {
    name: &'static str,
    /// Picoseconds.
    all: [u64; MOST],
    count: usize,
    times: u64,
}

impl Samples {
    /// The part begins here. What it needs is ready, and was done before.
    pub(crate) fn begin(name: &'static str) -> Samples {
        say!("begin {name}");
        Samples {
            name,
            all: [0; MOST],
            count: 0,
            times: 0,
        }
    }

    /// Something that was done `times` times took so many ticks of the counter. The counter may be a slow one, so it should
    /// be many.
    pub(crate) fn add(&mut self, ticks: u64, times: u64) {
        self.times += times;
        let each = u128::from(ticks) * 1_000_000_000_000 / u128::from(read!("cntfrq_el0") * times);
        if let Some(place) = self.all.get_mut(self.count) {
            *place = each as u64;
            self.count += 1;
        }
    }

    /// Whether there is no room for another.
    pub(crate) fn is_full(&self) -> bool {
        self.count == MOST
    }

    /// The part ends here.
    pub(crate) fn tell(self) {
        self.tell_middle();
    }

    /// The same. Gives the middle one, in picoseconds.
    pub(crate) fn tell_middle(mut self) -> u64 {
        // Before what follows is translated.
        say!("end {}", self.times);
        let name = self.name;
        let all = &mut self.all[..self.count];
        all.sort_unstable();
        if let [least, .., most] = *all {
            let ns = |ps: u64| (ps / 1000, ps % 1000 / 100);
            let [middle, least, most] = [all[all.len() / 2], least, most].map(ns);
            say!(
                "{name}: {}.{} ns, {}.{} to {}.{}, of {}",
                middle.0,
                middle.1,
                least.0,
                least.1,
                most.0,
                most.1,
                all.len()
            );
        }
        all.get(all.len() / 2).copied().unwrap_or(0)
    }
}
