//! Much code that is seldom the same: functions of a kernel's shape, each called by name from one other, once in a round.
//!
//! An operating system's kernel spends its time in some megabytes of code, and comes back to most of it only after so much else
//! that it isn't in the first caches any more. What a call costs then is how many lines of code are on the way. A function
//! here puts registers away, loads something, has three ways out for what is rare, calls up to three others and returns: some
//! 32 instructions that run and 17 that don't. Together they are a tree, and a round goes once through all of it.
//!
//! A translator may have placed the code in the order in which it first ran, which is no kernel's order later on. So each function
//! has two trees that it is in, and the second is another order of the same code. And it may have placed what is rare
//! between the rest, if that ran as well.
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach};

/// The bytes from one function to the next.
const APART: u64 = 256;
const PAGE: u64 = Granule::K16.page();
/// Functions call so many others at most.
const CALLS: u64 = 3;

/// `add x1, x1, x2`, `eor x2, x2, x1, lsl #3`: each waits for the one before.
const WORK: [u32; 2] = [0x8b02_0021, 0xca01_0c42];
/// `stp x29, x30, [sp, #-32]!`, `mov x29, sp`, `stp x19, x20, [sp, #16]`, `add x13, x13, #1`
const ENTER: [u32; 4] = [0xa9be_7bfd, 0x9100_03fd, 0xa901_53f3, 0x9100_05ad];
/// `ldp x19, x20, [sp, #16]`, `ldp x29, x30, [sp], #32`, `ret`
const LEAVE: [u32; 3] = [0xa941_53f3, 0xa8c2_7bfd, 0xd65f_03c0];

/// What a function finds in the data, and does then: nothing rare, or the first, the second or the third rare thing.
const FINDS: [u64; 4] = [0x100, 0, 8, 0x70];
/// The words of data. A function reads the one of its number.
const WORDS: u64 = 512;

static SEED: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

