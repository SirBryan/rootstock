//! vCPUs that take pieces and give them back, in every order of their steps that has a few switches, and in random ones. Each has a TLB
//! that may take any entry of the table at any step, and loses them all by a flush alone.
//!
//! At each of a vCPU's own steps, all that is in any TLB has to be in the table still, as a piece in use or as one that waits: then no address
//! that somebody has now leads to what it was before.
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::boxed::Box;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::vec;
use std::vec::Vec;

use super::{ADDRESS, AWAY, Flushes, IN_TABLE, PRESENT, Pieces, TABLES};
use crate::frames::{FRAME, Frames};
use crate::lock::Lock;
use crate::orders::turns::{Choice, Ran, every, run, step};

/// Of the tables that are there from the start.
const PAGES: u64 = TABLES * IN_TABLE;

const CPUS: usize = 3;
/// Frames of the heap.
const HEAP: u64 = 6;
/// Pages that a TLB looks at: those of the first pieces.
const LOOKED_AT: u64 = 4;

fn reach(at: u64) -> *mut u8 {
    at as *mut u8
}

/// Memory for `frames` frames, and the address of the first.
fn memory(frames: u64) -> (Vec<u64>, u64) {
    let words = vec![0; ((frames + 1) * FRAME / 8) as usize];
    let at = (words.as_ptr() as u64).next_multiple_of(FRAME);
    (words, at)
}

#[derive(Clone, Copy, Debug)]
enum Do {
    /// Takes a piece of two pages, at the first address that is free, and gives it back.
    Use,
    /// Enters translated code, or wakes up.
    Pass,
    /// Uses pieces from now on. Until then nobody waits for it, but its TLB takes what it finds.
    Come,
    /// Uses none until it comes again. Its TLB still takes what it finds.
    Leave,
    /// Something is to be read there soon, thinks this vCPU, or that one: an NMI's handler reads as well.
    Look(usize),
}
use Do::{Come, Leave, Look, Pass, Use};

struct World {
    flushes: Flushes<CPUS>,
    heap: Lock<(Pieces, Frames)>,
    /// Page to frame.
    tlbs: [RefCell<BTreeMap<u64, u64>>; CPUS],
    has_come: [Cell<bool>; CPUS],
    tables: u64,
    /// What is done wrong.
    plant: Plant,
    /// The last vCPU was not there when somebody looked, by [`Plant::LooksFirst`].
    is_missed: Cell<bool>,
}

/// A fault that the histories have to find.
#[derive(Clone, Copy, PartialEq)]
enum Plant {
    None,
    /// The address is used one flush too early.
    Early,
    /// The last vCPU empties its TLB as it comes, and says only then that it is there.
    FlushesFirst,
    /// Whoever gives a piece back looks at whether the last vCPU is there, and only then takes the piece out of the table.
    LooksFirst,
}

impl World {
    fn entry(&self, page: u64) -> u64 {
        // SAFETY: a word of the tables' memory, all of whose accesses are atomic.
        unsafe { AtomicU64::from_ptr(reach(self.tables + page * 8).cast()).load(Relaxed) }
    }

    fn is_sound(&self) {
        let all = self.tlbs.iter().zip(&self.has_come).enumerate();
        for (cpu, (tlb, _)) in all.filter(|(_, (_, has_come))| has_come.get()) {
            for (&page, &frame) in &*tlb.borrow() {
                let entry = self.entry(page);
                let waits = entry != 0 && entry & PRESENT == 0;
                assert!(
                    waits || entry != 0 && entry & ADDRESS == frame,
                    "vCPU {cpu} reaches frame {frame:#x} by page {page}, which is {entry:#x}"
                );
            }
        }
    }

    fn look(&self, cpu: usize) {
        for page in 0..LOOKED_AT {
            step();
            let entry = self.entry(page);
            if entry & PRESENT != 0 {
                let mut tlb = self.tlbs[cpu].borrow_mut();
                tlb.entry(page).or_insert(entry & ADDRESS);
            }
        }
    }

