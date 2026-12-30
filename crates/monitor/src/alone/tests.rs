//! vCPUs that try such pairs, give up behind the first try, or only store, in every order of their steps that has a few switches, and in random
//! ones. Time goes on with each step.
use core::cell::Cell;
use std::boxed::Box;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::vec::Vec;

use super::{AHEAD, Alone, FIRM, PRICE, SeqCst, Time, WHOLE};
use crate::orders::turns::{Choice, Ran, every, run, step, wait};

const CPUS: usize = 3;
/// So many steps are 100 us: about as many as a try takes with nobody else on the CPU, so that it is often cut off.
const UNIT: u64 = 40;

#[derive(Clone, Copy, Debug)]
enum Do {
    /// Pairs until one is done.
    Pair,
    /// One pair, and it never tries again.
    GiveUp,
    /// A store in ARM code, behind some other instructions.
    Store,
    /// It waits for a device for longer than anybody is kept out, and nobody waits for it. Then it stores in ARM code.
    Device,
}
use Do::{Device, GiveUp, Pair, Store};

/// A fault that the histories have to find.
#[derive(Clone, Copy, PartialEq)]
enum Plant {
    None,
    /// Whoever goes in looks whether it is kept out, and says only then that it is inside.
    LooksFirst,
    /// Nobody waits for the others to come out.
    WaitsForNobody,
    /// Whoever could not wait until they were out goes on as if they were.
    WaitsInVain,
    /// The others may end it also while it stores.
    NotFirm,
    /// Whoever comes back from a device goes in as if it had been there all the time.
    ComesBack,
}

struct World {
    alone: Alone,
    now: Cell<u64>,
    is_inside: [Cell<bool>; CPUS],
    stores: Cell<u64>,
    /// What `stores` was when all others were out for this one, and its own since.
    were: [Cell<u64>; CPUS],
    plant: Plant,
}

impl World {
    fn time(&self) -> Time {
        Time {
            now: self.now.get(),
            unit: UNIT,
        }
    }

    fn step(&self) {
        self.now.set(self.now.get() + 1);
        step();
    }

    /// One that waits.
    fn wait(&self) {
        self.now.set(self.now.get() + 1);
        wait();
    }

    fn go_in(&self, cpu: usize) {
        if self.plant == Plant::LooksFirst {
            while self.alone.waits_for(cpu, self.time()).is_some() {
                self.wait();
            }
            self.step();
            self.is_inside[cpu].set(true);
            return;
        }
        self.is_inside[cpu].set(true);
        while self.alone.is_anothers(cpu) {
            self.is_inside[cpu].set(false);
            while self.alone.waits_for(cpu, self.time()).is_some() {
                self.wait();
            }
            self.step();
            self.is_inside[cpu].set(true);
        }
    }

    /// Whether they are, before half the time is over.
    fn are_out(&self, cpu: usize, began: u64) -> bool {
        let others = || (0..CPUS).filter(|&other| other != cpu);
        for other in others().filter(|_| self.plant != Plant::WaitsForNobody) {
            self.step();
            while self.is_inside[other].get() {
                if self.now.get() - began >= WHOLE * UNIT / 2 {
                    return self.plant == Plant::WaitsInVain;
                }
                // Longer than a step.
                self.now.set(self.now.get() + UNIT / 8);
                self.wait();
            }
        }
        true
    }

    /// Whether its store was done.
    fn pair(&self, cpu: usize) -> bool {
        self.go_in(cpu);
        // The two loads.
        self.step();
        self.step();
        self.is_inside[cpu].set(false);
        if self.alone.is_kept(cpu) {
            if self.plant == Plant::NotFirm {
                self.alone.whose.fetch_and(!FIRM, SeqCst);
            }
            self.step();
            assert_eq!(
                self.stores.get(),
                self.were[cpu].get(),
                "vCPU {cpu} stores behind another one"
            );
            self.stores.set(self.stores.get() + 1);
            self.alone.done(UNIT);
            return true;
        }
        let time = self.time();
        if let Some(word) = self.alone.begin(cpu, time) {
            if self.are_out(cpu, time.now) {
                self.were[cpu].set(self.stores.get());
            } else {
                self.alone.end(word);
            }
        }
        false
    }

    fn does(&self, cpu: usize, what: Do) {
        match what {
            Pair => while !self.pair(cpu) {},
            GiveUp => drop(self.pair(cpu)),
            Store | Device => {
                if matches!(what, Device) {
                    (0..2 * WHOLE * UNIT).for_each(|_| self.step());
                }
                if matches!(what, Device) && self.plant == Plant::ComesBack {
                    self.is_inside[cpu].set(true);
                } else {
                    self.go_in(cpu);
                }
                // For longer than anybody waits for it.
                (0..8).for_each(|_| self.step());
                self.stores.set(self.stores.get() + 1);
                // Its own are no matter to its next pair.
                self.were[cpu].set(self.were[cpu].get() + 1);
                self.is_inside[cpu].set(false);
            }
        }
    }
}

