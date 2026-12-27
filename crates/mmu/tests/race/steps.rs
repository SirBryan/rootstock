//! `shadow` step by step on one CPU: what is seldom enough, or exact enough, to be spelled out.
use crate::arm::{
    COMMON, Guest, MEMORY_ENDS, MEMORY_MOVED, PAGES_OF_TABLES, SPARE_TABLE, Space, TABLES_AT,
    WINDOWS, is_plain,
};
use crate::x86::{Broken, Machine, On, RESERVED, Random, Rates};
use mmu::{Access, Failed, Fault, Filled, Key, Op, Reason, Regime, Registers, Shadow, Shape};

pub(crate) const PAGE: u64 = 0x4000;
pub(crate) const NEAR: u64 = 1 << 25;
pub(crate) const FAR: u64 = 1000 << 36 | 5 << 25;
pub(crate) const KERNEL: u64 = !0 << 47 | 10 << 36 | 1 << 25;
pub(crate) const PRIVATE: u64 = !0 << 47 | 1500 << 36 | 2 << 25;
pub(crate) const MEMORY: u64 = 0x1_0000_0000;
/// A page, or with its last digit 1 a block, that everyone may read and write; in one address space.
pub(crate) const OPEN: u64 = 0x443;
pub(crate) const NOT_GLOBAL: u64 = 1 << 11;

/// Nothing happens by itself, and the TLB forgets nothing that it isn't told to.
fn machine(tags: bool, frames: usize) -> (Machine, Shape) {
    machine_of(1, tags, frames, 1)
}

pub(crate) fn machine_of(seed: u64, tags: bool, frames: usize, cpus: usize) -> (Machine, Shape) {
    let shape = Shape {
        cpus,
        frames,
        sets: 3,
        log: 8,
        pages: PAGES_OF_TABLES,
        settled: 2,
    };
    let never = usize::MAX;
    let rates = Rates {
        switch: never,
        drain: never,
        speculate: never,
        stall: never,
        hold: never,
        interrupt: 1,
        as_user: 1,
        all: 0,
    };
    let mut random = Random(seed);
    let guest = Guest::new(&mut random, 4, cpus);
    let tables = guest.first_tables();
    let machine = Machine::new(random, rates, Broken::Nothing, tags, shape, guest);
    machine.world().tables = tables;
    (machine, shape)
}

struct One<'a> {
    on: On<'a>,
    shadow: Shadow,
    space: usize,
}

impl<'a> One<'a> {
    fn new(machine: &'a Machine, shape: Shape) -> One<'a> {
        let on = On { machine, cpu: 0 };
        let shadow = Shadow::new(&on, shape, 0, Some(RESERVED));
        let mut one = One {
            on,
            shadow,
            space: 0,
        };
        one.enter(0);
        one
    }

    fn enter(&mut self, space: usize) {
        let Space { key, regime } = self.on.machine.world().guest.spaces[space];
        assert_eq!(self.shadow.enter(&self.on, &regime, key), Ok(()));
        self.space = space;
    }

    /// Writes ARM's entry for the page at `va`.
    fn set(&self, va: u64, value: u64) {
        let mut w = self.on.machine.world();
        let at = w.guest.entry_of(self.space, va);
        w.tables.insert(at, value);
    }

    fn fill(&mut self, va: u64) -> Result<Filled, Failed> {
        let regime = self.on.machine.world().guest.spaces[self.space].regime;
        self.shadow
            .fill(&self.on, &regime, va, Access::Read, false, false)
    }

    fn touch(&mut self, va: u64) {
        assert_eq!(self.fill(va), Ok(Filled::Mapped), "{va:#x}");
        assert!(self.reach(va).is_some(), "{va:#x}");
    }

    fn touch_kernel(&mut self) {
        self.set(KERNEL, (MEMORY + 40 * PAGE) | OPEN);
        self.touch(KERNEL);
    }

    /// The ARM physical address that a load by the kernel reaches, without asking the monitor.
    fn reach(&self, va: u64) -> Option<u64> {
        let pa = self.on.machine.world().translate(0, va, false, false, true);
        pa.map(|pa| pa - MEMORY_MOVED)
    }

    /// The kernel writes ARM's entry for the page at `va` through a window, or by hand. How often that faulted.
    fn write(&mut self, window: Option<u64>, va: u64, value: u64) -> usize {
        let at = self.on.machine.world().guest.entry_of(self.space, va);
        self.write_at(window, at, value)
    }

    /// The same for the entry at `at`, of any level.
    fn write_at(&mut self, window: Option<u64>, at: u64, value: u64) -> usize {
        let Some(window) = window else {
            let shadow = &mut self.shadow;
            shadow.by_hand_with(&self.on, |shadow, h| shadow.writes(h, at));
            self.on.machine.world().tables.insert(at, value);
            return 0;
        };
        let to = window + (at - TABLES_AT);
        for faults in 0..3 {
            let mut w = self.on.machine.world();
            if w.translate(0, to, true, false, true).is_some() {
                w.tables.insert(at, value);
                return faults;
            }
            drop(w);
            let regime = self.on.machine.world().guest.spaces[self.space].regime;
            let filled = self
                .shadow
                .fill(&self.on, &regime, to, Access::Write, false, false);
            assert_eq!(filled, Ok(Filled::Mapped));
        }
        panic!("the store faults again and again")
    }

    /// `TLBI`s of all until nobody can write the tables in use unseen. How many of ARM's words the last one read.
    fn settle(&mut self) -> u64 {
        (0..8).map(|_| self.look()).last().unwrap()
    }

    /// One, and how many of ARM's words it read.
    fn look(&mut self) -> u64 {
        let before = self.on.machine.world().reads;
        self.invalidate_here(Op::All);
        self.on.machine.world().reads - before
    }

    /// `TLBI` for this CPU alone.
    fn invalidate_here(&mut self, op: Op) {
        let regime = self.on.machine.world().guest.spaces[self.space].regime;
        self.shadow.invalidate_here(&self.on, &regime, op);
    }

    /// `TLBI` and `dsb`.
    fn invalidate(&mut self, asid: Option<u16>, va: u64, len: u64) {
        self.shadow
            .invalidate(&self.on, Op::Range { asid, va, len });
        self.shadow.finish(&self.on, 0);
    }
}

#[test]
fn a_page_of_a_set_that_was_evicted_is_gone_when_the_set_is_made_again() {
    for tags in [false, true] {
        let (machine, shape) = machine(tags, 16);
        let mut one = One::new(&machine, shape);
        one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
        one.touch(NEAR);
        // Two others fill the frames: a set needs its root and three more for each of these.
        for space in [1, 3] {
            one.enter(space);
            for va in [NEAR, FAR] {
                one.set(va, (MEMORY + PAGE) | OPEN | NOT_GLOBAL);
                one.touch(va);
            }
        }
        one.space = 0;
        one.set(NEAR, 0);
        one.invalidate(Some(1), NEAR, PAGE);
        one.enter(0);
        assert_eq!(one.reach(NEAR), None);
        one.set(NEAR, (MEMORY + 2 * PAGE) | OPEN | NOT_GLOBAL);
        one.touch(NEAR);
        assert_eq!(one.reach(NEAR + 5), Some(MEMORY + 2 * PAGE + 5));
    }
}

#[test]
fn a_set_that_missed_more_than_the_log_holds_starts_empty() {
    let (machine, shape) = machine(true, 40);
    for missed in [shape.log - 1, shape.log, 5 * shape.log] {
        let mut one = One::new(&machine, shape);
        one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
        one.touch(NEAR);
        one.enter(1);
        one.space = 0;
        one.set(NEAR, 0);
        one.invalidate(Some(1), NEAR, PAGE);
        for _ in 0..missed {
            one.invalidate(Some(3), FAR, PAGE);
        }
        one.enter(0);
        assert_eq!(one.reach(NEAR), None, "after {missed}");
        one.shadow.drop_all(&one.on);
    }
}

#[test]
fn a_private_page_of_the_high_half_is_forgotten_under_every_tag() {
    // The first and the third space have the same number, so they share it.
    let (machine, shape) = machine(true, 40);
    let mut one = One::new(&machine, shape);
    one.set(PRIVATE + 3 * PAGE, MEMORY | OPEN | NOT_GLOBAL);
    one.touch(PRIVATE + 3 * PAGE);
    one.enter(2);
    assert_eq!(one.reach(PRIVATE + 3 * PAGE), Some(MEMORY));
    one.set(PRIVATE + 3 * PAGE, 0);
    one.invalidate(Some(1), PRIVATE + 3 * PAGE, PAGE);
    assert_eq!(one.reach(PRIVATE + 3 * PAGE), None);
    one.enter(0);
    assert_eq!(one.reach(PRIVATE + 3 * PAGE), None);
}

#[test]
fn a_private_page_of_the_high_half_stays_private_when_frames_run_out() {
    for before in 0..12 {
        let (machine, shape) = machine(false, 16);
        let mut one = One::new(&machine, shape);
        // Each takes a table of its own in the high half, until none is left at some point.
        let own_tables = (0..before).map(|n| KERNEL + (n << 30));
        for va in own_tables {
            let mut w = machine.world();
            let at = w.guest.entry_of(0, KERNEL);
            let up = (at & !(PAGE - 1)) | 3;
            let kernel = w.guest.table_above(0, KERNEL);
            w.tables.insert(kernel + (va >> 25 & 0x7ff) * 8, up);
            w.tables.insert(at, MEMORY | OPEN);
            drop(w);
            one.touch(va);
        }
        one.set(PRIVATE + 3 * PAGE, (MEMORY + PAGE) | OPEN | NOT_GLOBAL);
        one.touch(PRIVATE + 3 * PAGE);
        one.enter(1);
        assert_eq!(one.reach(PRIVATE + 3 * PAGE), None, "after {before} others");
    }
}

#[test]
fn a_range_ends_where_its_half_does() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
    one.set(KERNEL, (MEMORY + PAGE) | OPEN);
    let mapped = |one: &One<'_>| [one.reach(NEAR).is_some(), one.reach(KERNEL).is_some()];
    // From, how much, and whether the low and the high page are still there.
    for (va, len, left) in [
        (0, u64::MAX, [false, true]),
        (NEAR, 1 << 60, [false, true]),
        (!0 << 47, u64::MAX, [true, false]),
        (KERNEL, 1 << 47, [true, false]),
        (0xff80 << 48, u64::MAX, [true, false]),
        // The same bits as the two pages have where the tables look at them, and yet others.
        (1 << 50 | NEAR, PAGE, [true, true]),
        (KERNEL & !(1 << 50), PAGE, [true, true]),
        (NEAR, 0, [true, true]),
    ] {
        one.touch(NEAR);
        one.touch(KERNEL);
        one.invalidate(None, va, len);
        assert_eq!(mapped(&one), left, "{len:#x} at {va:#x}");
    }
}

#[test]
fn what_is_left_of_a_block_goes_with_any_address_of_it() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    let block = 0x3_0000_0000;
    let (link, table) = {
        let w = machine.world();
        let link = w.guest.table_above(0, NEAR) + (NEAR >> 25) * 8;
        (link, w.tables[&link])
    };
    machine
        .world()
        .tables
        .insert(link, block | 0x441 | NOT_GLOBAL);
    one.touch(NEAR);
    assert_eq!(one.reach(NEAR + 0x123_4567), Some(block + 0x123_4567));
    // Pages in its place at once, one of 16 KiB and one of 2 MiB, and the CPU meets one of them
    // before the `TLBI`.
    machine.world().tables.insert(link, table);
    one.set(NEAR + PAGE, MEMORY | OPEN | NOT_GLOBAL);
    let run = 0x2_0000_0000;
    for n in 0..128 {
        let value = (run + n * PAGE) | OPEN | NOT_GLOBAL | 1 << 52;
        one.set(NEAR + (128 + n) * PAGE, value);
    }
    for met in [NEAR + PAGE, NEAR + 128 * PAGE] {
        one.touch(met);
        one.invalidate(Some(1), met, PAGE);
        assert_eq!(one.reach(NEAR + 0x123_4567), None);
        machine
            .world()
            .tables
            .insert(link, block | 0x441 | NOT_GLOBAL);
        one.touch(NEAR);
        machine.world().tables.insert(link, table);
    }
}

