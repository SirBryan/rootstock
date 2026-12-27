//! One vCPU unmaps a page, from its `TLBI` to the end of its `dsb`, between any two steps of what
//! another does with its tables. It must either have to wait for that one, or be right that the page
//! is out of use: no older store to it is still under way, and nothing leads to it afterwards.
//!
//! The random runs meet most of these moments and not all: some are two steps wide.
use crate::arm::{MEMORY_MOVED, Space};
use crate::steps::{FAR, KERNEL, MEMORY, NEAR, NOT_GLOBAL, OPEN, PAGE, PRIVATE, machine_of};
use crate::x86::{Machine, On, Pending, RESERVED};
use mmu::{Access, Filled, Hardware, Op, Shadow, Tables, walk};
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

/// A CPU on which something happens before every step; `true`: the step is a turn of waiting.
struct Watched<'a> {
    on: On<'a>,
    before: &'a dyn Fn(bool),
}

impl Watched<'_> {
    fn step(&self) -> &On<'_> {
        (self.before)(false);
        &self.on
    }
}

impl Tables for Watched<'_> {
    fn read(&self, at: u64) -> Option<u64> {
        self.step().read(at)
    }
}

impl Hardware for Watched<'_> {
    fn load(&self, word: usize) -> u64 {
        self.step().load(word)
    }
    fn store(&self, word: usize, value: u64) {
        self.step().store(word, value);
    }
    fn clear(&self, word: usize, words: usize) {
        self.step().clear(word, words);
    }
    fn copy(&self, from: usize, to: usize, words: usize) {
        self.step().copy(from, to, words);
    }
    fn add(&self, word: usize, value: u64) -> u64 {
        self.step().add(word, value)
    }
    fn fence(&self) {
        self.step().fence();
    }
    fn frame(&self, word: usize) -> u64 {
        self.on.frame(word)
    }
    fn forget(&self, va: u64) {
        self.step().forget(va);
    }
    fn forget_space(&self) {
        self.step().forget_space();
    }
    fn forget_all(&self) {
        self.step().forget_all();
    }
    fn use_tables(&self, root: u64, tag: u16, keep: bool) {
        self.step().use_tables(root, tag, keep);
    }
    fn request(&self, cpus: u64) {
        self.step().request(cpus);
    }
    fn pause(&self) {
        (self.before)(true);
    }
    fn guest_physical(&self, pa: u64) -> u64 {
        self.on.guest_physical(pa)
    }
    fn is_memory(&self, pa: u64) -> bool {
        self.on.is_memory(pa)
    }
}

/// The vCPU that is watched.
struct Vcpu<'a> {
    h: Watched<'a>,
    shadow: Shadow,
    /// The page has been unmapped and the `dsb` was over without a wait.
    gone: &'a Cell<bool>,
    /// The CPU looks nothing up by itself.
    rests: &'a Cell<bool>,
}

impl Vcpu<'_> {
    fn enter(&mut self, space: usize) {
        let Space { key, regime } = self.h.on.machine.world().guest.spaces[space];
        assert_eq!(self.shadow.enter(&self.h, &regime, key), Ok(()));
    }

    fn fill(&mut self, space: usize, va: u64) -> bool {
        let regime = self.h.on.machine.world().guest.spaces[space].regime;
        let filled = self
            .shadow
            .fill(&self.h, &regime, va, Access::Read, false, false);
        filled == Ok(Filled::Mapped)
    }

    fn reach(&self, va: u64) -> Option<u64> {
        let pa = self
            .h
            .on
            .machine
            .world()
            .translate(self.h.on.cpu, va, false, false, true);
        pa.map(|pa| pa - MEMORY_MOVED)
    }
}

/// The other had to wait.
struct Waits;

/// Something that the ARM system never reads, for a store that is seen to go by.
const MARK: u64 = 8;