fn went(does: [&[Do]; CPUS], plant: Plant, choice: Choice) -> Ran {
    let world = World {
        alone: Alone::new(),
        now: Cell::new(1000),
        is_inside: Default::default(),
        stores: Cell::new(0),
        were: Default::default(),
        plant,
    };
    let tasks = (0..).zip(does).map(|(cpu, list)| {
        let world = &world;
        let task = move || list.iter().for_each(|&what| world.does(cpu, what));
        Box::new(task) as Box<dyn FnOnce() + '_>
    });
    let ran = run(choice, false, tasks.collect());
    let least = does.iter().copied().flatten();
    let least = least.filter(|what| !matches!(what, GiveUp)).count();
    assert!(
        world.stores.get() >= least as u64,
        "each is done in the end"
    );
    ran
}

const HISTORIES: [[&[Do]; CPUS]; 5] = [
    [&[Pair, Pair, Pair], &[Device, Store], &[Device]],
    [&[Pair, Pair], &[Store, Store, Store], &[Store, Store]],
    [&[Pair, Pair], &[Pair, Store], &[Pair]],
    [&[GiveUp, Store, Pair], &[Store, Store], &[Pair, Store]],
    [&[GiveUp], &[GiveUp, Pair], &[Store, GiveUp, GiveUp, Store]],
];

fn seeds(n: u64) -> impl Iterator<Item = Choice> {
    (0..n).map(|n| Choice::Seed {
        state: (n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
        one_in: [2, 5, 20][n as usize % 3],
        naps: [0, 50][n as usize / 3 % 2],
    })
}

#[test]
fn whoever_is_alone_has_seen_all_stores_and_all_get_done() {
    for does in HISTORIES {
        let orders = every(2, |picks| went(does, Plant::None, Choice::Given(picks)));
        std::println!("{orders} orders");
        seeds(3000).for_each(|choice| drop(went(does, Plant::None, choice)));
    }
}

#[test]
fn each_fault_in_keeping_others_out_is_seen() {
    let is_seen = |does, plant| {
        let goes_wrong =
            |choice| catch_unwind(AssertUnwindSafe(|| went(does, plant, choice))).is_err();
        seeds(3000).any(goes_wrong)
    };
    for plant in [
        Plant::LooksFirst,
        Plant::WaitsForNobody,
        Plant::WaitsInVain,
        Plant::NotFirm,
        Plant::ComesBack,
    ] {
        let seen: Vec<_> = HISTORIES.map(|does| is_seen(does, plant)).into();
        std::println!("{}: {seen:?}", plant as usize);
        assert!(seen.contains(&true), "{}", plant as usize);
    }
}

/// So many cycles in 100 us, as at 3 GHz.
const CYCLES: u64 = 300_000;
const US: u64 = CYCLES / 100;

/// Somebody asks each microsecond and never gets anything done, and another one goes in as soon as it may. When it was kept out, in microseconds.
fn kept_out(for_us: u64, from: u64) -> Vec<(u64, u64)> {
    let alone = Alone::new();
    let (mut since, mut all) = (None, Vec::new());
    for us in 0..for_us {
        let time = Time {
            now: from + us * US,
            unit: CYCLES,
        };
        let is_out = alone.waits_for(1, time).is_some() && alone.is_anothers(1);
        match since {
            None if is_out => since = Some(us),
            Some(began) if !is_out => {
                all.push((began, us));
                since = None;
            }
            _ => {}
        }
        // Which begins behind this look, so the next one is the first that finds it.
        alone.begin(0, time);
    }
    all
}

#[test]
fn whoever_gets_nothing_done_keeps_the_others_out_for_a_twentieth_of_any_10_ms_at_most() {
    const LOOKED_AT: u64 = 10_000;
    // From a counter whose highest bits change meanwhile, too.
    for from in [CYCLES, (1 << 56) - 20 * LOOKED_AT * US] {
        let all = kept_out(10 * LOOKED_AT, from);
        assert!(all.iter().all(|(began, end)| end - began <= 100), "{all:?}");
        for &(first, _) in &all {
            let within = all
                .iter()
                .filter(|(began, _)| (first..first + LOOKED_AT).contains(began));
            let sum: u64 = within.map(|(began, end)| end - began).sum();
            assert!(sum <= LOOKED_AT / 20, "{sum} us from {first} on");
        }
        let sum: u64 = all.iter().map(|(began, end)| end - began).sum();
        let whole = 10 * LOOKED_AT;
        assert!((whole / 50..=whole / 35).contains(&sum), "{sum} us in all");
    }
}

#[test]
fn whoever_gets_something_done_may_go_on() {
    let alone = Alone::new();
    for n in 0..1000 {
        let time = Time {
            now: CYCLES + n,
            unit: CYCLES,
        };
        assert!(alone.begin(0, time).is_some());
        assert!(alone.is_kept(0));
        alone.done(CYCLES);
    }
}

/// A machine that goes on elsewhere may find a counter that is far behind.
#[test]
fn a_counter_that_was_set_back_keeps_nobody_out() {
    let alone = Alone::new();
    let at = |now| Time { now, unit: CYCLES };
    let late = 1 << 50;
    for _ in 0..=AHEAD / PRICE {
        let word = alone.begin(0, at(late)).expect("nothing is owed");
        alone.end(word);
    }
    assert_eq!(alone.begin(0, at(late)), None, "too much is owed");
    assert!(alone.begin(0, at(CYCLES)).is_some());
    // The next one was in the middle of it.
    let alone = Alone::new();
    assert!(alone.begin(0, at(late)).is_some());
    assert_eq!(alone.waits_for(1, at(CYCLES)), Some(0));
    assert_eq!(alone.waits_for(1, at(CYCLES)), None);
}