#[test]
fn the_monitors_own_place_is_not_the_arm_systems_to_map() {
    let (machine, shape) = machine(false, 16);
    let mut one = One::new(&machine, shape);
    let top = {
        let w = machine.world();
        w.guest.spaces[0].regime.high.unwrap().table
    };
    let va = 0xffff_0000_0000_0000 | (RESERVED.0 as u64) << 39;
    let block_table = machine.world().guest.table_above(0, KERNEL);
    let mut w = machine.world();
    w.tables
        .insert(top + (va >> 36 & 0x7ff) * 8, block_table | 3);
    w.tables.insert(block_table, 0x3_0000_0000 | 0x441);
    drop(w);
    assert_eq!(one.fill(va), Err(Failed::Reserved));
}

#[test]
fn what_lies_beyond_the_low_half_of_x86_is_done_by_hand() {
    let (machine, shape) = machine(false, 16);
    let mut one = One::new(&machine, shape);
    // The same address but for bit 47; and one where the high half has the monitor, which is its
    // place in no other half.
    let beyond = 1 << 47 | NEAR;
    let reserved = (RESERVED.0 as u64) << 39 | NEAR;
    one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
    // Addresses of 48 bits: two entries of one more level, of which both lead to the same table.
    let mut regime = machine.world().guest.spaces[0].regime;
    let low = regime.low.as_mut().unwrap();
    let top = SPARE_TABLE;
    {
        let mut w = machine.world();
        let near = w.guest.table_above(0, NEAR) | 3;
        let index = reserved >> 36 & 0x7ff;
        w.tables.insert(low.table + index * 8, near);
        w.tables.insert(top, low.table | 3);
        w.tables.insert(top + 8, low.table | 3);
    }
    (low.bits, low.first, low.table) = (48, 0, top);
    let mut fill = |va| {
        one.shadow
            .fill(&one.on, &regime, va, Access::Read, false, false)
    };
    for va in [beyond, reserved] {
        let filled = fill(va);
        assert!(
            matches!(filled, Ok(Filled::ByHand(leaf)) if leaf.pa == MEMORY),
            "{va:#x}: {filled:x?}"
        );
    }
    let unmapped = Fault {
        reason: Reason::Translation,
        level: 3,
    };
    assert_eq!(fill(1 << 47 | FAR), Err(Failed::Arm(unmapped)));
    assert_eq!(one.reach(NEAR), None);
    let filled = one
        .shadow
        .fill(&one.on, &regime, NEAR, Access::Read, false, false);
    assert_eq!(filled, Ok(Filled::Mapped));
    assert_eq!(one.reach(NEAR), Some(MEMORY));
}

#[test]
fn a_closed_space_gets_no_page_of_the_kernels_own_by_what_another_has() {
    const OWN: u64 = OPEN & !0x40 | 1 << 7 | NOT_GLOBAL;
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    let [own, open] = [COMMON, COMMON + PAGE];
    one.set(own, MEMORY | OWN);
    one.set(open, (MEMORY + PAGE) | OPEN | 1 << 7 | NOT_GLOBAL);
    one.touch(own);
    one.enter(1);
    one.shadow.close(&one.on);
    one.touch(open);
    assert_eq!(one.shadow.low_end(), 1 << 47);
    assert_eq!(one.reach(own), None);
}

#[test]
fn a_low_page_of_the_kernels_own_is_mapped_until_units_do_ldtr() {
    /// EL0 has no access to it.
    const OWN: u64 = OPEN & !0x40;
    let (machine, shape) = machine(true, 40);
    let mut one = One::new(&machine, shape);
    let [own, open] = [NEAR, NEAR + PAGE];
    for space in [0, 1] {
        one.enter(space);
        one.set(own, MEMORY | OWN | NOT_GLOBAL);
        one.set(open, (MEMORY + PAGE) | OPEN | NOT_GLOBAL);
        assert_eq!(one.shadow.low_end(), 0);
        for va in [own, open] {
            one.touch(va);
        }
    }
    // Whether a program reaches it, and the kernel with PAN.
    let others = |va| {
        [(true, false), (false, false)].map(|(user, ac)| {
            let mut w = machine.world();
            w.translate(0, va, false, user, ac).is_some()
        })
    };
    assert_eq!((others(own), others(open)), ([false, true], [true, false]));

    one.shadow.close(&one.on);
    assert_eq!(one.shadow.low_end(), 1 << 47);
    assert_eq!(one.reach(own), None);
    one.touch(open);
    for _ in 0..2 {
        let filled = one.fill(own);
        assert!(
            matches!(filled, Ok(Filled::ByHand(leaf)) if leaf.pa == MEMORY),
            "{filled:x?}"
        );
        assert_eq!(one.reach(own), None);
        // It costs nothing the second time.
        one.shadow.close(&one.on);
        assert!(one.reach(open).is_some());
    }

    // The other address space is as it was, and this one stays closed until its tables are made anew.
    one.enter(0);
    assert_eq!(one.shadow.low_end(), 0);
    assert_eq!(one.reach(own), Some(MEMORY));
    one.enter(1);
    assert_eq!(one.shadow.low_end(), 1 << 47);
    one.enter(0);
    one.shadow.drop_all(&one.on);
    one.enter(1);
    assert_eq!(one.shadow.low_end(), 0);
    one.touch(own);
}

#[test]
fn closing_leaves_the_pages_that_programs_have() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
    one.touch(NEAR);
    one.shadow.close(&one.on);
    assert_eq!(one.reach(NEAR), Some(MEMORY));
}

#[test]
fn many_pages_go_at_once() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    // 48 entries of x86 are more than are forgotten one by one.
    for base in [NEAR, KERNEL] {
        for n in 0..12 {
            one.set(base + n * PAGE, (MEMORY + n * PAGE) | OPEN);
            one.touch(base + n * PAGE);
        }
        one.invalidate(None, base, 12 * PAGE);
        for n in 0..12 {
            assert_eq!(one.reach(base + n * PAGE), None);
        }
    }
}

#[test]
fn an_entry_with_other_rights_replaces_the_old_one_in_the_tlb_too() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    let above = machine.world().guest.table_above(0, NEAR);
    // One page; and a run of 32 blocks, whose 512 entries are more than are forgotten one by one.
    let page = vec![(machine.world().guest.entry_of(0, FAR), MEMORY | 3)];
    let run = 0..32u64;
    let run = run.map(|n| {
        (
            above + (32 + n) * 8,
            n << 25 | 0x40_0000_0000 >> 3 | 1 | 1 << 52,
        )
    });
    let all = [(FAR, PAGE, page), (1 << 30, 1 << 30, run.collect())];
    for (va, len, entries) in all {
        let write = |rights: u64| {
            let mut w = machine.world();
            for (at, value) in &entries {
                w.tables.insert(*at, value | 0x440 | rights);
            }
        };
        // At both ends, as the last of many entries is forgotten in another way than the first.
        let store = || {
            [va, va + len - 8].map(|va| {
                let mut w = machine.world();
                w.translate(0, va, true, true, false).is_some()
            })
        };
        write(0x80);
        one.touch(va);
        assert_eq!(store(), [false; 2]);
        write(0);
        let regime = machine.world().guest.spaces[0].regime;
        let filled = one
            .shadow
            .fill(&one.on, &regime, va, Access::Write, true, false);
        assert_eq!(filled, Ok(Filled::Mapped));
        assert_eq!(store(), [true; 2]);
    }
}

#[test]
fn dropping_all_takes_every_space_and_the_kernel() {
    let (machine, shape) = machine(true, 40);
    let mut one = One::new(&machine, shape);
    for space in [1, 0] {
        one.enter(space);
        one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
        one.touch(NEAR);
    }
    one.set(KERNEL, (MEMORY + PAGE) | OPEN);
    one.touch(KERNEL);
    one.shadow.drop_all(&one.on);
    assert!(!one.shadow.unfinished());
    for va in [KERNEL, NEAR] {
        assert_eq!(one.reach(va), None);
    }
    one.enter(1);
    assert_eq!(one.reach(NEAR), None);
}

#[test]
fn a_tlbi_for_one_cpu_leaves_what_the_tables_still_say_and_nothing_else() {
    let everything = (0, u64::MAX);
    for tags in [false, true] {
        for (asid, (va, len)) in [
            (None, everything),
            (None, (NEAR, PAGE << 4)),
            (Some(1), everything),
        ] {
            let (machine, shape) = machine(tags, 60);
            let mut one = One::new(&machine, shape);
            // In each space: stays, goes, moves, loses a right, becomes a device's, and once more what stays.
            let pages: Vec<u64> = (0..6).map(|n| NEAR + n * PAGE).collect();
            let at = |space: u64, n: u64| MEMORY + (space * 8 + n) * PAGE;
            for space in [1, 0] {
                one.enter(space);
                for (n, &va) in (0..).zip(&pages) {
                    one.set(va, at(space as u64, n) | OPEN);
                    one.touch(va);
                }
            }
            one.touch_kernel();
            for space in [1, 0] {
                one.space = space;
                one.set(pages[1], 0);
                one.set(pages[2], at(space as u64, 7) | OPEN);
                one.set(pages[3], at(space as u64, 3) | OPEN | 0x80);
                one.set(pages[4], at(space as u64, 4) | OPEN | 0x4);
            }
            one.invalidate_here(Op::Range { asid, va, len });
            assert!(!one.shadow.unfinished());
            for space in [0, 1] {
                one.enter(space);
                let left: Vec<Option<u64>> = pages.iter().map(|&va| one.reach(va)).collect();
                let stays = |n| Some(at(space as u64, n));
                assert_eq!(left, [stays(0), None, None, None, None, stays(5)]);
            }
            assert_eq!(one.reach(KERNEL), Some(MEMORY + 40 * PAGE));
        }
    }
}

#[test]
fn a_tlbi_for_one_cpu_finds_the_only_page_that_changed() {
    let pages: Vec<u64> = (0..4).map(|n| NEAR + n * PAGE).collect();
    let at = |n: usize| MEMORY + n as u64 * PAGE;
    // Nothing, another place, and one right less.
    for value in [0, at(9) | OPEN, at(2) | OPEN | 0x80] {
        for changed in 0..pages.len() {
            // It may name an address in the middle of the page.
            for (va, len) in [(0, u64::MAX), (pages[changed] + 0x2000, 0x1000)] {
                let (machine, shape) = machine(false, 40);
                let mut one = One::new(&machine, shape);
                for (n, &va) in pages.iter().enumerate() {
                    one.set(va, at(n) | OPEN);
                    one.touch(va);
                }
                one.set(pages[changed], value);
                one.invalidate_here(Op::Range {
                    asid: None,
                    va,
                    len,
                });
                for (n, &va) in pages.iter().enumerate() {
                    let left = (n != changed).then_some(at(n));
                    assert_eq!(one.reach(va), left, "{changed} is {value:#x}, {n} is seen");
                }
            }
        }
    }
}

#[test]
fn a_tlbi_for_one_cpu_finds_that_a_table_is_gone() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    one.set(NEAR, MEMORY | OPEN);
    one.touch(NEAR);
    let link = machine.world().guest.table_above(0, NEAR) + (NEAR >> 25) * 8;
    machine.world().tables.insert(link, 0);
    one.invalidate_here(Op::All);
    assert_eq!(one.reach(NEAR), None);
}

