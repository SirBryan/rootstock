//! Several vCPUs with `shadow`'s tables on a simulated machine, with an ARM system above them that
//! maps, unmaps and reuses memory: no access may go where ARM's rules say that it can't.
//!
//! `x86` is the machine and `arm` the system. Each seed is another run, the same one every time:
//!
//! - `RACE_SEEDS=100000 cargo nextest run -p mmu --release race` runs more of them, from the seed
//!   `RACE_FROM` on.
//! - `RACE_TRACE=1` prints the end of a failing run.
#[cfg(test)]
mod arm;
#[cfg(test)]
mod points;
#[cfg(test)]
mod steps;
#[cfg(test)]
mod x86;

#[cfg(test)]
mod tests {
    use crate::arm::{Counts, Guest, MEMORY_MOVED, Question, Space, Use};
    use crate::x86::{Broken, Machine, On, Pending, RESERVED, Random, Rates};
    use mmu::{Access, Failed, Filled, Hardware, Op, Regime, Shadow, Shape, walk};
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// A vCPU: `shadow`, used the way the monitor is to use it, and the ARM code on it.
    struct Vcpu<'a> {
        on: On<'a>,
        shadow: Shadow,
        space: usize,
        /// Where the pages of `Guest::own` are, or 0.
        own: [u64; 2],
    }

    impl Vcpu<'_> {
        fn new(on: On<'_>, shape: Shape) -> Vcpu<'_> {
            let shadow = Shadow::new(&on, shape, on.cpu, Some(RESERVED));
            let mut v = Vcpu {
                on,
                shadow,
                space: 0,
                own: [0; 2],
            };
            v.enter(on.cpu % 2);
            v
        }

        fn below(&self, n: usize) -> usize {
            self.on.step().random.below(n)
        }

        fn enter(&mut self, space: usize) {
            let Space { key, regime } = self.on.step().guest.spaces[space];
            let done = self.shadow.enter(&self.on, &regime, key);
            assert_eq!(done, Ok(()));
            self.space = space;
        }

        /// Between two ARM instructions.
        fn boundary(&mut self) {
            if self.on.interrupted() {
                self.shadow.answer(&self.on);
            }
        }

        /// One load or store, to its end or to the fault that ARM raises.
        fn access(&mut self) {
            let (on, cpu, space) = (self.on, self.on.cpu, self.space);
            let (regime, va, write, kind) = {
                let w = &mut *on.step();
                let va = w.guest.address_in(&mut w.random, space);
                let could_be = va >> 63 == 0 && w.random.one_in(w.rates.as_user);
                let kind = w.random.below(if could_be { 4 } else { 3 });
                (w.guest.spaces[space].regime, va, w.random.one_in(2), kind)
            };
            // A program's, the kernel's with PAN and without, and `LDTR` or `STTR`: the ring it is
            // done in, whether that may touch a program's pages, and whose rights ARM asks for.
            let (ring3, ac, user) = [
                (true, false, true),
                (false, false, false),
                (false, true, false),
                (false, true, true),
            ][kind];
            let what = Use {
                space,
                va,
                pa: 0,
                write,
                user,
                by_hand: false,
            };
            for _ in 0..300 {
                self.boundary();
                let limited = on.step().broken != Broken::LowEnd;
                if kind == 3 && limited && va >= self.shadow.low_end() {
                    self.shadow.close(&on);
                    if self.by_hand(&regime, what, false) {
                        return;
                    }
                } else {
                    let found = on.step().translate(cpu, va, write, ring3, ac);
                    if let Some(pa) = found {
                        let pa = pa.wrapping_sub(MEMORY_MOVED);
                        Self::reach(on, Use { pa, ..what });
                        return;
                    }
                }
                match self.fill(va, write, user, kind == 1) {
                    Ok(Filled::Mapped) => {}
                    Ok(Filled::ByHand(_)) => {
                        if self.by_hand(&regime, what, kind == 1) {
                            return;
                        }
                    }
                    Err(_) => {
                        let plan = {
                            let w = &mut *on.step();
                            let maps = !w.random.one_in(3);
                            maps.then(|| w.guest.plan_for(&mut w.random, space, va))
                        };
                        let Some(plan) = plan.flatten() else {
                            return;
                        };
                        self.store_all(&plan.stores);
                        if let Some(change) = plan.change {
                            self.invalidate(change);
                            self.finish(&[(change, false)]);
                        }
                    }
                }
            }
            on.step().fail("an access never gets done");
        }

        /// The access by the monitor, through a walk of its own. False if that finds a fault.
        fn by_hand(&mut self, regime: &Regime, what: Use, pan: bool) -> bool {
            let on = self.on;
            let access = if what.write {
                Access::Write
            } else {
                Access::Read
            };
            let done = |on: &On<'_>| {
                let leaf = walk(on, regime, what.va, what.user)
                    .and_then(|leaf| leaf.check(access, what.user, pan).map(|()| leaf));
                if let Ok(leaf) = leaf {
                    let (pa, by_hand) = (leaf.at(what.va), true);
                    Self::reach(
                        *on,
                        Use {
                            pa,
                            by_hand,
                            ..what
                        },
                    );
                }
                leaf.is_ok()
            };
            if on.step().broken == Broken::ByHand {
                done(&on)
            } else {
                self.shadow.by_hand(&on, done)
            }
        }

        /// The access itself, some time after its address was translated.
        fn reach(on: On<'_>, what: Use) {
            let mut w = on.step();
            if what.write {
                w.push(on.cpu, Pending::Data(what));
            } else {
                w.used(on.cpu, &what);
            }
        }

        fn fill(&mut self, va: u64, write: bool, user: bool, pan: bool) -> Result<Filled, Failed> {
            let (on, cpu) = (self.on, self.on.cpu);
            let access = if write { Access::Write } else { Access::Read };
            let regime = {
                let mut w = on.step();
                let regime = w.guest.spaces[self.space].regime;
                let answers = Vec::new();
                w.ask(
                    cpu,
                    Question {
                        regime,
                        va,
                        access,
                        user,
                        pan,
                        answers,
                    },
                );
                regime
            };
            let result = self.shadow.fill(&on, &regime, va, access, user, pan);
            let mut w = on.step();
            match result {
                Ok(Filled::Mapped) => w.answered(cpu, None),
                Ok(Filled::ByHand(leaf)) => w.answered(cpu, Some(&Ok(leaf))),
                Err(Failed::Arm(fault)) => {
                    w.guest.counts.faults += 1;
                    w.answered(cpu, Some(&Err(fault)));
                }
                Err(other) => w.fail(&format!("fill: {other:?}")),
            }
            result
        }

        fn store_all(&self, stores: &[Pending]) {
            // A run's entries are alike, so others need not get between any two of them.
            for some in stores.chunks(8) {
                let mut w = self.on.step();
                for store in some {
                    w.push(self.on.cpu, store.clone());
                }
            }
        }

        fn invalidate(&mut self, change: usize) {
            let ops = {
                let w = &mut *self.on.step();
                let ops = w.guest.invalidations(&mut w.random, change);
                w.note(|| format!("cpu {}: change {change}: {ops:x?}", self.on.cpu));
                ops
            };
            for op in ops {
                self.shadow.invalidate(&self.on, op);
            }
        }

        /// Changes ARM's tables a few times, each with its `TLBI`, and one `dsb` for all.
        fn change_tables(&mut self) {
            let many = match self.below(12) {
                0 => 12,
                1..=3 => 3,
                _ => 1,
            };
            let mut changes = Vec::new();
            for _ in 0..many {
                let plan = {
                    let w = &mut *self.on.step();
                    // Now and then what another vCPU has begun and not finished.
                    if let Some(other) = w.guest.unfinished_change(&mut w.random)
                        && w.random.one_in(2)
                    {
                        changes.push((other, true));
                        None
                    } else {
                        w.guest.plan(&mut w.random)
                    }
                };
                if let Some(plan) = plan {
                    self.store_all(&plan.stores);
                    changes.extend(plan.change.map(|change| (change, false)));
                    if let Some(change) = plan.change {
                        self.invalidate(change);
                    }
                } else if let Some((other, true)) = changes.last().copied() {
                    self.invalidate(other);
                }
                if self.below(8) == 0 {
                    self.access();
                }
                if self.below(4) == 0 {
                    let had = self.shadow.unfinished();
                    let done = self.shadow.finish_alone(&self.on);
                    self.on.step().guest.counts.alone += u64::from(had && done);
                }
            }
            if self.below(20) == 0 {
                for _ in 0..self.below(40) {
                    let op = {
                        let w = &mut *self.on.step();
                        w.guest.any_invalidation(&mut w.random)
                    };
                    self.shadow.invalidate(&self.on, op);
                }
            }
            self.finish(&changes);
        }

        /// The `dsb`, and what the ARM system does once it has returned. Of each change: whether another
        /// vCPU began it.
        fn finish(&mut self, changes: &[(usize, bool)]) {
            if self.below(2) != 0 || !self.shadow.finish_alone(&self.on) {
                self.shadow.finish(&self.on, 0);
            }
            assert!(!self.shadow.unfinished());
            for &(change, joined) in changes {
                let stores = {
                    let w = &mut *self.on.step();
                    let before = w.guest.counts.changes;
                    let stores = w.guest.finished(&mut w.random, change);
                    w.note(|| format!("cpu {}: change {change} is finished", self.on.cpu));
                    w.guest.counts.joined += u64::from(joined && w.guest.counts.changes != before);
                    stores
                };
                self.store_all(&stores);
            }
        }

        /// The monitor's other wait: until all others have let go of something that is not a table, such
        /// as code. Each of them may be waiting for this one in `finish` at the same time.
        fn wait_for_all(&mut self) {
            let (on, cpu) = (self.on, self.on.cpu);
            let before: Vec<u64> = {
                let mut w = on.step();
                w.cpus.iter_mut().for_each(|c| c.interrupt = true);
                w.cpus.iter().map(|c| c.quiet).collect()
            };
            for (other, before) in before.into_iter().enumerate().filter(|(n, _)| *n != cpu) {
                loop {
                    let mut w = on.step();
                    w.cpus[cpu].quiet += 1;
                    if w.cpus[other].away || w.cpus[other].quiet > before {
                        break;
                    }
                    let answers = w.broken != Broken::OtherWait;
                    drop(w);
                    if answers {
                        self.shadow.answer(&on);
                    }
                    on.pause();
                }
            }
        }

        /// Moves a page that this vCPU alone uses, and tells no other: as a kernel's window to a page for each
        /// CPU, or a program that has run on one. If the tables of that program are not in use, no ARM CPU
        /// walks them. So a kernel may do the `TLBI` before it writes them, and says nothing then.
        fn change_own(&mut self) {
            const FRAMES: u64 = 0x4_0000_0000;
            let (on, before) = (self.on, self.space);
            let (own, pages) = on.step().guest.own[on.cpu];
            let outside = on.step().guest.spaces[before].regime;
            let which = self.below(2);
            let (page, of_program) = (pages[which], which == 0);
            for _ in 0..=self.below(3) {
                let to = FRAMES + (on.cpu * 4 + self.below(4)) as u64 * 0x4000;
                let write = [Pending::Table(page.entry, page.at(to))];
                let (first, apart) = (of_program && self.below(2) == 0, self.below(2) == 0);
                if of_program {
                    self.enter_own(&own);
                    if self.own[which] != 0 && self.below(2) == 0 {
                        self.reach_own(&own.regime, page.va, self.own[which]);
                    }
                    if first || apart {
                        self.enter(before);
                    }
                }
                if !first {
                    self.store_all(&write);
                }
                let range = |asid| {
                    let (va, len) = (page.va, 0x4000);
                    Op::Range { asid, va, len }
                };
                let op = match self.below(4) {
                    0 => Op::All,
                    1 if of_program => Op::Space(own.key.asid),
                    2 => range(None),
                    _ => range(Some(own.key.asid)),
                };
                let inside = of_program && !first && !apart;
                let regime = if inside { &own.regime } else { &outside };
                self.shadow.invalidate_here(&on, regime, op);
                if first {
                    self.store_all(&write);
                }
                self.own[which] = to;
                if of_program {
                    self.enter_own(&own);
                    self.reach_own(&own.regime, page.va, to);
                    self.enter(before);
                } else {
                    self.reach_own(&outside, page.va, to);
                }
            }
        }

        fn enter_own(&mut self, own: &Space) {
            let done = self.shadow.enter(&self.on, &own.regime, own.key);
            assert_eq!(done, Ok(()));
        }

        /// A load that has to reach the page at `pa`.
        fn reach_own(&mut self, regime: &Regime, va: u64, pa: u64) {
            for _ in 0..300 {
                self.boundary();
                let on = self.on;
                let found = on.step().translate(on.cpu, va, false, false, false);
                if let Some(found) = found {
                    if found.wrapping_sub(MEMORY_MOVED) != pa {
                        on.step()
                            .fail("a CPU's own page is where it was before its TLBI");
                    }
                    return;
                }
                let filled = self
                    .shadow
                    .fill(&on, regime, va, Access::Read, false, false);
                assert_eq!(filled, Ok(Filled::Mapped));
            }
            self.on.step().fail("a load never gets done");
        }

        fn act(&mut self) {
            self.boundary();
            match self.below(40) {
                0..=2 => {
                    let spaces = self.on.step().guest.spaces.len();
                    self.enter(self.below(spaces));
                }
                3..=14 => self.change_tables(),
                15 => {
                    self.shadow.sleep(&self.on);
                    self.on.step().cpus[self.on.cpu].away = true;
                    for _ in 0..self.below(30) {
                        self.on.pause();
                    }
                    self.on.step().cpus[self.on.cpu].away = false;
                    self.shadow.wake(&self.on);
                }
                16 if self.below(4) == 0 => self.shadow.drop_all(&self.on),
                17 => {
                    let op = {
                        let w = &mut *self.on.step();
                        w.guest.any_invalidation(&mut w.random)
                    };
                    let regime = self.on.step().guest.spaces[self.space].regime;
                    self.shadow.invalidate_here(&self.on, &regime, op);
                }
                20 => self.wait_for_all(),
                21 => self.change_own(),
                // The page that the ARM kernel has just been asked for, before the program is back.
                18 | 19 => {
                    let va = {
                        let w = &mut *self.on.step();
                        w.guest.any_address(&mut w.random)
                    };
                    let _ = self.fill(va, false, true, false);
                }
                _ => self.access(),
            }
        }
    }

    /// One run. What went wrong, or how much happened.
    fn run(seed: u64, broken: Broken, trace: bool) -> Result<(Counts, u64), String> {
        let mut random = Random(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let shape = Shape {
            cpus: 2 + random.below(3),
            frames: random.pick(&[16, 17, 20, 30, 100]),
            sets: 2 + random.below(3),
            log: random.pick(&[4, 16, 64]),
        };
        let rates = Rates {
            switch: random.pick(&[2, 6, 20, 60]),
            drain: random.pick(&[1, 3, 10, 40]),
            speculate: random.pick(&[2, 5, 20]),
            stall: random.pick(&[3000, 20_000, 1_000_000]),
            hold: random.pick(&[2, 10, 50]),
            interrupt: random.pick(&[1, 3]),
            as_user: random.pick(&[1, 5, 40]),
        };
        let spaces = 2 + random.below(3);
        let guest = Guest::new(&mut random, spaces, shape.cpus);
        let (tables, tags) = (guest.first_tables(), random.one_in(2));
        let machine = Machine::new(random, rates, broken, tags, shape, guest);
        machine.world().tables = tables;
        if trace {
            machine.world().trace = Some(std::collections::VecDeque::new());
        }
        let end = machine.run(|on| {
            let mut v = Vcpu::new(on, shape);
            for _ in 0..40 {
                v.act();
            }
            // A program that only runs on: nothing but a request makes it look into the log.
            on.step().through += 1;
            while on.step().through < shape.cpus {
                v.boundary();
                on.pause();
            }
            v.shadow.sleep(&on);
            on.step().cpus[on.cpu].away = true;
        });
        let w = machine.world();
        if end.is_err() && trace {
            println!("{shape:?} {rates:?} tags {tags} spaces {spaces}");
            for line in w.trace.iter().flatten() {
                println!("{line}");
            }
        }
        end.map(|()| (w.guest.counts, w.steps))
    }

    fn setting(name: &str, otherwise: u64) -> u64 {
        let text = std::env::var(name).ok();
        text.map_or(otherwise, |text| text.parse().unwrap())
    }

    /// Failed runs by what went wrong: how many, and the first seed.
    type Failures = BTreeMap<String, (u64, u64)>;

    /// Runs `count` seeds on all cores, or until one fails unless `all` are to run.
    fn search(from: u64, count: u64, broken: Broken, all: bool) -> (Failures, Counts, u64) {
        let next = AtomicU64::new(from);
        let result = Mutex::new((Failures::new(), Counts::default(), 0));
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    loop {
                        let seed = next.fetch_add(1, Relaxed);
                        if seed >= from + count {
                            return;
                        }
                        let end = run(seed, broken, false);
                        let mut result = result.lock().unwrap();
                        match end {
                            Ok((counts, steps)) => {
                                result.1.add(&counts);
                                result.2 += steps;
                            }
                            Err(why) => {
                                let kind = why.split(':').next().unwrap().to_owned();
                                let (many, first) = result.0.entry(kind).or_insert((0, seed));
                                *many += 1;
                                *first = seed.min(*first);
                                if !all {
                                    next.store(u64::MAX / 2, Relaxed);
                                }
                            }
                        }
                    }
                });
            }
        });
        result.into_inner().unwrap()
    }

    #[test]
    fn no_access_goes_where_a_finished_dsb_forbids() {
        let (from, count) = (setting("RACE_FROM", 0), setting("RACE_SEEDS", 1000));
        let (failures, counts, steps) =
            search(from, count, Broken::Nothing, setting("RACE_ALL", 0) != 0);
        println!("{count} runs, {steps} steps, {counts:?}");
        if setting("RACE_TRACE", 0) != 0 {
            for (_, seed) in failures.values() {
                let _ = run(*seed, Broken::Nothing, true);
            }
        }
        assert!(
            failures.is_empty(),
            "how many, and the first: {failures:#?}"
        );
    }

    /// The run above is worth something only if it notices when what it stands on gives way.
    #[test]
    fn a_machine_that_breaks_its_word_is_noticed() {
        for broken in [
            Broken::Fence,
            Broken::Forget,
            Broken::ForgetSpace,
            Broken::ForgetAll,
            Broken::Keep,
            Broken::Request,
            Broken::ByHand,
            Broken::OtherWait,
            Broken::StoreOrder,
            Broken::LowEnd,
            Broken::Held,
        ] {
            let (failures, ..) = search(0, 20_000, broken, false);
            println!("{broken:?}: {failures:?}");
            assert!(!failures.is_empty(), "{broken:?} went unnoticed");
        }
    }
}