    fn settle(&self, heap: &mut (Pieces, Frames)) {
        let (pieces, _) = heap;
        let before = pieces.asked.first;
        let number = pieces.number;
        let has_passed = |done: &AtomicU64| done.load(Relaxed) >= number;
        if self.is_missed.get() && self.flushes.done[..CPUS - 1].iter().all(has_passed) {
            // Without a wait for the last one.
            pieces.number = 0;
        }
        pieces.settle(&self.flushes, true, reach);
        if self.plant == Plant::Early && before == 0 && pieces.asked.first != 0 {
            pieces.number -= 1;
        }
        self.is_sound();
    }

    fn pass(&self, cpu: usize) {
        let flush = || self.tlbs[cpu].borrow_mut().clear();
        if self.flushes.pass(cpu, flush) {
            self.settle(&mut self.heap.lock());
        }
    }

    fn come(&self, cpu: usize) {
        let flush = || self.tlbs[cpu].borrow_mut().clear();
        if self.plant == Plant::FlushesFirst {
            flush();
            self.flushes.come(cpu, || ());
        } else {
            self.flushes.come(cpu, flush);
        }
        self.has_come[cpu].set(true);
        self.is_sound();
    }

    fn does(&self, cpu: usize, what: Do) {
        match what {
            Come => self.come(cpu),
            Use => {
                let first = {
                    let mut heap = self.heap.lock();
                    let (pieces, frames) = &mut *heap;
                    // Else the window is through only after thousands of them.
                    pieces.next = 0;
                    pieces.take(2, 0, frames, reach, |_, _| ())
                };
                self.is_sound();
                step();
                let Some(first) = first else {
                    return;
                };
                self.look(cpu);
                for page in first..first + 2 {
                    // By its TLB, if the page is there.
                    let frame = self.entry(page) & ADDRESS;
                    let by = self.tlbs[cpu].borrow().get(&page).copied();
                    assert_eq!(by.unwrap_or(frame), frame);
                }
                let mut heap = self.heap.lock();
                if self.plant == Plant::LooksFirst {
                    let is_away = self.flushes.done[CPUS - 1].load(Relaxed) == AWAY;
                    self.is_missed.set(is_away);
                }
                let (pieces, frames) = &mut *heap;
                pieces.give(first, 2, frames, reach);
                self.settle(&mut heap);
            }
            Pass => self.pass(cpu),
            Leave => {
                self.has_come[cpu].set(false);
                self.flushes.leave(cpu);
            }
            Look(cpu) => self.look(cpu),
        }
    }
}

fn went(does: [&[Do]; CPUS], plant: Plant, choice: Choice) -> Ran {
    let (_of_tables, tables) = memory(TABLES + 1);
    let (_of_heap, start) = memory(HEAP + 1);
    let end = start + (HEAP + 1) * FRAME;
    // SAFETY: the memory is new, and stays until the tasks are done.
    let frames = unsafe { Frames::new(start, end, reach) };
    // SAFETY: the same, and it is empty.
    let pieces = unsafe { Pieces::new(tables + TABLES * FRAME, tables, reach) };
    let world = World {
        flushes: Flushes::new(),
        heap: Lock::new((pieces, frames)),
        tlbs: Default::default(),
        has_come: Default::default(),
        tables,
        plant,
        is_missed: Cell::new(false),
    };
    let is_there = |cpu: &usize| {
        let first = does[*cpu].iter().find(|what| matches!(what, Come | Leave));
        !matches!(first, Some(Come))
    };
    (0..CPUS).filter(is_there).for_each(|cpu| world.come(cpu));
    let tasks = (0..).zip(does).map(|(cpu, list)| {
        let world = &world;
        let task = move || list.iter().for_each(|&what| world.does(cpu, what));
        Box::new(task) as Box<dyn FnOnce() + '_>
    });
    let ran = run(choice, false, tasks.collect());
    // Once more by each, twice as the last ones may have come after the others had been asked. Then nothing waits.
    for _ in 0..2 {
        world.settle(&mut world.heap.lock());
        (0..CPUS).for_each(|cpu| world.pass(cpu));
    }
    let heap = world.heap.lock();
    assert_eq!(
        (heap.0.used(), heap.0.waiting(), heap.1.left()),
        (0, 0, HEAP)
    );
    ran
}