#[test]
fn a_table_that_was_given_up_and_used_for_something_else_is_not_walked() {
    for told in [false, true] {
        let (machine, shape) = machine(false, 40);
        let mut one = One::new(&machine, shape);
        one.set(NEAR, MEMORY | OPEN);
        one.touch(NEAR);
        let link = machine.world().guest.table_above(0, NEAR) + (NEAR >> 25) * 8;
        let table = machine.world().tables[&link];
        // Nothing leads to the table any more, and then it holds something that looks like an entry.
        machine.world().tables.insert(link, 0);
        if told {
            one.invalidate_here(Op::All);
        }
        one.set(NEAR + PAGE, (MEMORY + PAGE) | OPEN);
        let missing = |level| {
            Err(Failed::Arm(Fault {
                reason: Reason::Translation,
                level,
            }))
        };
        assert_eq!(one.fill(NEAR + PAGE), missing(2));
        assert_eq!(one.reach(NEAR + PAGE), None);
        // Another table takes its place.
        machine.world().tables.insert(link, SPARE_TABLE | 3);
        assert_eq!(one.fill(NEAR + PAGE), missing(3));
        // And the first one again.
        machine.world().tables.insert(link, table);
        one.touch(NEAR + PAGE);
        assert_eq!(one.reach(NEAR + PAGE), Some(MEMORY + PAGE));
    }
}

#[test]
fn a_fault_brings_the_pages_of_four_that_are_alike_and_no_more() {
    for asked in 0..4 {
        let (machine, shape) = machine(true, 40);
        let mut one = One::new(&machine, shape);
        let page = |n: u64| (NEAR + (4 + n) * PAGE, MEMORY + (n * 5 + 1) * PAGE);
        for n in 0..8 {
            one.set(page(n).0, page(n).1 | OPEN);
        }
        one.touch(page(asked).0);
        for n in 0..8 {
            assert_eq!(one.reach(page(n).0), (n < 4).then_some(page(n).1), "{n}");
        }
    }
}

#[test]
fn a_page_whose_entry_says_anything_else_waits_for_a_fault_of_its_own() {
    let plain = (MEMORY + 9 * PAGE) | OPEN;
    let others = [
        ("not there", plain & !1),
        ("never accessed", plain & !(1 << 10)),
        ("read only", plain | 1 << 7),
        ("the kernel's", plain & !(1 << 6)),
        ("one space's", plain | NOT_GLOBAL),
        ("other memory", plain | 1 << 2),
        ("shared otherwise", plain | 1 << 8),
        ("one of a run", plain | 1 << 52),
        ("not to run at EL1", plain | 1 << 53),
        ("not to run at EL0", plain | 1 << 54),
        ("beyond physical addresses", plain | 1 << 46),
    ];
    for (what, other) in others {
        // The odd one is the neighbour, or it is the one that is asked for.
        let (machine, shape) = machine(true, 40);
        let mut one = One::new(&machine, shape);
        one.set(NEAR, MEMORY | OPEN);
        one.set(NEAR + PAGE, other);
        one.set(NEAR + 2 * PAGE, (MEMORY + 2 * PAGE) | OPEN);
        one.touch(NEAR);
        assert_eq!(one.reach(NEAR + PAGE), None, "{what}");
        assert_eq!(one.reach(NEAR + 2 * PAGE), Some(MEMORY + 2 * PAGE));
        one.invalidate_here(Op::All);
        one.set(NEAR + 2 * PAGE, 0);
        one.set(NEAR, 0);
        one.invalidate_here(Op::All);
        one.set(NEAR, MEMORY | OPEN);
        if one.fill(NEAR + PAGE) == Ok(Filled::Mapped) {
            assert_eq!(one.reach(NEAR), None, "{what}, asked for");
        }
    }
}

#[test]
fn what_is_larger_than_a_page_comes_alone() {
    let (machine, shape) = machine(true, 40);
    let mut one = One::new(&machine, shape);
    // Read-only, as others are never written at once.
    let bits = OPEN & !2 | 1 << 7;
    let above = machine.world().guest.table_above(0, NEAR);
    let (blocks, runs) = (1 << 30, NEAR + (8 << 20));
    for n in 0..4 {
        let block = (MEMORY >> 25 << 25) + (n << 25);
        let mut w = machine.world();
        w.tables.insert(above + (32 + n) * 8, block | bits);
    }
    let run = MEMORY >> 21 << 21;
    for n in 0..512 {
        one.set(runs + n * PAGE, (run + n * PAGE) | bits | 2 | 1 << 52);
    }
    for (from, len) in [(blocks, 1 << 25), (runs, 1 << 21)] {
        one.touch(from + len);
        let there = [0, 1, 2, 3].map(|n| one.reach(from + n * len).is_some());
        assert_eq!(there, [false, true, false, false], "{len:#x}");
    }
}

#[test]
fn a_wrong_run_reaches_nothing_outside_of_itself() {
    let (machine, shape) = machine(true, 40);
    let mut one = One::new(&machine, shape);
    let from = NEAR + (8 << 20);
    let run = MEMORY >> 21 << 21;
    // The next entries say that they are of a run too, and each has the address of another.
    for n in 0..4 {
        one.set(from + n * PAGE, (run + (n << 21)) | OPEN | 1 << 7 | 1 << 52);
    }
    one.touch(from);
    for n in 1..4 {
        assert_eq!(one.reach(from + (n << 21)), None);
    }
}

#[test]
fn a_page_beside_that_is_a_table_is_not_written_unseen() {
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    one.touch_kernel();
    one.settle();
    let table = machine.world().guest.entry_of(0, KERNEL) & !(PAGE - 1);
    one.set(NEAR, MEMORY | OPEN);
    one.set(NEAR + PAGE, table | OPEN);
    one.touch(NEAR);
    let mut w = machine.world();
    assert!(w.translate(0, NEAR, true, false, true).is_some());
    assert_eq!(w.translate(0, NEAR + PAGE, true, false, true), None);
}

#[test]
fn what_is_there_beside_a_page_stays_as_it_is() {
    let (machine, shape) = machine(true, 40);
    let mut one = One::new(&machine, shape);
    one.set(NEAR + PAGE, (MEMORY + PAGE) | OPEN);
    assert_eq!(one.fill(NEAR + PAGE), Ok(Filled::Mapped));
    // The ARM system has another page there now, and has not told yet: a CPU may have either, but not both.
    one.set(NEAR + PAGE, (MEMORY + 7 * PAGE) | OPEN);
    one.set(NEAR, MEMORY | OPEN);
    one.touch(NEAR);
    assert_eq!(one.reach(NEAR + PAGE), Some(MEMORY + PAGE));
}

#[test]
fn a_page_beside_the_last_one_is_found_by_the_tables_of_its_own_space() {
    let (machine, shape) = machine(true, 40);
    let mut one = One::new(&machine, shape);
    for (space, page) in [(0, 1), (1, 2), (0, 3), (1, 4)] {
        one.enter(space);
        let va = NEAR + page * PAGE;
        one.set(va, (MEMORY + (page + 10) * PAGE) | OPEN | NOT_GLOBAL);
        one.touch(va);
        assert_eq!(one.reach(va), Some(MEMORY + (page + 10) * PAGE));
    }
}

#[test]
fn pages_that_became_a_run_go_with_any_address_of_it() {
    const RUN: u64 = 1 << 52;
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    // Only the second lies where a run would have it, so the first is a mapping of its own.
    let (first, second) = ((MEMORY + 9 * PAGE) | OPEN, (MEMORY + PAGE) | OPEN);
    one.set(NEAR, first);
    one.set(NEAR + PAGE, second);
    one.touch(NEAR);
    one.touch(NEAR + PAGE);
    one.set(NEAR, first | RUN);
    one.set(NEAR + PAGE, second | RUN);
    one.invalidate_here(Op::All);
    one.set(NEAR + PAGE, 0);
    one.invalidate(None, NEAR + 2 * PAGE, PAGE);
    assert_eq!(one.reach(NEAR + PAGE), None);
}

#[test]
fn a_tlbi_for_one_cpu_reaches_the_kernels_half() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    one.touch_kernel();
    let range = |va| Op::Range {
        asid: None,
        va,
        len: PAGE,
    };
    for op in [range(KERNEL), Op::All] {
        one.invalidate_here(op);
        assert_eq!(one.reach(KERNEL), Some(MEMORY + 40 * PAGE));
    }
    for op in [range(KERNEL), Op::All] {
        one.touch_kernel();
        one.set(KERNEL, 0);
        one.invalidate_here(range(NEAR));
        assert!(one.reach(KERNEL).is_some(), "nobody spoke of it");
        one.invalidate_here(op);
        assert_eq!(one.reach(KERNEL), None);
    }
}

#[test]
fn a_block_that_became_pages_goes_as_a_whole() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    let link = machine.world().guest.table_above(0, NEAR) + (NEAR >> 25) * 8;
    let table = machine.world().tables.insert(link, 0x3_0000_0000 | 0x441);
    one.touch(NEAR);
    one.touch(NEAR + (7 << 21));
    one.set(NEAR, MEMORY | OPEN);
    machine
        .world()
        .tables
        .extend(table.map(|table| (link, table)));
    one.invalidate_here(Op::All);
    assert_eq!(one.reach(NEAR + (7 << 21)), None);
    assert_eq!(one.reach(NEAR), None);
    one.touch(NEAR);
}

#[test]
fn a_tlbi_for_the_middle_of_a_block_finds_that_all_of_it_has_changed() {
    let middle = NEAR + (7 << 21);
    let within = |va, len| Op::Range {
        asid: None,
        va,
        len,
    };
    for op in [Op::All, within(middle, PAGE), within(NEAR + PAGE, 3 << 23)] {
        for same in [true, false] {
            let (machine, shape) = machine(false, 40);
            let mut one = One::new(&machine, shape);
            let link = machine.world().guest.table_above(0, NEAR) + (NEAR >> 25) * 8;
            let block = |at: u64| machine.world().tables.insert(link, at | 0x441);
            block(0x2_0000_0000);
            for n in 0..16 {
                one.touch(NEAR + (n << 21));
            }
            block(if same { 0x2_0000_0000 } else { 0x3_0000_0000 });
            one.invalidate_here(op);
            for n in 0..16 {
                assert_eq!(one.reach(NEAR + (n << 21)).is_some(), same, "{op:?}, {n}");
            }
        }
    }
}

#[test]
fn what_a_block_became_is_looked_at_piece_by_piece() {
    // Its first 2 MiB stay as they were, but by pages now. Of the others some are mapped again, each for itself.
    let piece = |n: u64| NEAR + (n << 21);
    let pa = |va: u64| 0x2_0000_0000 + (va - NEAR);
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    let link = machine.world().guest.table_above(0, NEAR) + (NEAR >> 25) * 8;
    let table = machine.world().tables.insert(link, pa(NEAR) | 0x441);
    for n in 0..16 {
        one.touch(piece(n));
    }
    let pages = [0, 1, 7, 15].map(piece);
    for va in pages {
        one.set(va, pa(va) | OPEN);
    }
    let table = table.expect("a table was there");
    machine.world().tables.insert(link, table);
    // The first touch of one finds pages where the block was, and all of it goes.
    one.invalidate_here(Op::All);
    for n in 0..16 {
        assert_eq!(one.reach(piece(n)), None, "{n}");
    }
    pages.into_iter().for_each(|va| one.touch(va));
    one.set(piece(7), 0);
    one.set(piece(15), (pa(piece(15)) + PAGE) | OPEN);
    one.invalidate_here(Op::All);
    let reached = pages.map(|va| one.reach(va));
    assert_eq!(
        reached,
        [Some(pa(pages[0])), Some(pa(pages[1])), None, None]
    );
}

#[test]
fn a_devices_page_is_mapped_where_it_is_plain_memory() {
    const DEVICE: u64 = 4;
    let (machine, shape) = machine(false, 16);
    let mut one = One::new(&machine, shape);
    for page in 0..64 {
        let pa = MEMORY + page * PAGE;
        one.set(NEAR, pa | OPEN | DEVICE);
        one.invalidate(None, NEAR, PAGE);
        let filled = one.fill(NEAR);
        if is_plain(pa, PAGE) {
            assert_eq!(filled, Ok(Filled::Mapped));
            assert_eq!(one.reach(NEAR), Some(pa));
            // It is as good as any other: a TLBI for this CPU alone finds that nothing has changed.
            one.invalidate_here(Op::All);
            assert_eq!(one.reach(NEAR), Some(pa));
        } else {
            assert!(matches!(filled, Ok(Filled::ByHand(leaf)) if leaf.pa == pa));
            assert_eq!(one.reach(NEAR), None);
        }
    }
}

