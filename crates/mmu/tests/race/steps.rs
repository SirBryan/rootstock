//! `shadow` step by step on one CPU: what is seldom enough, or exact enough, to be spelled out.
use crate::arm::{Guest, MEMORY_ENDS, MEMORY_MOVED, SPARE_TABLE, Space};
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
fn a_tlbi_of_all_puts_off_the_kernels_tables_that_the_cpu_has_not_gone_by() {
    let (machine, shape) = machine(false, 40);
    let mut one = One::new(&machine, shape);
    let there = KERNEL + (1 << 21);
    let [used, same, goes] = [KERNEL, there, there + PAGE];
    let [moves, told] = [9, 17].map(|n| there + n * PAGE);
    for (n, va) in (0..).zip([used, same, goes, moves, told]) {
        one.set(va, (MEMORY + n * PAGE) | OPEN);
        one.touch(va);
    }
    one.invalidate_here(Op::All);
    assert!(one.reach(used).is_some());
    one.set(goes, 0);
    one.set(moves, (MEMORY + 7 * PAGE) | OPEN);
    one.invalidate_here(Op::All);
    assert_eq!(one.reach(used), Some(MEMORY));
    for va in [same, goes, moves, told] {
        assert_eq!(one.reach(va), None);
    }
    // Another vCPU's finds nothing to drop there now.
    one.set(told, 0);
    one.invalidate(None, told, PAGE);
    one.touch(same);
    assert_eq!(one.reach(same), Some(MEMORY + PAGE));
    for va in [goes, moves, told] {
        assert_eq!(one.reach(va), None);
    }
    one.touch(moves);
    assert_eq!(one.reach(moves), Some(MEMORY + 7 * PAGE));
}

#[test]
fn a_table_that_is_put_off_outlives_what_happens_meanwhile() {
    let there = KERNEL + (1 << 21);
    // Another vCPU's `TLBI`s, twice, a further one of this vCPU, other address spaces, more of them than there is room
    // for, and all tables given up.
    let meanwhile: [fn(&mut One<'_>, u64); 5] = [
        |one, va| {
            one.set(va, (MEMORY + 5 * PAGE) | OPEN);
            one.invalidate(None, va, PAGE);
            one.set(va, (MEMORY + 6 * PAGE) | OPEN);
            one.invalidate(None, va, PAGE);
        },
        |one, _| one.invalidate_here(Op::All),
        |one, _| [1, 0].into_iter().for_each(|space| one.enter(space)),
        |one, _| {
            for space in [1, 3, 0] {
                one.enter(space);
                for va in [NEAR, NEAR + (1 << 21), NEAR + (2 << 21), FAR] {
                    one.set(va, (MEMORY + 7 * PAGE) | OPEN | NOT_GLOBAL);
                    one.touch(va);
                }
            }
        },
        |one, _| {
            one.shadow.drop_all(&one.on);
            one.touch_kernel();
        },
    ];
    for (n, happens) in meanwhile.into_iter().enumerate() {
        let (machine, shape) = machine(true, 16);
        let mut one = One::new(&machine, shape);
        for page in [0, 9] {
            one.set(there + page * PAGE, (MEMORY + page * PAGE) | OPEN);
            one.touch(there + page * PAGE);
        }
        one.invalidate_here(Op::All);
        one.invalidate_here(Op::All);
        assert_eq!(one.reach(there), None);
        happens(&mut one, there);
        assert_eq!(one.reach(there), None, "{n}");
        // By another page of it, and then itself.
        one.touch(there + 9 * PAGE);
        let now = if n == 0 { MEMORY + 6 * PAGE } else { MEMORY };
        assert!([None, Some(now)].contains(&one.reach(there)), "{n}");
        one.touch(there);
        assert_eq!(one.reach(there), Some(now), "{n}");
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
            for others_after in [0, 1, 2, 70] {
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

#[test]
fn a_set_that_missed_many_tlbis_for_all_spaces_starts_empty() {
    let (machine, shape) = machine(true, 40);
    for missed in 60..70 {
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