/// Any of them may be asleep, or stopped by the host, for as long as the others get some way: that is up to the order. An NMI's reads come from the list
/// of another vCPU, at any step.
const HISTORIES: [[&[Do]; CPUS]; 6] = [
    [
        &[Use, Pass, Use, Pass],
        &[Look(1), Pass, Pass],
        &[Look(2), Look(0), Pass],
    ],
    [
        &[Use, Pass, Use, Look(2)],
        &[Pass, Look(1), Pass],
        &[Look(1), Pass, Look(1), Pass],
    ],
    [
        &[Use, Pass],
        &[Use, Pass, Use],
        &[Pass, Look(0), Look(1), Look(2), Pass],
    ],
    // One that sleeps all the time has what the first piece's addresses were.
    [&[Use, Pass, Use, Pass, Use], &[Pass, Pass], &[Look(2)]],
    // One that parks, is there again, and parks once more.
    [
        &[Use, Pass, Use, Pass, Use],
        &[Pass, Look(2), Pass],
        &[Look(2), Leave, Look(2), Come, Look(2), Leave, Come, Pass],
    ],
    // One that comes late.
    [
        &[Use, Pass, Use, Pass],
        &[Pass, Look(2), Pass],
        &[Look(2), Come, Look(2), Pass],
    ],
];