#[test]
fn with_translation_off_memory_is_mapped_at_its_own_address() {
    let (machine, shape) = machine(false, 16);
    let mut one = One::new(&machine, shape);
    let regime = Regime::new(&Registers {
        pa_bits: 38,
        ..Registers::default()
    })
    .unwrap();
    let key = Key {
        asid: 0,
        table: u64::MAX,
    };
    assert_eq!(one.shadow.enter(&one.on, &regime, key), Ok(()));
    let mut fill = |va| {
        one.shadow
            .fill(&one.on, &regime, va, Access::Write, false, false)
    };
    assert_eq!(fill(MEMORY + 0x5678), Ok(Filled::Mapped));
    assert!(matches!(fill(MEMORY_ENDS + 8), Ok(Filled::ByHand(leaf)) if leaf.pa == MEMORY_ENDS));
    assert_eq!(one.reach(MEMORY + 0x5679), Some(MEMORY + 0x5679));
    assert_eq!(one.reach(MEMORY_ENDS + 8), None);
}

#[test]
fn a_page_that_went_to_make_room_is_gone_from_the_tlb() {
    let (machine, shape) = machine(true, 16);
    let mut one = One::new(&machine, shape);
    // Each lies in another 2 MiB and needs a table of its own.
    for n in 0..16 {
        one.set(NEAR + (n << 21), (MEMORY + n * PAGE) | OPEN | NOT_GLOBAL);
        one.touch(NEAR + (n << 21));
    }
    one.set(NEAR, 0);
    one.invalidate(Some(1), NEAR, PAGE);
    assert_eq!(one.reach(NEAR), None);
}

#[test]
fn nothing_of_the_high_half_comes_back_while_the_space_changes() {
    for seed in 0..200 {
        let (machine, shape) = machine_of(seed, true, 40, 1);
        let mut one = One::new(&machine, shape);
        one.set(PRIVATE + 3 * PAGE, MEMORY | OPEN | NOT_GLOBAL);
        one.touch(PRIVATE + 3 * PAGE);
        for n in 0..2 {
            one.set(KERNEL + n * PAGE, (MEMORY + n * PAGE) | OPEN);
            one.touch(KERNEL + n * PAGE);
        }
        // The CPU loads what it finds into its TLB at every step, while the private page goes.
        machine.world().rates.speculate = 1;
        one.enter(1);
        machine.world().rates.speculate = usize::MAX;
        for n in 0..2 {
            one.set(KERNEL + n * PAGE, 0);
            one.invalidate(None, KERNEL + n * PAGE, PAGE);
            assert_eq!(one.reach(KERNEL + n * PAGE), None);
        }
        assert_eq!(one.reach(PRIVATE + 3 * PAGE), None);
    }
}

#[test]
fn a_set_catches_up_on_the_tlbis_that_concern_it() {
    let range = |asid, va| Op::Range {
        asid,
        va,
        len: 2 * PAGE,
    };
    let [own, others] = [Some(1), Some(3)];
    let tail_of_the_second = Op::Range {
        asid: others,
        va: NEAR + 2 * PAGE - 0x1000,
        len: 0x1000,
    };
    let from_far_below = Op::Range {
        asid: others,
        va: 0,
        len: NEAR + 2 * PAGE,
    };
    // What is left of a page of the space, and of one that ARM calls global.
    for (op, left) in [
        (Op::All, [false; 2]),
        (Op::Space(1), [false; 2]),
        (Op::Space(3), [true; 2]),
        (range(None, NEAR), [false; 2]),
        (range(own, NEAR), [false; 2]),
        (range(others, NEAR), [true, false]),
        (tail_of_the_second, [true, false]),
        (from_far_below, [true, false]),
        (range(None, KERNEL), [true; 2]),
    ] {
        // With both, and each alone, as a set without global pages passes more by.
        for has in [[true, true], [true, false], [false, true]] {
            // Others may come after it, and more than the log holds.
            for others_after in [0, 1, 2, 518] {
                let (machine, shape) = machine(true, 40);
                let mut one = One::new(&machine, shape);
                let entries = [MEMORY | OPEN | NOT_GLOBAL, (MEMORY + PAGE) | OPEN];
                let pages = [NEAR, NEAR + PAGE];
                for n in 0..2 {
                    if has[n] {
                        one.set(pages[n], entries[n]);
                        one.touch(pages[n]);
                    }
                }
                one.enter(1);
                one.shadow.invalidate(&one.on, op);
                one.shadow.finish(&one.on, 0);
                for _ in 0..others_after {
                    one.invalidate(others, FAR, PAGE);
                }
                // There and back twice: the second time nothing is new.
                for _ in 0..2 {
                    one.enter(0);
                    let is = pages.map(|va| one.reach(va).is_some());
                    let expected = [0, 1].map(|n| has[n] && left[n]);
                    assert_eq!(is, expected, "{op:?}, {has:?}, {others_after} after it");
                    one.enter(1);
                }
            }
        }
    }
}

/// Of the `TLBI`s that a space missed, one that asks for no more than the one before is left out.
#[test]
fn a_missed_tlbi_is_not_left_out_for_one_that_asked_for_less() {
    let first = (NEAR, PAGE);
    // The ASID and the range of the first one, and the second one's, which is about the page at 5.
    for (asid, (va, len), other) in [
        (None, first, None),
        (None, (NEAR + 5 * PAGE, PAGE), Some(2)),
        (Some(3), (NEAR, 9 * PAGE), None),
        (Some(3), (NEAR, 9 * PAGE), Some(2)),
        (Some(3), (NEAR + 5 * PAGE, PAGE), Some(2)),
        (Some(2), (NEAR + 6 * PAGE, PAGE), Some(2)),
    ] {
        let (machine, shape) = machine(true, 60);
        let mut one = One::new(&machine, shape);
        one.enter(1);
        // With a global one near it, a `TLBI` for any ASID is about all spaces.
        for (n, global) in [(0, NOT_GLOBAL), (5, NOT_GLOBAL), (9, 0)] {
            one.set(NEAR + n * PAGE, (MEMORY + n * PAGE) | OPEN | global);
            one.touch(NEAR + n * PAGE);
        }
        one.set(NEAR + 5 * PAGE, 0);
        one.enter(0);
        one.invalidate(asid, va, len);
        one.invalidate(other, NEAR + 5 * PAGE, PAGE);
        one.enter(1);
        assert_eq!(
            one.reach(NEAR + 5 * PAGE),
            None,
            "{asid:?} {va:#x} {len:#x} {other:?}"
        );
    }
}

#[test]
fn a_set_that_missed_many_tlbis_for_all_spaces_starts_empty() {
    let (machine, shape) = machine(true, 40);
    for missed in 508..518 {
        let mut one = One::new(&machine, shape);
        one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
        one.touch(NEAR);
        one.enter(1);
        one.space = 0;
        one.set(NEAR, 0);
        one.invalidate(None, NEAR, PAGE);
        for _ in 0..missed {
            one.invalidate(None, FAR, PAGE);
        }
        one.enter(0);
        assert_eq!(one.reach(NEAR), None, "after {missed}");
        one.shadow.drop_all(&one.on);
    }
}

#[test]
fn no_set_keeps_anything_when_the_log_has_gone_on_too_far() {
    let (machine, shape) = machine_of(1, true, 40, 2);
    for missed in [shape.log - 1, shape.log, 5 * shape.log] {
        let mut one = One::new(&machine, shape);
        // As many as sets follow, which say nothing of what comes.
        for _ in 0..600 {
            one.invalidate(None, FAR, PAGE);
        }
        one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
        one.touch(NEAR);
        one.enter(1);
        // Another vCPU does it, and many more, while this one runs nothing.
        one.shadow.sleep(&one.on);
        one.space = 0;
        one.set(NEAR, 0);
        let on = On { cpu: 1, ..one.on };
        let mut other = Shadow::new(&on, shape, 1, Some(RESERVED));
        let space = machine.world().guest.spaces[1];
        assert_eq!(other.enter(&on, &space.regime, space.key), Ok(()));
        for va in core::iter::once(NEAR).chain((0..missed).map(|_| FAR)) {
            let (asid, len) = (Some(1), PAGE);
            other.invalidate(&on, Op::Range { asid, va, len });
            other.finish(&on, 0);
        }
        one.shadow.wake(&one.on);
        one.enter(0);
        assert_eq!(one.reach(NEAR), None, "after {missed}");
        one.shadow.drop_all(&one.on);
    }
}

#[test]
fn a_space_keeps_its_tables_while_another_of_its_asid_is_used() {
    // The first and the third space have the same number.
    let (machine, shape) = machine(true, 40);
    let mut one = One::new(&machine, shape);
    one.set(NEAR, MEMORY | OPEN | NOT_GLOBAL);
    one.touch(NEAR);
    one.enter(2);
    assert_eq!(one.reach(NEAR), None);
    one.enter(0);
    assert_eq!(one.reach(NEAR), Some(MEMORY));
}

/// The ways to write a table: the windows, and by hand.
fn ways() -> impl Iterator<Item = Option<u64>> {
    WINDOWS.into_iter().map(Some).chain([None])
}

#[test]
fn tables_that_nobody_writes_are_not_read_again_and_others_are() {
    for way in ways() {
        for base in [NEAR, KERNEL] {
            for changed in 0..4 {
                let (machine, shape) = machine(true, 60);
                let mut one = One::new(&machine, shape);
                let page = |n: u64| base + n * PAGE;
                for n in 0..4 {
                    one.set(page(n), (MEMORY + n * PAGE) | OPEN);
                    one.touch(page(n));
                }
                // Writing by a window before they are kept leaves a mapping that writes.
                one.write(way, page(7), 0);
                let first = one.look();
                let settled = one.settle();
                // Two tables on the way, and those of the windows.
                assert!(settled + 4 <= first, "{first} words, then {settled}");
                assert_eq!(one.look(), settled);
                // To read a table stops nobody from keeping it.
                let [_, stopped] = machine.world().kept();
                for window in WINDOWS {
                    let table = machine.world().guest.entry_of(0, base);
                    one.invalidate(None, window, PAGE);
                    one.touch(window + (table - TABLES_AT));
                    let mut w = machine.world();
                    let written = w.translate(0, window + (table - TABLES_AT), true, false, true);
                    assert_eq!(written, None, "a store goes through unseen");
                }
                assert_eq!(machine.world().kept()[1], stopped);
                let settled = one.settle();
                for round in 0..3 {
                    let faults = one.write(way, page(changed), 0);
                    assert!(faults > 0 || way.is_none(), "nobody asked before a store");
                    assert_eq!(one.reach(page(changed)), Some(MEMORY + changed * PAGE));
                    assert!(one.look() > settled, "round {round}");
                    for n in 0..4 {
                        let there = (n != changed).then_some(MEMORY + n * PAGE);
                        assert_eq!(one.reach(page(n)), there, "{way:x?}, {n}, round {round}");
                    }
                    // Not twice in a row, or it would be let go.
                    one.look();
                    one.write(way, page(changed), (MEMORY + changed * PAGE) | OPEN);
                    one.touch(page(changed));
                    one.look();
                    assert_eq!(one.settle(), settled, "round {round}");
                }
            }
        }
    }
}