/// Does `before`, then `during` again and again, with the page at `va` of `space` unmapped by another
/// vCPU before another step each time. How often that had no need to wait, and how often it had.
fn at_every_point(
    (space, va): (usize, u64),
    frames: usize,
    before: impl Fn(&mut Vcpu<'_>),
    during: impl Fn(&mut Vcpu<'_>),
) -> (usize, usize) {
    let (mut free, mut waited) = (0, 0);
    // Whether TLB entries have tags, whether walks see waiting stores, and how many of those are out
    // when the other one looks.
    let ways = (0..12).map(|n| (n & 1 != 0, n & 2 != 0, [0, 1, usize::MAX][n / 4]));
    for (tags, forwards, out) in ways {
        for point in 0.. {
            let (machine, shape) = machine_of(1, tags, frames, 2);
            machine.world().forwards = forwards;
            let entry = machine.world().guest.entry_of(space, va);
            let global = if va == KERNEL { 0 } else { NOT_GLOBAL };
            let mapped = MEMORY | OPEN | global;
            machine.world().tables.insert(entry, mapped);
            let on = |cpu| On {
                machine: &machine,
                cpu,
            };
            let unmaps = Watched {
                on: on(0),
                before: &|waits| {
                    if waits {
                        resume_unwind(Box::new(Waits));
                    }
                },
            };
            let other = RefCell::new(Shadow::new(&unmaps, shape, 0, Some(RESERVED)));
            let (left, gone, fired) = (Cell::new(None), Cell::new(false), Cell::new(false));
            let rests = Cell::new(false);
            let watch = |_| {
                if !rests.get() {
                    machine.world().load_translation(1, va);
                }
                match left.get() {
                    Some(0) => left.set(None),
                    Some(n) => return left.set(Some(n - 1)),
                    None => return,
                }
                fired.set(true);
                machine.world().drain(1, out);
                machine.world().tables.insert(entry, 0);
                let mut other = other.borrow_mut();
                let asid = (va != KERNEL).then_some(machine.world().guest.spaces[space].key.asid);
                let done = catch_unwind(AssertUnwindSafe(|| {
                    let op = Op::Range {
                        asid,
                        va,
                        len: PAGE,
                    };
                    other.invalidate(&unmaps, op);
                    other.finish(&unmaps, 0);
                }));
                gone.set(done.is_ok());
                if done.is_ok() {
                    let w = machine.world();
                    let mut waiting = w.cpus[1].buffer.iter();
                    let old = waiting.any(|p| matches!(p, Pending::Table(MARK, _)));
                    assert!(!old, "an older store is still under way at step {point}");
                }
            };
            let h = Watched {
                on: on(1),
                before: &watch,
            };
            let mut v = Vcpu {
                shadow: Shadow::new(&h, shape, 1, Some(RESERVED)),
                h,
                gone: &gone,
                rests: &rests,
            };
            before(&mut v);
            left.set(Some(point));
            during(&mut v);
            left.set(None);
            if !fired.get() {
                break;
            }
            if gone.get() {
                free += 1;
                let reached = v.reach(va);
                let how = format!("step {point}, tags {tags}, forwards {forwards}, {out} out");
                assert_eq!(reached, None, "an unmapped page is in reach: {how}");
            } else {
                waited += 1;
            }
        }
    }
    (free, waited)
}

/// Uses the page at `va` of a space in which `v` is, with a store that takes its time.
fn hold(v: &mut Vcpu<'_>, space: usize, va: u64) {
    assert!(v.fill(space, va));
    assert_eq!(v.reach(va), Some(MEMORY));
    let on = v.h.on;
    on.machine.world().push(on.cpu, Pending::Table(MARK, 1));
}

fn map(machine: &Machine, space: usize, va: u64, value: u64) {
    let mut w = machine.world();
    let entry = w.guest.entry_of(space, va);
    w.tables.insert(entry, value);
}

#[test]
fn while_the_space_that_has_it_is_entered() {
    let counts = at_every_point(
        (0, NEAR),
        24,
        |v| {
            v.enter(0);
            hold(v, 0, NEAR);
            v.enter(1);
        },
        |v| v.enter(0),
    );
    assert!(counts.0 > 0 && counts.1 > 0, "{counts:?}");
}

#[test]
fn while_the_space_that_has_it_is_left() {
    for va in [NEAR, KERNEL, PRIVATE + 3 * PAGE] {
        let counts = at_every_point(
            (0, va),
            24,
            |v| {
                v.enter(0);
                hold(v, 0, va);
            },
            |v| v.enter(1),
        );
        assert!(counts.0 + counts.1 > 0, "{va:#x}: {counts:?}");
    }
}

#[test]
fn while_it_is_filled() {
    for va in [NEAR, FAR, KERNEL, PRIVATE + 3 * PAGE] {
        let counts = at_every_point(
            (0, va),
            24,
            |v| v.enter(0),
            |v| {
                v.fill(0, va);
            },
        );
        assert!(counts.0 > 0 && counts.1 > 0, "{va:#x}: {counts:?}");
    }
}

#[test]
fn while_the_table_that_has_it_is_looked_at_again() {
    let counts = at_every_point(
        (0, KERNEL),
        24,
        |v| {
            v.enter(0);
            hold(v, 0, KERNEL);
            map(v.h.on.machine, 0, KERNEL + PAGE, (MEMORY + PAGE) | OPEN);
            let regime = v.h.on.machine.world().guest.spaces[0].regime;
            // The second time the CPU has not gone by it since the first.
            v.rests.set(true);
            for _ in 0..2 {
                v.shadow.invalidate_here(&v.h, &regime, Op::All);
            }
            v.rests.set(false);
            assert_eq!(v.reach(KERNEL), None);
        },
        |v| {
            v.fill(0, KERNEL + PAGE);
        },
    );
    assert!(counts.0 > 0 && counts.1 > 0, "{counts:?}");
}

#[test]
fn while_another_page_needs_its_room() {
    let counts = at_every_point(
        (0, NEAR),
        16,
        |v| {
            v.enter(0);
            for n in 0..11 {
                map(v.h.on.machine, 0, NEAR + (n + 1) * (2 << 20), MEMORY | OPEN);
                assert!(v.fill(0, NEAR + (n + 1) * (2 << 20)));
            }
            hold(v, 0, NEAR);
            map(v.h.on.machine, 0, FAR, MEMORY | OPEN);
        },
        |v| {
            v.fill(0, FAR);
        },
    );
    assert!(counts.0 > 0 && counts.1 > 0, "{counts:?}");
}

#[test]
fn while_one_that_has_it_wakes() {
    let counts = at_every_point(
        (0, NEAR),
        24,
        |v| {
            v.enter(0);
            hold(v, 0, NEAR);
            v.shadow.sleep(&v.h);
        },
        |v| v.shadow.wake(&v.h),
    );
    assert!(counts.0 > 0 && counts.1 > 0, "{counts:?}");
}

#[test]
fn while_it_is_read_by_hand() {
    let counts = at_every_point(
        (0, NEAR),
        24,
        |v| v.enter(0),
        |v| {
            let regime = v.h.on.machine.world().guest.spaces[0].regime;
            let gone = v.gone;
            v.shadow.by_hand(&v.h, |h| {
                let was_gone = gone.get();
                let found = walk(h, &regime, NEAR, false).is_ok();
                // The access itself, and a moment before it.
                h.is_memory(0);
                (h.before)(false);
                assert!(
                    !found || was_gone == gone.get(),
                    "a page went under an access"
                );
            });
        },
    );
    assert!(counts.0 > 0 && counts.1 > 0, "{counts:?}");
}

#[test]
fn nobody_waits_for_a_vcpu_that_sleeps() {
    let (free, waited) = at_every_point(
        (0, NEAR),
        24,
        |v| {
            v.enter(0);
            hold(v, 0, NEAR);
            v.shadow.sleep(&v.h);
            v.h.fence();
        },
        |v| {
            v.h.fence();
            v.shadow.wake(&v.h);
        },
    );
    // The first step of each of the twelve ways is before anything of `wake`.
    assert!(free >= 12 && waited > 0, "{free} {waited}");
}

#[test]
fn an_entry_of_the_log_is_not_read_while_it_is_written_over() {
    // The vCPU stops at some step of working through the log, for as long as another takes to go
    // round it once and to be stopped itself, at some step of writing over the entry in question.
    let mut finished = 0;
    for point in 0..12 {
        for writes in 0..10 {
            let (machine, shape) = machine_of(1, false, 24, 2);
            let on = |cpu| On {
                machine: &machine,
                cpu,
            };
            map(&machine, 0, NEAR, MEMORY | OPEN | NOT_GLOBAL);
            let (left_to_write, left) = (Cell::new(None), Cell::new(None));
            let writer = Watched {
                on: on(0),
                before: &|waits| match left_to_write.get() {
                    _ if waits => resume_unwind(Box::new(Waits)),
                    Some(0) => resume_unwind(Box::new(Waits)),
                    Some(n) => left_to_write.set(Some(n - 1)),
                    None => {}
                },
            };
            let other = RefCell::new(Shadow::new(&writer, shape, 0, Some(RESERVED)));
            let far = Op::Range {
                asid: Some(1),
                va: FAR,
                len: PAGE,
            };
            let watch = |waits| {
                if waits {
                    resume_unwind(Box::new(Waits));
                }
                match left.get() {
                    Some(0) => left.set(None),
                    Some(n) => return left.set(Some(n - 1)),
                    None => return,
                }
                let mut other = other.borrow_mut();
                for _ in 1..shape.log {
                    other.invalidate(&writer, far);
                }
                left_to_write.set(Some(writes));
                let _ = catch_unwind(AssertUnwindSafe(|| other.invalidate(&writer, far)));
                left_to_write.set(None);
                machine.world().drain(0, usize::MAX);
            };
            let h = Watched {
                on: on(1),
                before: &watch,
            };
            let gone = Cell::new(false);
            let mut v = Vcpu {
                shadow: Shadow::new(&h, shape, 1, Some(RESERVED)),
                h,
                gone: &gone,
                rests: &Cell::new(false),
            };
            v.enter(0);
            hold(&mut v, 0, NEAR);
            map(&machine, 0, NEAR, 0);
            let near = Op::Range {
                asid: Some(1),
                va: NEAR,
                len: PAGE,
            };
            other.borrow_mut().invalidate(&writer, near);
            machine.world().drain(0, usize::MAX);
            left.set(Some(point));
            // It may wait for the writer, but not take what is there for the entry it looks for.
            let answered = catch_unwind(AssertUnwindSafe(|| v.shadow.answer(&v.h)));
            left.set(None);
            if answered.is_ok() {
                finished += 1;
                assert_eq!(
                    v.reach(NEAR),
                    None,
                    "step {point}, {writes} of the writer's"
                );
            }
        }
    }
    assert!(finished > 0);
}