fn seeds(n: u64) -> impl Iterator<Item = Choice> {
    (0..n).map(|n| Choice::Seed {
        state: (n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
        one_in: [2, 5, 20][n as usize % 3],
        naps: [0, 50][n as usize / 3 % 2],
    })
}

#[test]
fn nobody_reaches_a_piece_by_what_its_address_was_before() {
    for does in HISTORIES {
        let orders = every(1, |picks| went(does, Plant::None, Choice::Given(picks)));
        std::println!("{orders} orders");
        seeds(3000).for_each(|choice| drop(went(does, Plant::None, choice)));
    }
}

fn is_seen(does: [&[Do]; CPUS], plant: Plant) -> bool {
    let goes_wrong = |choice| catch_unwind(AssertUnwindSafe(|| went(does, plant, choice))).is_err();
    seeds(3000).any(goes_wrong)
}

/// The test above sees it if an address is for somebody else one flush too early.
#[test]
fn one_flush_too_early_is_seen() {
    for does in HISTORIES {
        assert!(is_seen(does, Plant::Early), "{does:?}");
    }
}

/// And if a vCPU that comes and one that gives a piece back miss each other, as one of them has its two steps the wrong way round.
#[test]
fn either_wrong_order_as_a_vcpu_comes_is_seen() {
    let late = HISTORIES[HISTORIES.len() - 1];
    assert!(is_seen(late, Plant::FlushesFirst));
    assert!(is_seen(late, Plant::LooksFirst));
    // Where all are there from the start neither does any harm: it is the coming that is seen.
    assert!(!is_seen(HISTORIES[0], Plant::FlushesFirst));
    assert!(!is_seen(HISTORIES[0], Plant::LooksFirst));
}

/// One in use stays where it is, and what is given back is found again behind the last, up to the window's end.
#[test]
fn the_window_is_used_from_end_to_end() {
    let (_of_tables, tables) = memory(TABLES + 1);
    let (_of_heap, start) = memory(HEAP + 1);
    // SAFETY: the memory is new, and stays.
    let mut frames = unsafe { Frames::new(start, start + (HEAP + 1) * FRAME, reach) };
    // SAFETY: the same, and it is empty.
    let mut pieces = unsafe { Pieces::new(tables + TABLES * FRAME, tables, reach) };
    let flushes = Flushes::<1>::new();
    flushes.come(0, || ());
    let stays = pieces.take(1, 0, &mut frames, reach, |_, _| ());
    assert_eq!(stays, Some(0));
    let mut last = 0;
    for _ in 0..2 * PAGES / 3 {
        let first = pieces.take(3, 0, &mut frames, reach, |_, _| ()).unwrap();
        assert!(first != 0 && first + 3 <= PAGES);
        assert!(first == last + 1 || first == 1, "{first} behind {last}");
        last = first + 2;
        assert_eq!(pieces.take(3, 0, &mut frames, reach, |_, _| ()), None);
        pieces.give(first, 3, &mut frames, reach);
        pieces.settle(&flushes, true, reach);
        flushes.pass(0, || ());
        pieces.settle(&flushes, true, reach);
    }
    assert_eq!((pieces.used(), frames.left()), (1, HEAP - 1));
}

/// A vCPU that the host lets stand keeps addresses from the others, and no memory.
#[test]
fn frames_are_there_at_once_whoever_has_not_passed() {
    let (_of_tables, tables) = memory(TABLES + 1);
    let (_of_heap, start) = memory(HEAP + 1);
    // SAFETY: the memory is new, and stays.
    let mut frames = unsafe { Frames::new(start, start + (HEAP + 1) * FRAME, reach) };
    // SAFETY: the same, and it is empty.
    let mut pieces = unsafe { Pieces::new(tables + TABLES * FRAME, tables, reach) };
    let flushes = Flushes::<2>::new();
    (0..2).for_each(|cpu| flushes.come(cpu, || ()));
    for n in 0..PAGES / HEAP {
        assert_eq!(
            pieces.take(HEAP, 0, &mut frames, reach, |_, _| ()),
            Some(n * HEAP),
            "an address that waits"
        );
        assert_eq!(frames.left(), 0);
        pieces.give(n * HEAP, HEAP, &mut frames, reach);
        assert_eq!(frames.left(), HEAP);
        pieces.settle(&flushes, true, reach);
        flushes.pass(0, || ());
    }
    // Now they are out of addresses, until the other one has passed as well: once for the first piece, and once for all others.
    assert_eq!(pieces.take(HEAP, 0, &mut frames, reach, |_, _| ()), None);
    for _ in 0..2 {
        for cpu in 0..2 {
            flushes.pass(cpu, || ());
        }
        pieces.settle(&flushes, true, reach);
    }
    assert_eq!(pieces.waiting(), 0);
    assert!(
        pieces
            .take(HEAP, 0, &mut frames, reach, |_, _| ())
            .is_some()
    );
}

/// Whoever keeps large pieces, in a heap without blocks, may have all of its memory in them: the window grows, by a frame for 512.
#[test]
fn pieces_get_all_frames_that_there_are() {
    const ALL: u64 = 3 * TABLES * IN_TABLE;
    let (_of_tables, tables) = memory(TABLES + 1);
    let (_of_heap, start) = memory(ALL + 8);
    // SAFETY: the memory is new, and stays.
    let mut frames = unsafe { Frames::new(start, start + (ALL + 8) * FRAME, reach) };
    // SAFETY: the same, and it is empty.
    let mut pieces = unsafe { Pieces::new(tables + TABLES * FRAME, tables, reach) };
    let hung = Cell::new(TABLES);
    let hang = |n, _| assert_eq!(hung.replace(n + 1), n);
    let mut last = 0;
    while frames.left() > 36 {
        let first = pieces.take(36, 0, &mut frames, reach, hang).unwrap();
        assert_eq!(first, last, "a hole");
        last = first + 36;
    }
    assert_eq!(hung.get(), last.div_ceil(IN_TABLE));
    assert_eq!(pieces.used(), last);
    let at: Vec<u64> = (0..last).map(|page| pieces.frame(page, reach)).collect();
    let mut each = at.clone();
    each.sort_unstable();
    each.dedup();
    assert_eq!(each.len(), at.len(), "a frame that is there twice");
    // What is given back far behind the first tables is found again.
    let flushes = Flushes::<1>::new();
    flushes.come(0, || ());
    pieces.give(last - 36, 36, &mut frames, reach);
    pieces.settle(&flushes, true, reach);
    flushes.pass(0, || ());
    pieces.settle(&flushes, true, reach);
    assert_eq!(pieces.waiting(), 0);
    pieces.next = 0;
    assert_eq!(
        pieces.take(36, 0, &mut frames, reach, hang),
        Some(last - 36)
    );
}