/// The kernel moves a table of the last level, or a block, by the entry above it.
#[test]
fn what_is_written_above_the_last_level_is_found_too() {
    let link = |machine: &Machine, va: u64| {
        let beside = if va == WINDOWS[0] { KERNEL } else { va };
        machine.world().guest.table_above(0, beside) + (va >> 25 & 0x7ff) * 8
    };
    let own = PRIVATE + 3 * PAGE;
    for way in ways() {
        // The last one is below other tables from the first on than what is there before it.
        for (before, va) in [(None, KERNEL), (None, WINDOWS[0]), (Some(KERNEL), own)] {
            let (machine, shape) = machine(true, 60);
            let mut one = One::new(&machine, shape);
            one.set(KERNEL, MEMORY | OPEN);
            one.set(own, MEMORY | OPEN | NOT_GLOBAL);
            before.into_iter().for_each(|va| one.touch(va));
            // As nothing is there yet, nothing is known of the tables that what comes goes by.
            one.look();
            one.touch(va);
            // Writing by a window before they are kept leaves a mapping that writes.
            one.write(way, KERNEL, MEMORY | OPEN);
            one.settle();
            if way.is_none_or(|window| window == WINDOWS[0]) {
                assert_eq!(one.look(), 0, "{way:x?}, {va:#x}");
            }
            for round in 0..3 {
                let (at, before) = (link(&machine, va), one.reach(va));
                assert!(before.is_some(), "{way:x?}, {va:#x}, round {round}");
                let old = machine.world().tables[&at];
                let new = if va != WINDOWS[0] {
                    SPARE_TABLE | 3
                } else {
                    0x3_0000_0401
                };
                one.write_at(way, at, new);
                one.look();
                assert_eq!(one.reach(va), None, "{way:x?}, {va:#x}, round {round}");
                one.write_at(way, at, old);
                one.look();
                one.touch(va);
                assert_eq!(one.reach(va), before);
                one.settle();
            }
        }
    }
}

/// One table of ARM's is for 16 x86 ones, and each 4 KiB of it for four of them.
#[test]
fn a_store_is_found_in_each_part_of_a_table() {
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    let all = [0, 3, 4, 7, 8, 11, 12, 15].map(|n| KERNEL + n * (2 << 20));
    for va in all {
        one.set(va, MEMORY | OPEN);
        one.touch(va);
    }
    one.settle();
    assert_eq!(one.look(), 0);
    for (n, &va) in all.iter().enumerate() {
        one.write(None, va, 0);
        one.look();
        let there = all.map(|va| one.reach(va).is_some());
        assert_eq!(there, core::array::from_fn(|other| other > n));
        one.settle();
    }
}

/// The kernel has a table of the last level in place of another, and nobody has written to either for long.
#[test]
fn a_table_in_place_of_another_is_compared_though_nobody_wrote_to_it() {
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    let at = |va: u64| machine.world().guest.table_above(0, KERNEL) + (va >> 25 & 0x7ff) * 8;
    let other = KERNEL + (5 << 25);
    one.set(KERNEL, MEMORY | OPEN);
    let link = (at(other), SPARE_TABLE | 3);
    let page = (SPARE_TABLE, (MEMORY + 5 * PAGE) | OPEN);
    machine.world().tables.extend([link, page]);
    one.touch(KERNEL);
    one.touch(other);
    one.settle();
    one.write_at(None, at(KERNEL), SPARE_TABLE | 3);
    one.look();
    assert_eq!(one.reach(KERNEL), None);
    assert_eq!(one.reach(other), Some(MEMORY + 5 * PAGE));
}

/// The tables that a register leads to are other ones for a while, and what comes then is made from those.
#[test]
fn what_other_tables_of_the_high_half_have_led_to_is_found() {
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    one.set(KERNEL, MEMORY | OPEN);
    one.touch(KERNEL);
    one.touch(WINDOWS[0]);
    one.settle();
    let Space { key, regime } = machine.world().guest.spaces[0];
    // One page that is all of their tables, as each uses other entries.
    let mut others = regime;
    others.high.as_mut().unwrap().table = SPARE_TABLE;
    let index = |va: u64, bits: u32| SPARE_TABLE + (va >> bits & 0x7ff) * 8;
    let page = KERNEL + 20 * PAGE;
    machine.world().tables.extend([
        (index(KERNEL, 36), SPARE_TABLE | 3),
        (index(KERNEL, 25), SPARE_TABLE | 3),
        (index(page, 14), (MEMORY + 5 * PAGE) | OPEN),
        (index(WINDOWS[0], 25), 0x3_0000_0401),
    ]);
    let second = WINDOWS[0] + (3 << 21);
    assert_eq!(one.shadow.enter(&one.on, &others, key), Ok(()));
    for va in [page, second] {
        let filled = one
            .shadow
            .fill(&one.on, &others, va, Access::Read, false, false);
        assert_eq!(filled, Ok(Filled::Mapped));
        assert!(one.reach(va).is_some());
    }
    assert_eq!(one.shadow.enter(&one.on, &regime, key), Ok(()));
    one.look();
    for va in [page, second] {
        assert_eq!(one.reach(va), None, "{va:#x}");
    }
}

#[test]
fn a_page_that_is_written_all_the_time_costs_no_faults() {
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    one.set(KERNEL, MEMORY | OPEN);
    one.touch(KERNEL);
    one.settle();
    let entry = |n: u64| (MEMORY + (n & 3) * PAGE) | OPEN;
    let faults: Vec<usize> = (1..40)
        .map(|n| {
            let faults = one.write(Some(WINDOWS[0]), KERNEL, entry(n));
            one.invalidate_here(Op::All);
            assert_eq!(one.reach(KERNEL), None);
            one.touch(KERNEL);
            faults
        })
        .collect();
    assert!(faults.iter().sum::<usize>() < 8, "{faults:?}");
}

#[test]
fn tables_that_were_not_in_use_may_not_write_unseen_either() {
    let low = WINDOWS[2];
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    one.set(KERNEL, MEMORY | OPEN);
    one.touch(KERNEL);
    // This space writes there now, and another one is used while the page comes to be kept.
    one.enter(1);
    one.write(Some(low), KERNEL + PAGE, 0);
    one.enter(0);
    one.settle();
    for _ in 0..3 {
        one.enter(1);
        assert!(one.write(Some(low), KERNEL, 0) > 0);
        // The mapping that writes stays behind once more.
        one.enter(0);
        one.look();
        assert_eq!(one.reach(KERNEL), None);
        one.set(KERNEL, MEMORY | OPEN);
        one.touch(KERNEL);
        one.settle();
    }
}

#[test]
fn what_comes_from_another_table_meanwhile_is_compared() {
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    one.set(NEAR, MEMORY | OPEN);
    one.touch(NEAR);
    one.settle();
    // For a moment another table is there, or this one with a right less, and a page is touched just then. All
    // of that is above the tables that are kept.
    let link = machine.world().guest.table_above(0, NEAR) + (NEAR >> 25) * 8;
    let table = machine.world().tables[&link];
    machine
        .world()
        .tables
        .insert(SPARE_TABLE + 8, (MEMORY + 9 * PAGE) | OPEN);
    one.set(NEAR + PAGE, (MEMORY + PAGE) | OPEN);
    one.settle();
    for (other, reached) in [
        (SPARE_TABLE | 3, MEMORY + 9 * PAGE),
        (table | 1 << 62, MEMORY + PAGE),
    ] {
        machine.world().tables.insert(link, other);
        one.touch(NEAR + PAGE);
        assert_eq!(one.reach(NEAR + PAGE), Some(reached));
        machine.world().tables.insert(link, table);
        one.look();
        assert_eq!(one.reach(NEAR + PAGE), None);
        assert_eq!(one.reach(NEAR), Some(MEMORY));
        one.settle();
    }
}

/// The kernel's window to all tables, a block of 32 MiB, once one of its pages has been written while others are
/// kept. That page is in the window's first 2 MiB, which are pages in x86 now.
fn with_a_split_block(then: impl Fn(&mut One<'_>, &Machine, u64)) {
    for touched in [&[][..], &[1, 5]] {
        let (machine, shape) = machine(true, 60);
        let mut one = One::new(&machine, shape);
        let window = WINDOWS[0];
        one.set(KERNEL, MEMORY | OPEN);
        one.touch(KERNEL);
        one.write(Some(window), KERNEL, MEMORY | OPEN);
        for n in touched {
            one.touch(window + (n << 21));
        }
        one.settle();
        assert_eq!(one.write(Some(window), KERNEL, MEMORY | OPEN), 1);
        let link = machine.world().guest.table_above(0, KERNEL) + (window >> 25 & 0x7ff) * 8;
        then(&mut one, &machine, link);
    }
}

#[test]
fn what_lies_beside_a_table_in_a_block_is_written_without_a_fault() {
    with_a_split_block(|one, _, _| {
        for round in 0..3 {
            for va in [WINDOWS[0] + (1 << 20), WINDOWS[0] + (2 << 21) - 8] {
                let mut w = one.on.machine.world();
                let reached = w.translate(0, va, true, false, true);
                assert!(reached.is_some(), "{va:#x}, round {round}");
            }
            one.look();
            // The table itself is kept again, and can still be read.
            assert_eq!(one.write(Some(WINDOWS[0]), KERNEL, MEMORY | OPEN), 1);
            one.look();
            let table = one.on.machine.world().guest.entry_of(0, KERNEL);
            assert_eq!(one.reach(WINDOWS[0] + (table - TABLES_AT)), Some(table));
            one.settle();
        }
    });
}

#[test]
fn a_split_block_goes_as_a_whole_too() {
    let window = WINDOWS[0];
    let everywhere = || (0..16).flat_map(|n| [window + (n << 21), window + (n << 21) + 0x12_3456]);
    let range = |va, len| Op::Range {
        asid: None,
        va,
        len,
    };
    for op in [
        Op::All,
        range(window + 5 * PAGE, PAGE),
        range(window + (5 << 21), PAGE),
    ] {
        with_a_split_block(|one, machine, link| {
            // What ARM still says stays.
            one.invalidate_here(op);
            assert_eq!(one.reach(window), Some(TABLES_AT));
            let block = machine.world().tables[&link];
            one.write_at(None, link, 0x3_0000_0401);
            one.invalidate_here(op);
            for va in everywhere() {
                assert_eq!(one.reach(va), None, "{op:?}, {va:#x}");
            }
            one.write_at(None, link, block);
        });
        with_a_split_block(|one, _, _| {
            one.shadow.invalidate(&one.on, op);
            one.shadow.finish(&one.on, 0);
            for va in everywhere() {
                assert_eq!(one.reach(va), None, "{op:?}, {va:#x}");
            }
        });
    }
}

#[test]
fn pages_where_a_split_block_was_replace_all_of_it() {
    with_a_split_block(|one, machine, link| {
        let window = WINDOWS[0];
        let mut w = machine.world();
        w.tables.insert(link, SPARE_TABLE | 3);
        w.tables.insert(SPARE_TABLE + 9 * 8, MEMORY | OPEN);
        drop(w);
        one.touch(window + 9 * PAGE);
        assert_eq!(one.reach(window + 9 * PAGE), Some(MEMORY));
        for va in [window, window + (1 << 21), window + (5 << 21)] {
            assert_eq!(one.reach(va), None);
        }
    });
}

#[test]
fn an_access_by_hand_to_two_pages_stops_keeping_both_however_many_were_written() {
    // How many were written before it since the last `TLBI`.
    for written in 0..18 {
        let (machine, shape) = machine(true, 60);
        let mut one = One::new(&machine, shape);
        // Entries on each of the four pages that a table takes.
        let tables = [NEAR, FAR, KERNEL, PRIVATE, 3 << 25];
        let pages: Vec<u64> = (tables.iter())
            .flat_map(|base| (0..4).map(move |n| base + n * 512 * PAGE))
            .collect();
        for &va in &pages {
            one.set(va, MEMORY | OPEN);
            one.touch(va);
        }
        one.settle();
        let at: Vec<u64> = {
            let w = machine.world();
            let at = pages.iter().map(|&va| w.guest.entry_of(0, va));
            at.collect()
        };
        let keepers = |at| machine.world().keepers(at);
        assert!(at.iter().all(|&at| keepers(at) == 1));
        for &at in &at[..written] {
            let shadow = &mut one.shadow;
            shadow.by_hand_with(&one.on, |shadow, h| shadow.writes(h, at));
            assert_eq!(keepers(at), 0);
        }
        let both = [at[18], at[19]];
        one.shadow.by_hand_with(&one.on, |shadow, h| {
            both.iter().for_each(|&at| shadow.writes(h, at));
            assert_eq!(both.map(keepers), [0; 2], "{written} before it");
        });
    }
}

#[test]
fn what_a_frame_was_compared_with_is_forgotten_when_it_becomes_another_table() {
    // All three have their entries in one table of ARM's, the last two on another page of it than the first.
    let [before, now, beside] = [0, 512, 512 + 128].map(|n| KERNEL + n * PAGE);
    for looks in 0..8 {
        let (machine, shape) = machine(true, 60);
        let mut one = One::new(&machine, shape);
        for va in [before, now, beside] {
            one.set(va, MEMORY | OPEN);
        }
        one.touch(before);
        one.settle();
        // Somebody asks for the second page, and at some time it is kept.
        one.touch(beside);
        for _ in 0..looks {
            one.look();
        }
        // The frame that the first had is the next one to be a table of the last level.
        one.shadow.drop_all(&one.on);
        one.touch(now);
        one.write(None, now, (MEMORY + PAGE) | OPEN);
        one.look();
        assert_eq!(one.reach(now), None, "after {looks}");
    }
}

#[test]
fn a_look_at_a_part_of_a_table_does_not_speak_for_the_rest() {
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    // What lies in one cache line of ours is looked at together.
    let pages = [KERNEL, KERNEL + 8 * PAGE];
    for va in pages {
        one.set(va, MEMORY | OPEN);
        one.touch(va);
    }
    one.settle();
    one.write(Some(WINDOWS[2]), pages[0], 0);
    // The window is of the low half, so the page is kept again when the space is left, and nothing is compared then.
    one.enter(1);
    one.enter(0);
    one.invalidate_here(Op::Range {
        asid: None,
        va: pages[1],
        len: PAGE,
    });
    assert_eq!(one.reach(pages[1]), Some(MEMORY));
    one.look();
    assert_eq!(pages.map(|va| one.reach(va)), [None, Some(MEMORY)]);
}

#[test]
fn a_block_that_was_written_whole_for_want_of_a_frame_is_kept_again() {
    // With some number of tables there is no frame left for the block's pages.
    for tables in 0..14 {
        let (machine, shape) = machine(true, 16);
        let mut one = One::new(&machine, shape);
        for n in 0..tables {
            one.set(NEAR + (n << 21), MEMORY | OPEN);
        }
        one.set(KERNEL, MEMORY | OPEN);
        one.touch(KERNEL);
        one.settle();
        for round in 0..3 {
            for n in 0..tables {
                one.touch(NEAR + (n << 21));
            }
            one.write(Some(WINDOWS[0]), KERNEL, MEMORY | OPEN);
            one.touch(KERNEL);
            one.settle();
            one.write(Some(WINDOWS[0]), KERNEL, 0);
            one.look();
            let how = format!("{tables} tables, round {round}");
            assert_eq!(one.reach(KERNEL), None, "{how}");
            one.set(KERNEL, MEMORY | OPEN);
        }
    }
}

/// A page that everyone may read and nobody may write, in one address space.
const LIBRARY: u64 = OPEN | 1 << 7 | NOT_GLOBAL;

/// Pages of [`COMMON`]: two in the same 2 MiB, but not beside each other, and others.
const LIBRARIES: [u64; 4] = [0, 5, 130, 700];

/// The first space has [`LIBRARIES`], and the second may have the same ones by its own entry above.
fn with_libraries<'a>(machine: &'a Machine, shape: Shape) -> One<'a> {
    let mut one = One::new(machine, shape);
    for n in LIBRARIES {
        one.set(COMMON + n * PAGE, (MEMORY + n * PAGE) | LIBRARY);
        one.touch(COMMON + n * PAGE);
    }
    one
}