fn random() -> u64 {
    let mut random = SEED.load(Relaxed);
    random ^= random << 13;
    random ^= random >> 7;
    random ^= random << 17;
    SEED.store(random, Relaxed);
    random
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Code that is being written.
struct Writer {
    at: u64,
}

impl Writer {
    fn put(&mut self, word: u32) {
        // SAFETY: in the functions' own pages.
        unsafe { (self.at as *mut u32).write_volatile(word) };
        self.at += 4;
    }

    fn all(&mut self, words: &[u32]) {
        words.iter().for_each(|&word| self.put(word));
    }

    fn work(&mut self, many: usize) {
        WORK.iter()
            .cycle()
            .take(many)
            .for_each(|&word| self.put(word));
    }

    /// Writes a branch at `at` that goes to where the writer is: `word` with the distance in words from bit 5 on, or from bit 0.
    fn lead(&self, at: u64, word: u32) {
        let mut branch = Writer { at };
        branch.put(word | branch.distance(self.at) << 5);
    }

    fn distance(&self, to: u64) -> u32 {
        (to.wrapping_sub(self.at).cast_signed() / 4) as u32
    }

    /// `b` or `bl`.
    fn go(&mut self, word: u32, to: u64) {
        self.put(word | self.distance(to) & 0x3ff_ffff);
    }
}

const B: u32 = 0x1400_0000;
const BL: u32 = 0x9400_0000;

/// Two trees of functions.
struct Trees {
    first: u64,
    count: u64,
    /// By the place in the tree, the number of the function.
    orders: [*mut u32; 2],
}

impl Trees {
    fn new(count: u64) -> Trees {
        let orders = [(); 2].map(|()| {
            let order = reach::<u32>(fresh((count * 4).div_ceil(PAGE)));
            for n in 0..count {
                // SAFETY: in the order's own pages.
                unsafe { order.wrapping_add(n as usize).write(n as u32) };
            }
            for n in (1..count).rev() {
                let other = random() % (n + 1);
                // SAFETY: as above.
                unsafe {
                    order
                        .wrapping_add(n as usize)
                        .swap(order.wrapping_add(other as usize))
                };
            }
            order
        });
        let first = reach::<u32>(fresh(count * APART / PAGE)) as u64;
        let trees = Trees {
            first,
            count,
            orders,
        };
        for tree in 0..2 {
            for place in 0..count {
                trees.write_calls(tree, place);
            }
        }
        for n in 0..count {
            trees.write_rest(n);
        }
        for line in (first..first + count * APART).step_by(64) {
            maintain!("dc cvau", line);
        }
        maintain!("ic ialluis");
        trees
    }

    /// Where a function begins: not all of them at the start of a line.
    fn function(&self, n: u64) -> u64 {
        self.first + n * APART + n % 4 * 12
    }

    /// The function at a place of a tree.
    fn at(&self, tree: usize, place: u64) -> u64 {
        // SAFETY: in the order's own pages.
        self.function(unsafe { self.orders[tree].wrapping_add(place as usize).read() }.into())
    }

    /// The calls of the function at a place, and the way to its end: 4 words.
    fn write_calls(&self, tree: usize, place: u64) {
        let mut to = Writer {
            at: self.at(tree, place) + CALLS_AT[tree],
        };
        for below in (0..CALLS).map(|n| place * CALLS + 1 + n) {
            if below < self.count {
                to.go(BL, self.at(tree, below));
            }
        }
        to.go(B, self.at(tree, place) + END_AT);
    }

    /// All but the calls.
    fn write_rest(&self, n: u64) {
        let start = self.function(n);
        let mut to = Writer { at: start };
        to.all(&ENTER);
        // ldr x19, [x14, #8 * number]
        to.put(0xf940_01d3 | ((n % WORDS) as u32) << 10);
        to.work(4);
        let mut rare = [0; 3];
        // cbz x19; tbnz w19, #3; cmp x19, #0x70 and b.eq
        const BRANCHES: [u32; 3] = [0xb400_0013, 0x3718_0013, 0x5400_0000];
        for (at, last) in rare.iter_mut().zip([false, false, true]) {
            if last {
                to.put(0xf101_c27f);
            }
            *at = to.at;
            to.put(0);
            to.work(3);
        }
        // tbnz w12, #0: to the calls of the second tree
        Writer {
            at: start + CALLS_AT[1],
        }
        .lead(to.at, 0x3700_000c);
        to.at += 4;
        assert!(to.at == start + CALLS_AT[0], "the calls are elsewhere");
        to.at = start + END_AT;
        to.work(3);
        to.all(&LEAVE);
        for (at, branch) in rare.into_iter().zip(BRANCHES) {
            to.lead(at, branch);
            to.work(4);
            to.go(B, at + 4);
        }
        assert!(to.at <= start + APART - 36, "a function is too long");
    }

    /// Goes through a tree. How many functions ran.
    fn round(&self, tree: usize, data: *const u64) -> u64 {
        let mut count = 0;
        // SAFETY: the functions change these registers, and keep to the stack.
        unsafe {
            asm!("blr {root}", root = in(reg) self.at(tree, 0), in("x12") tree, in("x14") data,
                inout("x1") 1_u64 => _, inout("x2") 2_u64 => _, inout("x13") count, out("x30") _)
        };
        count
    }
}

/// Where a function has the calls for each tree, and what it ends with.
const CALLS_AT: [u64; 2] = [4 * 23, 4 * 27];
const END_AT: u64 = 4 * 31;

/// Has the functions find what is rare one time in two, or never.
fn find(data: *mut u64, is_rare: bool) {
    for n in 0..WORDS {
        let find = random() % 6;
        let what = FINDS[if is_rare && find < 3 {
            find as usize + 1
        } else {
            0
        }];
        // SAFETY: in the data's own page.
        unsafe { data.wrapping_add(n as usize).write_volatile(what) };
    }
}

extern "C" fn main() {
    let data: *mut u64 = reach(fresh(1));
    for (count, names) in [
        (
            1024,
            [
                "1024 functions, in the order of their first run",
                "1024, in another order",
                "1024, with what is rare between them",
            ],
        ),
        (
            4096,
            [
                "4096 functions, in the order of their first run",
                "4096, in another order",
                "4096, with what is rare between them",
            ],
        ),
        (
            16384,
            [
                "16384 functions, in the order of their first run",
                "16384, in another order",
                "16384, with what is rare between them",
            ],
        ),
    ] {
        find(data, false);
        let trees = Trees::new(count);
        measure(names[0], &trees, 0, data);
        measure(names[1], &trees, 1, data);
        let trees = Trees::new(count);
        for tree in [0, 1, 0, 1] {
            find(data, true);
            trees.round(tree, data);
        }
        find(data, false);
        measure(names[2], &trees, 1, data);
    }
}

fn measure(name: &'static str, trees: &Trees, tree: usize, data: *const u64) {
    /// At least so many calls are one sample.
    const LEAST: u64 = 16384;
    let rounds = LEAST / trees.count;
    (0..12 * rounds).for_each(|_| {
        trees.round(tree, data);
    });
    let mut samples = Samples::begin(name);
    while !samples.is_full() {
        let since = now();
        let count: u64 = (0..rounds).map(|_| trees.round(tree, data)).sum();
        samples.add(now() - since, count);
        assert!(count == rounds * trees.count, "{count} functions ran");
    }
    samples.tell();
}