/// Which of [`LIBRARIES`] are there without asking.
fn there(one: &One<'_>) -> [bool; 4] {
    LIBRARIES.map(|n| {
        let at = one.reach(COMMON + n * PAGE);
        assert!(at.is_none_or(|at| at == MEMORY + n * PAGE), "{n}: {at:x?}");
        at.is_some()
    })
}

/// Where a space's entry is that leads to the table of [`COMMON`].
fn link_of(machine: &Machine, space: u64) -> u64 {
    let w = machine.world();
    let near = w.guest.table_above(space as usize, NEAR);
    near + (COMMON >> 25) * 8
}

#[test]
fn one_fault_brings_what_another_space_has_of_the_same_table() {
    for tags in [false, true] {
        let (machine, shape) = machine(tags, 60);
        let mut one = with_libraries(&machine, shape);
        // One that may be written, and one for all spaces, which has a table apart.
        for (n, more) in [(300, OPEN | NOT_GLOBAL), (400, OPEN | 1 << 7)] {
            one.set(COMMON + n * PAGE, (MEMORY + n * PAGE) | more);
            one.touch(COMMON + n * PAGE);
        }
        one.enter(1);
        assert_eq!(there(&one), [false; 4]);
        one.touch(COMMON);
        assert_eq!(there(&one), [true; 4]);
        for n in [300, 400] {
            assert_eq!(one.reach(COMMON + n * PAGE), None, "{n}");
        }
        one.set(COMMON + 500 * PAGE, (MEMORY + 500 * PAGE) | OPEN | 1 << 7);
        one.touch(COMMON + 500 * PAGE);
        assert_eq!(one.reach(COMMON + 400 * PAGE), Some(MEMORY + 400 * PAGE));
        // And one that comes later.
        one.set(COMMON + 9 * PAGE, (MEMORY + 9 * PAGE) | LIBRARY);
        one.touch(COMMON + 9 * PAGE);
        one.enter(0);
        assert_eq!(one.reach(COMMON + 9 * PAGE), Some(MEMORY + 9 * PAGE));
        assert_eq!(there(&one), [true; 4]);
    }
}

#[test]
fn a_global_page_goes_from_all_spaces_with_a_tlbi_for_one() {
    let global = OPEN | 1 << 7;
    let [page, near, last] = [400, 401, 402].map(|n| COMMON + n * PAGE);
    // The two spaces have the pages in common, or each in a table of its own, for a page that may be written.
    for own in [None, Some(OPEN), Some(OPEN | NOT_GLOBAL)] {
        // Which space is in use, and the ASID that the `TLBI` names. The third space and ASID have nothing to do with it.
        for (inside, asid) in [0, 1, 3]
            .into_iter()
            .flat_map(|n| (1..4).map(move |m| (n, m)))
        {
            for len in [PAGE, 1 << 25] {
                let (machine, shape) = machine(true, 60);
                let mut one = with_libraries(&machine, shape);
                one.set(page, (MEMORY + 400 * PAGE) | global);
                one.set(near, (MEMORY + 401 * PAGE) | global);
                for space in [0, 1] {
                    one.enter(space);
                    one.touch(page);
                    one.touch(near);
                    if let Some(bits) = own {
                        one.set(last, (MEMORY + 402 * PAGE) | bits);
                        one.touch(last);
                    }
                }
                one.enter(inside);
                let at = machine.world().guest.entry_of(0, page);
                machine.world().tables.insert(at, 0);
                one.invalidate(Some(asid), page & !(len - 1), len);
                for space in [0, 1, 0] {
                    one.enter(space);
                    let how = format!("{own:x?} {inside} {asid} {len:#x} {space}");
                    assert_eq!(one.reach(page), None, "{how}");
                    one.touch(near);
                    assert_eq!(one.reach(page), None, "{how}");
                }
            }
        }
    }
}

/// Two spaces have one table at addresses of their own, with a global page and another. A `TLBI` for the global one names the
/// address in one of them, and an ASID that is neither's.
#[test]
fn a_global_page_is_known_at_each_address_that_its_table_is_at() {
    let global = OPEN | 1 << 7;
    // In which order the first space asks for the two, and the second one, which may ask for the other alone.
    for (first, second) in [
        ([1, 0], &[0][..]),
        ([0, 1], &[0]),
        ([1, 0], &[0, 1]),
        ([0, 1], &[1, 0]),
        ([1, 0], &[1]),
    ] {
        for later in [false, true] {
            let (machine, shape) = machine(true, 60);
            let mut one = One::new(&machine, shape);
            one.set(COMMON, MEMORY | LIBRARY);
            one.set(COMMON + PAGE, (MEMORY + PAGE) | global);
            // The second one has it 32 MiB further on.
            let other = COMMON + (1 << 25);
            let table = machine.world().guest.entry_of(0, COMMON) & !(PAGE - 1);
            let link = link_of(&machine, 1) + 8;
            machine.world().tables.insert(link, table | 3);
            if !later {
                first.iter().for_each(|n| one.touch(COMMON + n * PAGE));
            }
            one.enter(1);
            second.iter().for_each(|n| one.touch(other + n * PAGE));
            if later {
                one.enter(0);
                first.iter().for_each(|n| one.touch(COMMON + n * PAGE));
                one.enter(1);
            }
            for (space, va) in [(1, other), (0, COMMON)] {
                machine.world().tables.insert(table + 8, 0);
                one.invalidate(Some(3), va + PAGE, PAGE);
                one.enter(space);
                assert_eq!(one.reach(va + PAGE), None, "{first:?} {second:?} {later}");
            }
        }
    }
}

#[test]
fn a_tlbi_for_all_libraries_takes_only_what_has_changed() {
    for (inside, asid, change) in [
        (0, Some(1), false),
        (0, Some(2), true),
        (1, Some(1), true),
        (1, Some(3), false),
        (1, None, true),
    ] {
        let (machine, shape) = machine(true, 60);
        let mut one = with_libraries(&machine, shape);
        let pages = [400, 401].map(|n| (COMMON + n * PAGE, MEMORY + n * PAGE));
        for (va, pa) in pages {
            one.set(va, pa | OPEN | 1 << 7);
            one.touch(va);
        }
        one.enter(1);
        one.touch(COMMON);
        one.touch(pages[0].0);
        one.enter(inside);
        if change {
            one.set(pages[0].0, 0);
        }
        one.invalidate(asid, COMMON, 1 << 31);
        for space in [inside, 1 - inside, inside] {
            one.enter(space);
            let how = format!("{inside} {asid:?} {space}");
            assert_eq!(there(&one), [true; 4], "{how}");
            let first = (!change).then_some(pages[0].1);
            assert_eq!(
                pages.map(|(va, _)| one.reach(va)),
                [first, Some(pages[1].1)],
                "{how}"
            );
        }
    }
}

/// Nobody can write ARM's table unseen, then somebody does, and then nobody can again. A space that was away meanwhile sees that by
/// the count alone.
#[test]
fn a_library_that_was_written_between_two_quiet_times_is_compared() {
    for way in [None, Some(WINDOWS[0])] {
        let (machine, shape) = machine(true, 60);
        let mut one = with_libraries(&machine, shape);
        // It reads how a program gets to the table, and none of the entries there.
        assert!(one.settle() < LIBRARIES.len() as u64);
        let kept = machine.world().kept();
        one.enter(1);
        let page = COMMON + LIBRARIES[1] * PAGE;
        one.write(way, page, 0);
        assert_ne!(machine.world().kept(), kept, "{way:x?}");
        one.invalidate(Some(2), COMMON, 1 << 25);
        one.settle();
        // The tables that the kernel writes by may be kept as well by now.
        assert!(machine.world().kept()[0] >= kept[0], "{way:x?}");
        one.enter(0);
        assert_eq!(there(&one), [true, false, true, true], "{way:x?}");
    }
}

#[test]
fn who_gets_to_the_same_table_with_other_rights_has_nothing_of_it() {
    // PXNTable, UXNTable, and the two of APTable.
    for right in 59..63 {
        let (machine, shape) = machine(true, 60);
        let mut one = with_libraries(&machine, shape);
        let link = link_of(&machine, 1);
        let old = machine.world().tables[&link];
        machine.world().tables.insert(link, old | 1 << right);
        one.enter(1);
        one.touch(COMMON);
        assert_eq!(there(&one), [true, false, false, false], "bit {right}");
        let by_program = machine.world().translate(0, COMMON, false, true, false);
        assert_eq!(by_program.is_some(), right != 61, "bit {right}");
        one.enter(0);
        assert_eq!(there(&one), [true; 4], "bit {right}");
    }
}

#[test]
fn a_page_that_is_gone_does_not_come_back_by_what_another_space_has() {
    // The space that is told, whether it is in use, and the page that the `TLBI` names.
    for (told, inside, all) in [
        (0, true, false),
        (0, false, false),
        (1, true, false),
        (1, false, false),
        (0, true, true),
        (1, false, true),
    ] {
        let (machine, shape) = machine(true, 60);
        let mut one = with_libraries(&machine, shape);
        one.enter(1);
        one.touch(COMMON);
        one.enter(if inside { told } else { 1 - told });
        one.set(COMMON + 5 * PAGE, 0);
        let asid = (!all).then_some([1, 2][told]);
        one.invalidate(asid, COMMON + 5 * PAGE, PAGE);
        one.enter(told);
        assert_eq!(one.reach(COMMON + 5 * PAGE), None);
        one.touch(COMMON);
        assert_eq!(there(&one), [true, false, true, true]);
        // The other one may have it until it is told, and not longer.
        one.enter(1 - told);
        if all {
            assert_eq!(one.reach(COMMON + 5 * PAGE), None);
        }
        one.invalidate(Some([2, 1][told]), COMMON + 5 * PAGE, PAGE);
        assert_eq!(one.reach(COMMON + 5 * PAGE), None);
        one.touch(COMMON);
        assert_eq!(there(&one), [true, false, true, true]);
    }
}

#[test]
fn a_space_that_leads_elsewhere_gets_nothing_new_of_the_table_it_had() {
    for (inside, asid) in [
        (true, None),
        (true, Some(2)),
        (false, None),
        (false, Some(2)),
    ] {
        let (machine, shape) = machine(true, 60);
        let mut one = with_libraries(&machine, shape);
        // All pages but one go.
        for n in &LIBRARIES[1..] {
            one.set(COMMON + n * PAGE, 0);
            one.invalidate(None, COMMON + n * PAGE, PAGE);
        }
        one.touch(COMMON);
        one.enter(1);
        one.touch(COMMON);
        assert_eq!(there(&one), [true, false, false, false]);
        if !inside {
            one.enter(0);
        }
        // The second space gets another table, and the `TLBI` is for the one page that it had by the old one.
        let link = link_of(&machine, 1);
        machine.world().tables.insert(link, SPARE_TABLE | 3);
        one.invalidate(asid, COMMON, PAGE);
        one.enter(0);
        for n in LIBRARIES {
            one.set(COMMON + n * PAGE, (MEMORY + n * PAGE) | LIBRARY);
            one.touch(COMMON + n * PAGE);
        }
        one.enter(1);
        assert_eq!(there(&one), [false; 4], "{inside}, {asid:?}");
    }
}

#[test]
fn a_tlbi_for_this_cpu_takes_a_table_that_a_space_no_longer_leads_to() {
    for inside in [true, false] {
        let (machine, shape) = machine(true, 60);
        let mut one = with_libraries(&machine, shape);
        one.enter(1);
        one.touch(COMMON);
        let link = link_of(&machine, 1);
        machine.world().tables.insert(link, 0);
        if !inside {
            one.enter(0);
        }
        // Of a page in another 2 MiB of the table.
        one.invalidate_here(Op::Range {
            asid: Some(2),
            va: COMMON + 1500 * PAGE,
            len: PAGE,
        });
        one.enter(1);
        assert_eq!(there(&one), [false; 4], "{inside}");
        one.enter(0);
        assert_eq!(there(&one), [true; 4], "{inside}");
    }
}

#[test]
fn what_one_space_finds_gone_from_a_table_is_in_no_others_tlb() {
    let (machine, shape) = machine(true, 60);
    let mut one = with_libraries(&machine, shape);
    one.enter(1);
    one.touch(COMMON);
    assert_eq!(there(&one), [true; 4]);
    one.enter(0);
    one.set(COMMON + 5 * PAGE, 0);
    one.look();
    assert_eq!(there(&one), [true, false, true, true]);
    // Another CPU asks this one only for what its tables have.
    one.enter(1);
    assert_eq!(there(&one), [true, false, true, true]);
}

#[test]
fn a_page_that_may_be_written_leaves_the_others_their_table() {
    let (machine, shape) = machine(true, 60);
    let mut one = with_libraries(&machine, shape);
    one.enter(1);
    one.touch(COMMON);
    one.set(COMMON + 9 * PAGE, (MEMORY + 9 * PAGE) | OPEN | NOT_GLOBAL);
    one.touch(COMMON + 9 * PAGE);
    assert_eq!(there(&one), [true; 4]);
    one.enter(0);
    assert_eq!(one.reach(COMMON + 9 * PAGE), None);
    assert_eq!(there(&one), [true; 4]);
    // That table is the second one's own now: a `TLBI` for a page takes that, and nothing from those still in common.
    one.enter(1);
    for page in [5, 700] {
        one.invalidate(Some(2), COMMON + page * PAGE, PAGE);
    }
    assert_eq!(there(&one), [true, false, true, true]);
}

#[test]
fn tables_in_common_go_when_frames_run_out_and_no_set_leads_there() {
    let (machine, shape) = machine(true, 16);
    let mut one = with_libraries(&machine, shape);
    for round in 0..40u64 {
        let space = [0, 1, 3][round as usize % 3];
        one.enter(space);
        for n in LIBRARIES {
            one.set(COMMON + n * PAGE, (MEMORY + n * PAGE) | LIBRARY);
            one.touch(COMMON + n * PAGE);
        }
        assert_eq!(there(&one), [true; 4], "round {round}");
        for va in [NEAR, FAR] {
            one.set(va, (MEMORY + round * PAGE) | OPEN | NOT_GLOBAL);
            one.invalidate(None, va, PAGE);
            one.touch(va);
            assert_eq!(one.reach(va), Some(MEMORY + round * PAGE), "round {round}");
        }
    }
}

#[test]
fn a_table_that_is_for_more_than_a_tlbi_looks_through_is_no_ones_but_the_sets() {
    // With pages of 64 KiB, one of ARM's tables is for 512 MiB.
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    let [first, middle, last] = [0xd_0000, 0xe_0000, 0xf_0000].map(|at| TABLES_AT + at);
    let page = |n: u64| n << 16;
    {
        let mut w = machine.world();
        w.tables.insert(first, middle | 3);
        w.tables.insert(middle, last | 3);
        for n in [0, 100] {
            w.tables.insert(last + n * 8, (MEMORY + page(n)) | LIBRARY);
        }
    }
    for asid in [7u16, 8] {
        let registers = Registers {
            sctlr: 1,
            tcr: 17 | 17 << 16 | 1 << 14 | 1 << 30 | 5 << 32 | 1 << 36,
            ttbr0: first | u64::from(asid) << 48,
            ttbr1: 0,
            mair: 0x04ff,
            pa_bits: 38,
        };
        let regime = Regime::new(&registers).unwrap();
        let key = Key { asid, table: first };
        assert_eq!(one.shadow.enter(&one.on, &regime, key), Ok(()));
        for n in [0, 100] {
            assert_eq!(one.reach(page(n)), None, "{asid}: {n}");
            let filled = one
                .shadow
                .fill(&one.on, &regime, page(n), Access::Read, false, false);
            assert_eq!(filled, Ok(Filled::Mapped));
            assert_eq!(one.reach(page(n)), Some(MEMORY + page(n)));
        }
    }
}

/// Some of these are looked for in the place of the first.
#[test]
fn two_tables_that_are_looked_for_in_the_same_place_are_not_mixed_up() {
    for other in 1..26 {
        let tables = [36, 36 + other].map(|n| TABLES_AT + n * PAGE);
        let (machine, shape) = machine(true, 60);
        let mut one = One::new(&machine, shape);
        let pages = [MEMORY, MEMORY + 20 * PAGE];
        for (space, table) in tables.into_iter().enumerate() {
            let link = link_of(&machine, space as u64);
            let mut w = machine.world();
            w.tables.insert(link, table | 3);
            for n in [0, 5] {
                let entry = (pages[space] + n * PAGE) | LIBRARY;
                w.tables.insert(table + n * 8, entry);
            }
        }
        for round in 0..3 {
            for (space, page) in pages.into_iter().enumerate() {
                one.enter(space);
                let left = one.reach(COMMON);
                assert!(left.is_none_or(|at| at == page), "{other}, round {round}");
                for n in [0, 5] {
                    one.touch(COMMON + n * PAGE);
                    assert_eq!(one.reach(COMMON + n * PAGE), Some(page + n * PAGE));
                }
            }
        }
    }
}

/// The same table, by ways with other rights, in turns: neither space may do what only the other's way lets it.
#[test]
fn two_ways_to_one_table_take_turns_and_keep_their_rights() {
    // One that all may read, one that the kernel alone may write, and one that all may.
    let pages = [LIBRARY, OPEN & !0x40 | NOT_GLOBAL, OPEN | NOT_GLOBAL];
    // The two of APTable: nothing for EL0, and no stores.
    for right in [61, 62] {
        let (machine, shape) = machine(true, 60);
        let mut one = One::new(&machine, shape);
        for (n, bits) in (0..).zip(pages) {
            one.set(COMMON + n * PAGE, (MEMORY + n * PAGE) | bits);
        }
        let link = link_of(&machine, 1);
        let old = machine.world().tables[&link];
        machine.world().tables.insert(link, old | 1 << right);
        for round in 0..3 {
            for (space, n) in [0, 1]
                .into_iter()
                .flat_map(|space| (0..3).map(move |n| (space, n)))
            {
                one.enter(space);
                let va = COMMON + n * PAGE;
                let is_limited = |bit| space == 1 && right == bit;
                let (user, write) = (n != 1 && !is_limited(61), n != 0 && !is_limited(62));
                let may = |user, write| {
                    let mut w = machine.world();
                    w.translate(0, va, write, user, true).is_some()
                };
                let look = || {
                    let how = format!("bit {right}, round {round}, space {space}, page {n}");
                    assert!(user || !may(true, false), "{how}: EL0 reads");
                    assert!(write || !may(false, true), "{how}: EL1 writes");
                    assert!(user && write || !may(true, true), "{how}: EL0 writes");
                };
                look();
                one.touch(va);
                look();
            }
        }
    }
}

#[test]
fn tables_that_come_and_go_in_common_are_never_the_wrong_ones() {
    const TABLES: u64 = 20;
    for (seed, frames) in [(1, 20), (2, 24), (3, 30), (4, 40), (5, 90)] {
        let (machine, shape) = machine(seed % 2 == 0, frames);
        let mut one = One::new(&machine, shape);
        let table = |n: u64| TABLES_AT + (40 + n) * PAGE;
        let page = |n: u64, at: u64| MEMORY + (n * 2048 + at) * PAGE;
        for n in 0..TABLES {
            for at in [0, 5, 700] {
                let entry = page(n, at) | LIBRARY;
                machine.world().tables.insert(table(n) + at * 8, entry);
            }
        }
        let mut random = Random(seed);
        // What each of three spaces has at each of four places of 32 MiB.
        let spaces = [(0, 1), (1, 2), (3, 3)];
        let mut has = [[0; 4]; 3];
        let (mut brought, mut asked) = (0, 0);
        for round in 0..3000 {
            // Each round is a run of its own, as far as it matters how long one takes.
            machine.world().steps = 0;
            let which = random.below(3);
            let (space, asid) = spaces[which];
            let place = random.below(4);
            let to = random.below(TABLES as usize) as u64;
            if has[which][place] == 0 || random.one_in(6) {
                has[which][place] = to + 1;
                let link = link_of(&machine, space as u64) + place as u64 * 8;
                machine.world().tables.insert(link, table(to) | 3);
                let va = COMMON + ((place as u64) << 25);
                one.invalidate((!random.one_in(4)).then_some(asid), va, PAGE);
            }
            one.enter(space);
            for (place, n) in has[which].into_iter().enumerate() {
                for at in [0, 5, 700] {
                    let va = COMMON + ((place as u64) << 25) + at * PAGE;
                    let right = n.checked_sub(1).map(|n| page(n, at));
                    let there = one.reach(va);
                    assert!(there.is_none() || there == right, "round {round}");
                    brought += usize::from(there.is_some());
                }
            }
            let va = COMMON + ((place as u64) << 25);
            for at in [0, 5, 700] {
                asked += usize::from(one.reach(va + at * PAGE).is_none());
                one.touch(va + at * PAGE);
                assert_eq!(
                    one.reach(va + at * PAGE),
                    Some(page(has[which][place] - 1, at))
                );
            }
        }
        assert!(
            brought > 3000 && asked > 100,
            "{frames}: {brought}, {asked}"
        );
    }
}

/// A space comes back whose tables in common were freed meanwhile, and are now for the kernel's half. If it looked through them for
/// what may write, it would take that from the kernel's entries, and nobody would tell the TLB.
#[test]
fn a_space_that_comes_back_does_nothing_to_tables_that_are_others_by_now() {
    let (machine, shape) = machine(true, 80);
    let mut one = One::new(&machine, shape);
    one.touch_kernel();
    let libraries =
        || (0..3).flat_map(|n| (0..16).map(move |piece| COMMON + (n << 25) + (piece << 21)));
    for n in 0..3 {
        let table = TABLES_AT + (40 + n) * PAGE;
        for space in [0, 1] {
            let link = link_of(&machine, space) + n * 8;
            machine.world().tables.insert(link, table | 3);
        }
        for piece in 0..16 {
            let entry = (MEMORY + (n * 16 + piece) * PAGE) | LIBRARY;
            let at = table + piece * 128 * 8;
            machine.world().tables.insert(at, entry);
        }
    }
    libraries().for_each(|va| one.touch(va));
    one.enter(1);
    for n in 0..3 {
        one.touch(COMMON + (n << 25));
    }
    assert!(libraries().all(|va| one.reach(va).is_some()));
    // Another space, with pages that this vCPU is to keep only from now on.
    one.enter(0);
    one.settle();
    // It loses its tables, so nobody but the first has these any more, and it needs room for others.
    one.shadow.invalidate(&one.on, Op::Space(1));
    one.shadow.finish(&one.on, 0);
    for va in [NEAR, FAR] {
        for piece in 0..16 {
            let va = va + (piece << 21);
            one.set(va, (MEMORY + piece * PAGE) | OPEN | NOT_GLOBAL);
            one.touch(va);
        }
    }
    // The next `TLBI` of all brings no more pages to keep, for which the whole TLB would be emptied.
    one.look();
    let kept = machine.world().kept();
    // The kernel writes to a page of ARM's tables by many of its own.
    let table = machine.world().guest.entry_of(0, KERNEL) & !(PAGE - 1);
    let writes = |va| {
        machine
            .world()
            .translate(0, va, true, false, true)
            .is_some()
    };
    let windows = || (1..13).map(|piece| KERNEL + (piece << 21));
    for va in windows() {
        one.set(va, table | OPEN);
        let regime = machine.world().guest.spaces[0].regime;
        let filled = one
            .shadow
            .fill(&one.on, &regime, va, Access::Write, false, false);
        assert_eq!(filled, Ok(Filled::Mapped));
        assert!(writes(va), "{va:#x}");
    }
    assert_ne!(machine.world().kept(), kept);
    one.enter(1);
    one.look();
    assert_eq!(machine.world().kept()[0], kept[0]);
    for va in windows() {
        assert!(
            !writes(va),
            "{va:#x}: a store to a table goes through unseen"
        );
    }
}

/// There are more tables that nobody has than are looked at at once. One of the rest is taken over before their turn comes.
/// A page in each 2 MiB of six tables of libraries, which the first two spaces have: `place(table, piece)` is where.
const MANY: [(u64, u64); 96] = {
    let mut all = [(0, 0); 96];
    let mut n = 0;
    while n < 96 {
        all[n] = (n as u64 / 16, n as u64 % 16);
        n += 1;
    }
    all
};

const fn place((table, piece): (u64, u64)) -> u64 {
    COMMON + (table << 25) + (piece << 21)
}

const fn page((table, piece): (u64, u64)) -> u64 {
    MEMORY + (table * 16 + piece) * PAGE
}

fn make_many(machine: &Machine) {
    for n in 0..6 {
        for space in [0, 1] {
            let link = link_of(machine, space) + n * 8;
            let table = TABLES_AT + (40 + n) * PAGE;
            machine.world().tables.insert(link, table | 3);
        }
    }
    for (table, piece) in MANY {
        let word = TABLES_AT + (40 + table) * PAGE + piece * 128 * 8;
        let entry = page((table, piece)) | LIBRARY;
        machine.world().tables.insert(word, entry);
    }
}

/// The space gets 32 tables with pages of its own.
fn fill_own(one: &mut One<'_>, space: usize) {
    one.enter(space);
    for piece in 0..16 {
        for va in [NEAR, FAR] {
            let page = page((100 + space as u64, piece)) | OPEN | NOT_GLOBAL;
            one.set(va + (piece << 21), page);
            one.touch(va + (piece << 21));
        }
    }
}

/// No page of the many leads elsewhere. How many of them are there.
fn right(one: &One<'_>) -> usize {
    let there = |at| {
        let reached = one.reach(place(at));
        assert!(reached.is_none_or(|pa| pa == page(at)), "{at:?}");
        reached.is_some()
    };
    MANY.into_iter().filter(|&at| there(at)).count()
}

#[test]
fn a_table_that_is_of_use_again_is_not_freed() {
    let (machine, shape) = machine(true, 130);
    let mut one = One::new(&machine, shape);
    make_many(&machine);
    MANY.iter().for_each(|&at| one.touch(place(at)));
    one.enter(1);
    (0..6).for_each(|n| one.touch(place((n, 0))));
    one.enter(0);
    // The first one's tables are freed, but for those that the other has as well.
    one.shadow.invalidate(&one.on, Op::Space(1));
    one.shadow.finish(&one.on, 0);
    fill_own(&mut one, 0);
    (0..6).for_each(|n| one.touch(place((n, 0))));
    assert!(right(&one) > 6);
    // The others need the frames of the rest.
    for space in [3, 1, 3] {
        fill_own(&mut one, space);
        one.enter(0);
        right(&one);
    }
}

#[test]
fn the_space_in_use_leaves_the_tables_that_are_freed() {
    let (machine, shape) = machine(true, 130);
    let mut one = One::new(&machine, shape);
    make_many(&machine);
    MANY.iter().for_each(|&at| one.touch(place(at)));
    one.enter(1);
    (0..6).for_each(|n| one.touch(place((n, 0))));
    assert_eq!(right(&one), MANY.len());
    // These need the frames of the first space, which has no more to give than what it had alone, and then those of some tables
    // that both have had. Nobody goes to another space meanwhile.
    fill_own(&mut one, 1);
    assert!(right(&one) < MANY.len());
}

/// The kernel's half is in all spaces, and the CPU remembers the way to its tables for each by itself.
#[test]
fn a_block_in_place_of_a_table_of_the_kernels_is_seen_by_all_spaces() {
    const BLOCK: u64 = 0x3_0000_0000;
    for seed in 0..60 {
        let (machine, shape) = machine_of(seed, true, 60, 1);
        let mut one = One::new(&machine, shape);
        one.touch_kernel();
        one.reach(KERNEL);
        one.enter(1);
        let table = machine.world().guest.table_above(0, KERNEL);
        let link = table + (KERNEL >> 25 & 2047) * 8;
        machine.world().tables.insert(link, BLOCK | 0x441);
        one.touch(KERNEL + 5 * PAGE);
        one.invalidate(None, KERNEL, 1 << 25);
        one.enter(0);
        let there = one.reach(KERNEL);
        assert!(
            there.is_none_or(|pa| pa == BLOCK),
            "seed {seed}: {there:x?}"
        );
    }
}

/// A CPU may go by the pointers to tables that it has read before, and here it does so in some of the runs.
#[test]
fn a_cpu_does_not_go_by_the_way_to_a_table_that_its_space_has_left() {
    for seed in 0..60 {
        let (machine, shape) = machine_of(seed, true, 60, 1);
        let mut one = with_libraries(&machine, shape);
        one.enter(1);
        LIBRARIES.iter().for_each(|n| one.touch(COMMON + n * PAGE));
        // Each fault has the CPU forget all ways. So the last one was for a page of the same table.
        one.touch(COMMON);
        // Now it has a table of its own in place of that one.
        let own = COMMON + 9 * PAGE;
        one.set(own, (MEMORY + 9 * PAGE) | OPEN | NOT_GLOBAL);
        assert_eq!(one.fill(own), Ok(Filled::Mapped));
        assert_eq!(one.reach(own), Some(MEMORY + 9 * PAGE), "seed {seed}");
    }
}

#[test]
fn after_a_tlbi_for_much_one_fault_brings_what_has_not_changed() {
    for (asid, inside) in [
        (Some(1), true),
        (None, true),
        (Some(1), false),
        (None, false),
    ] {
        let (machine, shape) = machine(true, 60);
        let mut one = One::new(&machine, shape);
        for (n, more) in [(0, 0), (5, 0), (9, 1 << 7), (700, 1 << 7)] {
            one.set(
                NEAR + n * PAGE,
                (MEMORY + n * PAGE) | OPEN | NOT_GLOBAL | more,
            );
            one.touch(NEAR + n * PAGE);
        }
        one.set(NEAR + 5 * PAGE, (MEMORY + 6 * PAGE) | OPEN | NOT_GLOBAL);
        if !inside {
            one.enter(1);
        }
        one.invalidate(asid, NEAR, 1 << 25);
        one.enter(0);
        // That one is in a table that others may have too, and is compared at once.
        assert_eq!(one.reach(NEAR + 700 * PAGE), Some(MEMORY + 700 * PAGE));
        for n in [0, 5, 9] {
            assert_eq!(one.reach(NEAR + n * PAGE), None, "{asid:?} {inside} {n}");
        }
        one.touch(NEAR);
        for (n, there) in [(5, false), (9, true), (700, true)] {
            let right = there.then_some(MEMORY + n * PAGE);
            assert_eq!(one.reach(NEAR + n * PAGE), right, "{asid:?} {inside} {n}");
        }
        // It is nobody else's.
        one.enter(1);
        assert_eq!(one.reach(NEAR), None);
        one.set(NEAR, (MEMORY + PAGE) | OPEN | NOT_GLOBAL);
        one.touch(NEAR);
        assert_eq!(one.reach(NEAR + 700 * PAGE), None);
    }
}

#[test]
fn a_table_that_was_away_does_not_write_unseen_when_it_is_back() {
    let (machine, shape) = machine(true, 60);
    let mut one = One::new(&machine, shape);
    one.touch_kernel();
    let table = machine.world().guest.entry_of(0, KERNEL) & !(PAGE - 1);
    one.set(NEAR, table | OPEN | NOT_GLOBAL);
    one.touch(NEAR);
    let writes = |va: u64| {
        let mut w = machine.world();
        w.translate(0, va, true, false, true).is_some()
    };
    assert!(writes(NEAR), "nobody keeps the table yet");
    one.invalidate(Some(1), NEAR, 1 << 25);
    // Now this CPU keeps the pages of ARM's tables.
    one.settle();
    assert!(machine.world().kept()[0] > 0);
    one.touch(NEAR);
    assert!(!writes(NEAR), "a store to the table goes through unseen");
}
