//! What systems hand messages on with, each as a whole: lists, locks, and threads that sleep until they are told.
//!
//! **A queue whose tail is swapped.** Who adds a node swaps the tail in one instruction and links the node afterwards, so for a moment the
//! list has a gap. One vCPU at a time takes the nodes. A word says who does, and who adds one to an empty list says so in that word: nobody
//! may give the role back without having seen that.
//!
//! **A port.** It has a lock and room for five messages. The sender hands its message to a receiver that sleeps, or puts it into the queue,
//! or sleeps until there is room, which it then has for sure. The receiver takes the first message, or sleeps until it is given one.
//!
//! **A lock** in one word, which has whose it is and whether somebody sleeps for it. **Semaphores** that count below zero, with a
//! number of wakes beside them. **A list with a count** beside its head, both changed at once, whose nodes come back at once. **Sums** by each form of
//! an atomic instruction. **Turns**, for which the others wait by `wfe`.
//!
//! Who sleeps does so in a small kernel: it compares the word once more behind a lock of its own, and waits for an interrupt.
//! A timer interrupts everybody at any place, some 40,000 times a second, but for who sleeps and for the turns.
//!
//! All of it runs by 2 and by 4 at once: as code of EL1 on a vCPU each, as threads of EL0 on a vCPU each, and as threads that the timer stops and any
//! of 4 vCPUs takes up again, also while one has a lock. It does so by three kinds of instructions: atomics with no more order
//! than is needed, with all, and exclusives. Nothing may be missing, come twice or in another order. Who waits for 3 seconds says that something is lost.
use core::arch::asm;
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release, SeqCst},
};

use super::regions::Random;
use crate::cpu::{Frame, SVC, enter, hook, user};
use crate::gic::{self, NONE, VIRTUAL, acknowledge, end};
use crate::mmu::{
    Granule, HIGH, MEMORY, READ_ONLY, Tables, USER, UXN, climb, physical, reach, use_low,
};
use crate::programs::{EFFORT, each_took, now};
use crate::psci::cpu_off;
use crate::start::number;

const CPUS: usize = 4;
/// The rounds of a run, and how many runs each part has at most: it also ends by the clock, as a host with fewer CPUs than vCPUs may take a
/// thousand times as long for a round.
const ROUNDS: u64 = 100;
const RUNS: u64 = 15;
/// Of a second.
const A_PART: u64 = 4;
/// Seconds after which something is lost.
const LOST: u64 = 3;
const SGI: u64 = 5;

/// Where EL0 has this program: all of the file to read and run, and [`SHARED`] to write as well.
const LOW: u64 = 0x10_0000_0000;
const LEN: u64 = 8 << 20;
const PAGE: u64 = 1 << 14;

/// Calls of the kernel from EL0.
const SLEEP: u64 = 1;
const WAKE: u64 = 2;
const DONE: u64 = 0xfff;

/// The kinds of instructions.
const LEAST: u8 = 0;
const FULL: u8 = 1;
const EXCLUSIVES: u8 = 2;

#[repr(C, align(128))]
struct Line([AtomicU64; 8]);
impl Line {
    const fn new() -> Line {
        Line([const { AtomicU64::new(0) }; 8])
    }
}

/// A node of a list or a message: the next one's address, who has it, whose it is, its number, and that number four times more.
type Node = Line;
const NEXT: usize = 0;
const HELD: usize = 1;
const FROM: usize = 2;
const NUMBER: usize = 3;
const AGAIN: core::ops::Range<usize> = 4..8;

const NODES: usize = 6;
#[repr(C, align(16))]
struct Stack([AtomicU64; 512]);

/// All that EL0 may write.
#[repr(C, align(16384))]
struct Shared {
    /// What the parts have, each on lines of its own.
    lines: [Line; 16],
    /// Of each vCPU: a word to be woken by.
    given: [Line; CPUS],
    room: [Line; CPUS],
    /// The last number that came from each.
    last: [Line; CPUS],
    nodes: [[Node; NODES]; CPUS],
    /// What came, what was wrong with it, and what somebody waited for in vain: a place in [`PLACES`] and one more.
    came: Line,
    wrong: Line,
    lost: Line,
    stacks: [Stack; CPUS],
}
static SHARED: Shared = Shared {
    lines: [const { Line::new() }; 16],
    given: [const { Line::new() }; CPUS],
    room: [const { Line::new() }; CPUS],
    last: [const { Line::new() }; CPUS],
    nodes: [const { [const { Line::new() }; NODES] }; CPUS],
    came: Line::new(),
    wrong: Line::new(),
    lost: Line::new(),
    stacks: [const { Stack([const { AtomicU64::new(0) }; 512]) }; CPUS],
};

const PLACES: [&str; 7] = [
    "a node of its own that comes back",
    "the head of the queue",
    "the link behind a node",
    "a wake",
    "a turn",
    "a node of the list",
    "the kernel's lock",
];
const OWN_NODE: usize = 0;
const HEAD: usize = 1;
const LINK: usize = 2;
const A_WAKE: usize = 3;
const TURN: usize = 4;
const A_NODE: usize = 5;
const KERNELS_LOCK: usize = 6;

fn word(line: usize, word: usize) -> &'static AtomicU64 {
    &SHARED.lines[line].0[word]
}

fn wrong() {
    SHARED.wrong.0[0].fetch_add(1, SeqCst);
}

/// Waits until `is_there` has something, and gives up once somebody has waited in vain.
fn wait_for<T>(place: usize, mut is_there: impl FnMut() -> Option<T>) -> Option<T> {
    let mut since = 0;
    for turn in 1_u64.. {
        if let Some(it) = is_there() {
            return Some(it);
        }
        spin_loop();
        if turn % 256 == 0 {
            if since == 0 {
                since = now();
            }
            if is_over(place, since) {
                return None;
            }
        }
    }
    None
}

fn is_over(place: usize, since: u64) -> bool {
    let lost = &SHARED.lost.0[0];
    if now() - since > LOST * read!("cntfrq_el0") {
        let _ = lost.compare_exchange(0, place as u64 + 1, SeqCst, SeqCst);
    }
    lost.load(SeqCst) != 0
}

/// Changes a word in one step and gives what was there.
macro_rules! changes {
    ($($name:ident $least:literal $full:literal $load:literal $store:literal $make:literal)*) => {$(
        fn $name<const KIND: u8>(at: &AtomicU64, by: u64) -> u64 {
            let at = at.as_ptr();
            let old: u64;
            // SAFETY: the word is borrowed, and everybody uses it by atomics.
            unsafe {
                match KIND {
                    LEAST => asm!(".arch_extension lse", concat!($least, " {by}, {old}, [{at}]"),
                        by = in(reg) by, old = out(reg) old, at = in(reg) at),
                    FULL => asm!(".arch_extension lse", concat!($full, " {by}, {old}, [{at}]"),
                        by = in(reg) by, old = out(reg) old, at = in(reg) at),
                    _ => asm!(concat!("2: ", $load, " {old}, [{at}]"), $make, concat!($store, " {f:w}, {new}, [{at}]"),
                        "cbnz {f:w}, 2b", by = in(reg) by, old = out(reg) old, new = out(reg) _, f = out(reg) _, at = in(reg) at),
                }
            }
            old
        }
    )*};
}
changes! {
    swap_release "swpl" "swpal" "ldxr" "stlxr" "mov {new}, {by}"
    add_acquire "ldadda" "ldaddal" "ldaxr" "stxr" "add {new}, {old}, {by}"
    add_release "ldaddl" "ldaddal" "ldxr" "stlxr" "add {new}, {old}, {by}"
    set_release "ldsetl" "ldsetal" "ldxr" "stlxr" "orr {new}, {old}, {by}"
    clear_acquire "ldclra" "ldclral" "ldaxr" "stxr" "bic {new}, {old}, {by}"
}

/// Puts `new` where `old` is, and gives what was there.
macro_rules! exchanges {
    ($($name:ident $least:literal $full:literal $load:literal $store:literal)*) => {$(
        fn $name<const KIND: u8>(at: &AtomicU64, old: u64, new: u64) -> u64 {
            let at = at.as_ptr();
            let was: u64;
            // SAFETY: as above.
            unsafe {
                match KIND {
                    LEAST => asm!(".arch_extension lse", concat!($least, " {was}, {new}, [{at}]"),
                        was = inout(reg) old => was, new = in(reg) new, at = in(reg) at),
                    FULL => asm!(".arch_extension lse", concat!($full, " {was}, {new}, [{at}]"),
                        was = inout(reg) old => was, new = in(reg) new, at = in(reg) at),
                    _ => asm!(concat!("2: ", $load, " {was}, [{at}]"), "cmp {was}, {old}", "b.ne 3f",
                        concat!($store, " {f:w}, {new}, [{at}]"), "cbnz {f:w}, 2b", "b 4f", "3: clrex", "4:",
                        was = out(reg) was, old = in(reg) old, new = in(reg) new, f = out(reg) _, at = in(reg) at),
                }
            }
            was
        }
    )*};
}
exchanges! {
    exchange "cas" "casal" "ldxr" "stxr"
    exchange_acquire "casa" "casal" "ldaxr" "stxr"
    exchange_release "casl" "casal" "ldxr" "stlxr"
}

/// One of those who take part.
#[derive(Clone, Copy)]
struct Who {
    cpu: usize,
    /// How many there are.
    of: usize,
    is_user: bool,
}

impl Who {
    /// Sleeps, unless something else than `value` is there, until a wake for that address. It may also come back without one.
    fn sleep(self, at: &AtomicU64, value: u64) {
        if self.is_user {
            // SAFETY: the kernel keeps all registers.
            unsafe { asm!("svc #1", in("x0") at.as_ptr(), in("x1") value) };
        } else {
            sleep(self.cpu, at.as_ptr() as u64, value);
        }
    }

    /// Wakes one who sleeps at that address.
    fn wake(self, at: &AtomicU64) {
        if self.is_user {
            // SAFETY: as above.
            unsafe { asm!("svc #2", in("x0") at.as_ptr()) };
        } else {
            wake(at.as_ptr() as u64);
        }
    }

    /// Sleeps until the word is another than 0.
    fn sleep_until_there(self, at: &AtomicU64) -> Option<u64> {
        wait_for(A_WAKE, || {
            match at.load(Acquire) {
                0 => self.sleep(at, 0),
                its => return Some(its),
            }
            Some(at.load(Acquire)).filter(|&its| its != 0)
        })
    }
}

/// Of the kernel: its lock with the next ticket and whose turn it is, and the address that each thread sleeps at, and on which vCPU.
static LOCK: [Line; 2] = [const { Line::new() }; 2];
static SLEEPS: [Line; CPUS] = [const { Line::new() }; CPUS];

/// Runs something with the interrupts off, behind the kernel's lock.
fn locked<T>(what: impl FnOnce() -> T) -> Option<T> {
    let mine = add_acquire::<LEAST>(&LOCK[0].0[0], 1);
    let turn = LOCK[1].0[0].as_ptr();
    wait_for(KERNELS_LOCK, || {
        let now: u64;
        // SAFETY: reads a word that is there, and waits for no longer than a machine lets a `wfe` last.
        unsafe {
            asm!("ldaxr {now}, [{at}]", "cmp {now}, {mine}", "b.eq 2f", "wfe", "2:", "clrex",
                now = out(reg) now, mine = in(reg) mine, at = in(reg) turn)
        };
        (now == mine).then_some(())
    })?;
    let its = what();
    LOCK[1].0[0].store(mine + 1, Release);
    Some(its)
}

/// Runs something with the interrupts off, and has them as they were behind it.
fn masked<T>(what: impl FnOnce() -> T) -> T {
    let before = read!("daif");
    // SAFETY: only masks interrupts, here and below.
    unsafe { asm!("msr daifset, #2") };
    let its = what();
    // SAFETY: as above.
    unsafe { asm!("msr daif, {}", in(reg) before) };
    its
}

fn sleep(thread: usize, at: u64, value: u64) {
    masked(|| {
        let sleeps = locked(|| {
            let word: *const AtomicU64 = match at {
                LOW..HIGH => reach(at - LOW + bare::LOAD),
                _ => at as *const AtomicU64,
            };
            // SAFETY: a word of `SHARED`, by an address of EL0's or of EL1's, of which this is EL1's.
            let is_same = unsafe { (*word).load(Relaxed) } == value;
            if is_same {
                SLEEPS[thread].0[1].store(number() as u64, Relaxed);
                SLEEPS[thread].0[0].store(at, Relaxed);
            }
            is_same
        });
        if sleeps != Some(true) {
            return;
        }
        // Nothing but a wake ends it, unless that is lost.
        let since = now();
        set!("cntv_cval_el0", since + (LOST + 1) * read!("cntfrq_el0"));
        while SLEEPS[thread].0[0].load(Acquire) != 0 && !is_over(A_WAKE, since) {
            // SAFETY: only waits. An interrupt that came before it ends it.
            unsafe { asm!("wfi") };
            gic::open();
        }
        // The timer ends a sleep whose interrupt is lost, and the word is right then.
        is_over(A_WAKE, since);
        interrupt_soon();
    });
}

fn wake(at: u64) {
    masked(|| {
        let sleeper = locked(|| {
            let sleeper = SLEEPS.iter().find(|its| its.0[0].load(Relaxed) == at)?;
            let cpu = sleeper.0[1].load(Relaxed);
            sleeper.0[0].store(0, Release);
            Some(cpu)
        });
        if let Some(Some(cpu)) = sleeper {
            // SAFETY: waits for the stores, and sends an interrupt that all take.
            unsafe {
                asm!("dsb ishst", "msr s3_0_c12_c11_5, {}", "isb", in(reg) SGI << 24 | 1 << cpu)
            };
        }
    });
}

/// Fills a node with a number.
fn fill(node: &Node, from: usize, number: u64) {
    node.0[FROM].store(from as u64, Relaxed);
    for place in [NUMBER].into_iter().chain(AGAIN) {
        node.0[place].store(number, Relaxed);
    }
}

/// Looks whether a node has the number behind the last one of whom it is from. One vCPU at a time does this.
fn take(node: &Node) {
    let number = node.0[NUMBER].load(Relaxed);
    let last = &SHARED.last[node.0[FROM].load(Relaxed) as usize % CPUS].0[0];
    let is_whole = AGAIN
        .into_iter()
        .all(|place| node.0[place].load(Relaxed) == number);
    if !is_whole || number != last.load(Relaxed) + 1 {
        wrong();
    }
    last.store(number, Relaxed);
    let came = &SHARED.came.0[0];
    came.store(came.load(Relaxed) + 1, Relaxed);
}

/// The next node of this vCPU's own that nobody has.
fn own_node(who: Who, number: u64) -> Option<&'static Node> {
    let node = &SHARED.nodes[who.cpu][number as usize % NODES];
    wait_for(OWN_NODE, || (node.0[HELD].load(Acquire) == 0).then_some(()))?;
    node.0[HELD].store(1, Relaxed);
    fill(node, who.cpu, number);
    Some(node)
}

fn node_at(at: u64) -> &'static Node {
    // SAFETY: an address that was put there as that of a node of `SHARED`, which stay.
    unsafe { &*(at as *const Node) }
}

/// What the word of the queue says: somebody takes nodes, and there are new ones.
const TAKEN: u64 = 1;
const NEW: u64 = 2;

fn queue<const KIND: u8>(who: Who, rounds: u64) -> Option<()> {
    let [state, head, tail] = [word(0, 0), word(0, 1), word(1, 0)];
    let pop = || {
        if tail.load(Relaxed) == 0 {
            return Some(None);
        }
        let there = |at: &AtomicU64| Some(at.load(Acquire)).filter(|&at| at != 0);
        let first = wait_for(HEAD, || there(head))?;
        let node = node_at(first);
        let mut next = node.0[NEXT].load(Acquire);
        if next == 0 {
            head.store(0, Relaxed);
            if exchange_release::<KIND>(tail, first, 0) == first {
                return Some(Some(node));
            }
            next = wait_for(LINK, || there(&node.0[NEXT]))?;
        }
        head.store(next, Relaxed);
        Some(Some(node))
    };
    for n in 1..=rounds {
        let node = own_node(who, n)?;
        node.0[NEXT].store(0, Relaxed);
        let at = node.0.as_ptr() as u64;
        // An instruction with both orders is a barrier for what stands before and behind it. One with less isn't, so the link has it.
        let order = if KIND == FULL { Relaxed } else { Release };
        let before = swap_release::<KIND>(tail, at);
        if before != 0 {
            node_at(before).0[NEXT].store(at, order);
            continue;
        }
        head.store(at, order);
        let mut old = set_release::<KIND>(state, NEW) | NEW;
        // Whoever finds that nobody takes nodes does it.
        while old & TAKEN == 0 {
            let was = exchange_acquire::<KIND>(state, old, TAKEN);
            if was != old {
                old = was;
                continue;
            }
            loop {
                while let Some(node) = pop()? {
                    take(node);
                    node.0[HELD].store(0, Release);
                }
                if exchange_release::<KIND>(state, TAKEN, 0) == TAKEN {
                    break;
                }
                clear_acquire::<KIND>(state, NEW);
            }
            break;
        }
    }
    Some(())
}

/// Of a lock's word: somebody sleeps for it. The rest is whose it is.
const SLEEPER: u64 = 1;

fn take_lock<const KIND: u8>(who: Who, lock: &AtomicU64) -> Option<()> {
    let own = (who.cpu as u64 + 1) << 1;
    if exchange_acquire::<KIND>(lock, 0, own) == 0 {
        return Some(());
    }
    wait_for(A_WAKE, || {
        let old = lock.load(Relaxed);
        if old == 0 {
            // Others may sleep still.
            return (exchange_acquire::<KIND>(lock, 0, own | SLEEPER) == 0).then_some(());
        }
        if old & SLEEPER != 0 || exchange::<KIND>(lock, old, old | SLEEPER) == old {
            who.sleep(lock, old | SLEEPER);
        }
        None
    })
}

fn give_lock<const KIND: u8>(who: Who, lock: &AtomicU64) {
    if swap_release::<KIND>(lock, 0) & SLEEPER != 0 {
        who.wake(lock);
    }
}

fn lock<const KIND: u8>(who: Who, rounds: u64) -> Option<()> {
    let [lock, one, other] = [word(0, 0), word(0, 1), word(2, 0)];
    for n in 0..rounds {
        take_lock::<KIND>(who, lock)?;
        let [a, b] = [one, other].map(|its| its.load(Relaxed));
        if a != b {
            wrong();
        }
        one.store(a + 1, Relaxed);
        (0..n % 16 * 4).for_each(|_| spin_loop());
        other.store(a + 1, Relaxed);
        SHARED.came.0[0].store(a + 1, Relaxed);
        give_lock::<KIND>(who, lock);
    }
    Some(())
}

/// How many messages a port has room for.
const ROOM: u64 = 5;

fn port<const KIND: u8>(who: Who, rounds: u64) -> Option<()> {
    // Room taken; the first message's place, and how many there are; who sleeps for a message, and who for room.
    let [lock, taken] = [word(0, 0), word(0, 1)];
    let [first, count] = [word(1, 0), word(1, 1)];
    let [receivers, senders] = [word(1, 2), word(1, 3)];
    let get = |at: &AtomicU64| at.load(Relaxed);
    let add = |at: &AtomicU64, by: u64| at.store(get(at).wrapping_add(by), Relaxed);
    // Takes one out of a set, if there is one.
    let pick = |set: &AtomicU64| {
        let all = get(set);
        set.store(all & all.wrapping_sub(1), Relaxed);
        (all != 0).then(|| all.trailing_zeros() as usize % CPUS)
    };
    if who.cpu % 2 == 0 {
        for n in 1..=rounds {
            let node = own_node(who, n)?;
            let at = node.0.as_ptr() as u64;
            take_lock::<KIND>(who, lock)?;
            let mut has_room = false;
            loop {
                if let Some(receiver) = pick(receivers) {
                    if has_room {
                        add(taken, u64::MAX);
                    }
                    let given = &SHARED.given[receiver].0[0];
                    take(node);
                    given.store(at, Release);
                    give_lock::<KIND>(who, lock);
                    who.wake(given);
                    break;
                }
                if has_room || get(taken) < ROOM {
                    add(taken, u64::from(!has_room));
                    let place = (get(first) + get(count)) % ROOM;
                    word(3, place as usize).store(at, Relaxed);
                    add(count, 1);
                    give_lock::<KIND>(who, lock);
                    break;
                }
                let room = &SHARED.room[who.cpu].0[0];
                room.store(0, Relaxed);
                add(senders, 1 << who.cpu);
                give_lock::<KIND>(who, lock);
                who.sleep_until_there(room)?;
                has_room = true;
                take_lock::<KIND>(who, lock)?;
            }
        }
        return Some(());
    }
    // As many as a sender sends, as there are as many of these.
    for _ in 0..rounds {
        take_lock::<KIND>(who, lock)?;
        let node = if get(count) == 0 {
            let given = &SHARED.given[who.cpu].0[0];
            given.store(0, Relaxed);
            add(receivers, 1 << who.cpu);
            give_lock::<KIND>(who, lock);
            node_at(who.sleep_until_there(given)?)
        } else {
            let node = node_at(get(word(3, get(first) as usize % ROOM as usize)));
            first.store((get(first) + 1) % ROOM, Relaxed);
            add(count, u64::MAX);
            take(node);
            // Its room goes to who sleeps for some.
            let sender = pick(senders);
            if let Some(sender) = sender {
                SHARED.room[sender].0[0].store(1, Release);
            } else {
                add(taken, u64::MAX);
            }
            give_lock::<KIND>(who, lock);
            if let Some(sender) = sender {
                who.wake(&SHARED.room[sender].0[0]);
            }
            node
        };
        if node.0[HELD].load(Relaxed) != 1 {
            wrong();
        }
        node.0[HELD].store(0, Release);
    }
    Some(())
}

/// Takes one from a semaphore: a number, and how many of those that found none have been woken.
fn less<const KIND: u8>(who: Who, [number, wakes]: [&AtomicU64; 2]) -> Option<()> {
    if add_acquire::<KIND>(number, u64::MAX).cast_signed() > 0 {
        return Some(());
    }
    wait_for(A_WAKE, || {
        let old = wakes.load(Relaxed);
        if old == 0 {
            who.sleep(wakes, 0);
            return None;
        }
        (exchange_acquire::<KIND>(wakes, old, old - 1) == old).then_some(())
    })
}

fn more<const KIND: u8>(who: Who, [number, wakes]: [&AtomicU64; 2]) {
    if add_release::<KIND>(number, 1).cast_signed() < 0 {
        add_release::<KIND>(wakes, 1);
        who.wake(wakes);
    }
}

/// Pairs of vCPUs, one of which gives the other numbers by way of four places.
fn semaphores<const KIND: u8>(who: Who, rounds: u64) -> Option<()> {
    let own = who.cpu / 2 * 4;
    let room = [word(own, 0), word(own, 1)];
    let full = [word(own + 1, 0), word(own + 1, 1)];
    let place = |n: u64| word(own + 2, n as usize % 4);
    if who.cpu % 2 == 0 {
        (0..4).for_each(|_| more::<KIND>(who, room));
    }
    for n in 1..=rounds {
        if who.cpu % 2 == 0 {
            less::<KIND>(who, room)?;
            place(n).store(n, Relaxed);
            more::<KIND>(who, full);
        } else {
            less::<KIND>(who, full)?;
            if place(n).load(Relaxed) != n {
                wrong();
            }
            SHARED.came.0[0].fetch_add(1, Relaxed);
            more::<KIND>(who, room);
        }
    }
    Some(())
}

/// Puts a pair where another one is, and gives what was there. `release` orders what comes before it, else what comes behind.
fn exchange_pair<const KIND: u8>(
    at: &Line,
    old: [u64; 2],
    new: [u64; 2],
    release: bool,
) -> [u64; 2] {
    let at = at.0.as_ptr();
    let (mut a, mut b) = (old[0], old[1]);
    macro_rules! casp {
        ($name:literal) => {
            // SAFETY: the line's first 16 bytes, which everybody changes so.
            unsafe {
                asm!(".arch_extension lse", concat!($name, " x2, x3, x4, x5, [{at}]"), at = in(reg) at,
                    inout("x2") a, inout("x3") b, in("x4") new[0], in("x5") new[1])
            }
        };
    }
    macro_rules! pair {
        ($load:literal, $store:literal) => {
            // SAFETY: as above.
            unsafe { asm!(concat!("2: ", $load, " {a}, {b}, [{at}]"), "cmp {a}, {c}", "ccmp {b}, {d}, #0, eq", "b.ne 3f",
                concat!($store, " {f:w}, {e}, {g}, [{at}]"), "cbnz {f:w}, 2b", "b 4f", "3: clrex", "4:", at = in(reg) at,
                a = out(reg) a, b = out(reg) b, c = in(reg) old[0], d = in(reg) old[1], e = in(reg) new[0], g = in(reg) new[1],
                f = out(reg) _) }
        };
    }
    match (KIND, release) {
        (LEAST, true) => casp!("caspl"),
        (LEAST, false) => casp!("caspa"),
        (FULL, _) => casp!("caspal"),
        (_, true) => pair!("ldxp", "stlxp"),
        (_, false) => pair!("ldaxp", "stxp"),
    }
    [a, b]
}

/// Takes nodes off a list and puts them back.
fn list<const KIND: u8>(who: Who, rounds: u64) -> Option<()> {
    let head = &SHARED.lines[0];
    let read = || [0, 1].map(|n| head.0[n].load(Relaxed));
    let put = |node: &Node| {
        let mut old = read();
        loop {
            node.0[NEXT].store(old[0], Relaxed);
            let new = [node.0.as_ptr() as u64, old[1] + 1];
            let was = exchange_pair::<KIND>(head, old, new, true);
            if was == old {
                return;
            }
            old = was;
        }
    };
    // Fewer than there are vCPUs that want one, so that they come back soon.
    if who.cpu < 3 {
        put(&SHARED.nodes[who.cpu][0]);
    }
    for _ in 0..rounds {
        let node = wait_for(A_NODE, || {
            let old = read();
            if old[0] == 0 {
                return None;
            }
            // Somebody may have it, and its link be another one's: then the count is another too.
            let node = node_at(old[0]);
            let new = [node.0[NEXT].load(Relaxed), old[1] + 1];
            (exchange_pair::<KIND>(head, old, new, false) == old).then_some(node)
        })?;
        if node.0[HELD].fetch_add(1, Relaxed) != 0 {
            wrong();
        }
        let n = node.0[NUMBER].load(Relaxed);
        node.0[NUMBER].store(n + 1, Relaxed);
        node.0[HELD].fetch_sub(1, Relaxed);
        put(node);
    }
    Some(())
}

/// By each form of an atomic: a sum of ones in words of all sizes, a bit of one's own, and the greatest number.
fn sums<const KIND: u8>(who: Who, rounds: u64) -> Option<()> {
    let at = SHARED.lines[0].0.as_ptr();
    let bit = 1_u64 << (who.cpu + 8);
    // Adds one to the word at an offset by an instruction of the name with all orders in turn.
    macro_rules! add {
        ($offset:literal $size:literal $name:literal) => {
            // SAFETY: a word of the lines, which everybody changes by atomics.
            unsafe {
                asm!(".arch_extension lse", concat!("add {at}, {at}, #", $offset), concat!("ldadd", $name, " {one:", $size, "}, {old:", $size, "}, [{at}]"),
                    concat!("ldadda", $name, " {one:", $size, "}, {old:", $size, "}, [{at}]"),
                    concat!("ldaddl", $name, " {one:", $size, "}, {old:", $size, "}, [{at}]"),
                    concat!("ldaddal", $name, " {one:", $size, "}, {old:", $size, "}, [{at}]"),
                    // And by compare and swap, which looks again.
                    "2: add {to}, {old}, #1", "mov {was}, {old}",
                    concat!("casal", $name, " {old:", $size, "}, {to:", $size, "}, [{at}]"),
                    "cmp {old:w}, {was:w}", "b.ne 2b",
                    at = inout(reg) at => _, one = in(reg) 1_u64, old = out(reg) _, to = out(reg) _, was = out(reg) _)
            }
        };
    }
    for n in 1..=rounds {
        add!(0 "x" "");
        add!(8 "w" "");
        add!(12 "w" "h");
        add!(14 "w" "b");
        let own = word(1, 0);
        if set_release::<KIND>(own, bit) & bit != 0 || clear_acquire::<KIND>(own, bit) & bit == 0 {
            wrong();
        }
        // SAFETY: as above. A pair of 32 bits each, and the greatest number.
        unsafe {
            asm!(".arch_extension lse", "ldumax {n}, {old}, [{most}]", "ldp w2, w3, [{pair}]",
                "2: mov w6, w2", "mov w7, w3", "add w4, w2, #1", "add w5, w3, #2", "caspal w2, w3, w4, w5, [{pair}]",
                "cmp w2, w6", "ccmp w3, w7, #0, eq", "b.ne 2b", n = in(reg) n, old = out(reg) _, most = in(reg) word(1, 1).as_ptr(),
                pair = in(reg) word(2, 0).as_ptr(), out("x2") _, out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _)
        };
        SHARED.came.0[0].fetch_add(1, Relaxed);
    }
    Some(())
}

/// Whether all sums are there, for so many rounds of all together.
fn are_sums_right(all: u64, rounds: u64) -> bool {
    let is = |line, place| word(line, place).load(SeqCst);
    let of = |n: u64, bits: u32| (5 * n) & ((1 << bits) - 1);
    is(0, 0) == 5 * all
        && is(0, 1) == of(all, 32) | of(all, 16) << 32 | of(all, 8) << 48
        && is(1, 0) == 0
        && is(1, 1) == rounds
        && is(2, 0) == all | (2 * all) << 32
}

/// Each in turn says whose turn is next, by another instruction each time. The others wait by `wfe`.
fn turns<const KIND: u8>(who: Who, rounds: u64) -> Option<()> {
    let turn = word(0, 0);
    let mut mine = who.cpu as u64;
    for n in 0..rounds {
        let since = now();
        wait_for(TURN, || {
            let now: u64;
            // SAFETY: as in `locked`.
            unsafe {
                asm!("ldaxr {now}, [{at}]", "cmp {now}, {mine}", "b.eq 2f", "wfe", "2:",
                    now = out(reg) now, mine = in(reg) mine, at = in(reg) turn.as_ptr())
            };
            (now == mine).then_some(())
        })?;
        // As in `sleep`: the timer ends the `wfe`.
        if is_over(TURN, since) {
            return None;
        }
        SHARED.came.0[0].store(mine + 1, Relaxed);
        (0..n % 8 * 16).for_each(|_| spin_loop());
        match n % 4 {
            0 => turn.store(mine + 1, Release),
            1 => _ = swap_release::<KIND>(turn, mine + 1),
            2 => _ = exchange_release::<KIND>(turn, mine, mine + 1),
            // SAFETY: the line's first 16 bytes.
            _ => unsafe {
                asm!("dmb ish", "stp {n}, xzr, [{at}]", n = in(reg) mine + 1, at = in(reg) turn.as_ptr())
            },
        }
        mine += who.of as u64;
    }
    Some(())
}

/// The parts, and how many times as many rounds each has: those that seldom sleep are quick.
const PARTS: [(&str, u64); 7] = [
    ("a queue whose tail is swapped", 10),
    ("a port", 1),
    ("a lock whose waiters sleep", 3),
    ("semaphores", 1),
    ("a list with a count", 10),
    ("sums by all forms", 3),
    ("turns waited for by wfe", 1),
];
const TURNS: usize = 6;

fn part<const KIND: u8>(which: usize, who: Who, rounds: u64) -> Option<()> {
    match which {
        0 => queue::<KIND>(who, rounds),
        1 => port::<KIND>(who, rounds),
        2 => lock::<KIND>(who, rounds),
        3 => semaphores::<KIND>(who, rounds),
        4 => list::<KIND>(who, rounds),
        5 => sums::<KIND>(who, rounds),
        _ => turns::<KIND>(who, rounds),
    }
}

/// What all do: a part, by which instructions, how many of them, at which level.
#[derive(Clone, Copy)]
struct Order {
    which: usize,
    kind: u8,
    of: usize,
    level: Level,
}

/// Where they run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Kernel,
    /// At EL0, each on a vCPU of its own.
    User,
    /// At EL0, on any vCPU, and on another one behind many an interrupt.
    Moved,
}

impl Level {
    const ALL: [Level; 3] = [Level::Kernel, Level::User, Level::Moved];

    fn name(self) -> &'static str {
        match self {
            Level::Kernel => "at el1",
            Level::User => "at el0",
            Level::Moved => "at el0 and moved",
        }
    }
}

impl Order {
    fn number(self) -> u64 {
        self.which as u64
            | u64::from(self.kind) << 8
            | (self.of as u64) << 16
            | (self.level as u64) << 24
    }

    fn from(number: u64) -> Order {
        Order {
            which: number as usize & 0xff,
            kind: (number >> 8) as u8,
            of: (number >> 16) as usize & 0xff,
            level: Level::ALL[(number >> 24) as usize % Level::ALL.len()],
        }
    }

    fn run(self, cpu: usize, rounds: u64) {
        let who = Who {
            cpu,
            of: self.of,
            is_user: self.level != Level::Kernel,
        };
        let _ = match self.kind {
            LEAST => part::<LEAST>(self.which, who, rounds),
            FULL => part::<FULL>(self.which, who, rounds),
            _ => part::<EXCLUSIVES>(self.which, who, rounds),
        };
    }
}

/// Where EL0 begins, at its own address of this program.
extern "C" fn at_el0(cpu: usize, order: u64, rounds: u64) -> ! {
    Order::from(order).run(cpu, rounds);
    loop {
        // SAFETY: the kernel ends this here.
        unsafe { asm!("svc #0xfff") };
    }
}

/// The order that stands, how many have been given, how many vCPUs are done with it, and the low half's tables.
static ORDER: Line = Line::new();
static STEP: Line = Line::new();
static DONES: Line = Line::new();
static ROOT: Line = Line::new();
static INTERRUPTS: Line = Line::new();
static MOVED: Line = Line::new();

/// Threads that any vCPU takes up: what each does now, and on which vCPU it was, and its registers.
static THREADS: [Line; CPUS] = [const { Line::new() }; CPUS];
const READY: u64 = 1;
const RUNS_NOW: u64 = 2;
struct Frames([UnsafeCell<Frame>; CPUS]);
// SAFETY: a frame is that vCPU's which has made its thread's word say that it runs.
unsafe impl Sync for Frames {}
static FRAMES: Frames = Frames(
    [const {
        UnsafeCell::new(Frame {
            x: [0; 31],
            sp: 0,
            elr: 0,
            spsr: 0,
            esr: 0,
            far: 0,
            vector: 0,
            state: 0,
        })
    }; CPUS],
);

fn rounds_of(which: usize) -> u64 {
    ROUNDS * PARTS[which].1
}

fn low(at: u64) -> u64 {
    LOW + at - bare::LOAD
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let tables = Tables::new(Granule::K16);
    let shared = physical(&raw const SHARED);
    for at in (bare::LOAD..bare::LOAD + LEN).step_by(PAGE as usize) {
        let is_shared = (shared..shared + size_of::<Shared>() as u64).contains(&at);
        let rights = if is_shared { UXN } else { READ_ONLY };
        tables.map(low(at), 3, at, MEMORY | USER | rights);
    }
    ROOT.0[0].store(tables.root, SeqCst);
    gic::start();
    join();
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    for (which, (name, _)) in PARTS.iter().enumerate() {
        for (of, level) in Level::ALL
            .into_iter()
            .flat_map(|level| [(2, level), (4, level)])
        {
            let since = now();
            let limit = EFFORT.load(SeqCst) * read!("cntfrq_el0") / A_PART;
            let (mut missing, mut bad, mut runs) = (0, 0, 0);
            while runs < RUNS * EFFORT.load(SeqCst) && (runs == 0 || now() - since < limit) {
                for (kind, how) in [
                    (LEAST, "least order"),
                    (FULL, "all order"),
                    (EXCLUSIVES, "exclusives"),
                ] {
                    let order = Order {
                        which,
                        kind,
                        of,
                        level,
                    };
                    let found = one(order);
                    if found != (0, 0) {
                        say!("# by {how}: {} missing, {} wrong", found.0, found.1);
                    }
                    missing += found.0;
                    bad += found.1;
                }
                runs += 1;
            }
            let level = level.name();
            say!("{name}, {of} {level}: {missing} missing, {bad} wrong");
            say!(
                "# {} rounds, {} ns each, {} interrupts, moved {} times",
                3 * runs * rounds_of(which),
                each_took(since, 3 * runs * rounds_of(which)),
                INTERRUPTS.0[0].swap(0, SeqCst),
                MOVED.0[0].swap(0, SeqCst)
            );
        }
    }
    ORDER.0[0].store(u64::MAX, SeqCst);
    STEP.0[0].fetch_add(1, SeqCst);
}

/// Runs one part: how much of it is missing, and how much was wrong.
fn one(order: Order) -> (i64, u64) {
    let rounds = rounds_of(order.which);
    let Shared {
        lines,
        given,
        room,
        last,
        nodes,
        came,
        wrong,
        lost,
        ..
    } = &SHARED;
    let all = lines.iter().chain(given).chain(room).chain(last);
    let all = all.chain(nodes.iter().flatten());
    let all = all.chain([came, wrong, lost, &DONES, &LOCK[0], &LOCK[1]]);
    for line in all.chain(&SLEEPS) {
        line.0.iter().for_each(|word| word.store(0, SeqCst));
    }
    if order.level == Level::Moved {
        for (thread, word) in THREADS[..order.of].iter().enumerate() {
            // SAFETY: no thread is there, so this vCPU has them all.
            unsafe { FRAMES.0[thread].get().write(begin(thread, order)) };
            word.0[1].store(thread as u64, SeqCst);
            word.0[0].store(READY, SeqCst);
        }
    }
    ORDER.0[0].store(order.number(), SeqCst);
    STEP.0[0].fetch_add(1, SeqCst);
    follow(0, order);
    let of = order.of as u64;
    // Whoever waits in vain for something gives up, so all come to their end.
    while DONES.0[0].load(SeqCst) != CPUS as u64 {
        spin_loop();
    }
    let get = |line: &Line| line.0[0].load(SeqCst);
    let expected = match order.which {
        // Half of them send.
        1 | 3 => of / 2 * rounds,
        _ => of * rounds,
    };
    let came = match order.which {
        4 => nodes.iter().map(|its| its[0].0[NUMBER].load(SeqCst)).sum(),
        _ => get(came),
    };
    let mut bad = get(wrong);
    if order.which == 5 && !are_sums_right(expected, rounds) {
        bad += 1;
    }
    if let Some(place) = PLACES.get((get(lost) as usize).wrapping_sub(1)) {
        say!("lost, and somebody waited in vain for {place}");
        for (n, line) in lines[..4].iter().chain(given).chain(room).enumerate() {
            say!(
                "# line {n}: {:x} {:x} {:x} {:x}",
                line.0[0].load(SeqCst),
                line.0[1].load(SeqCst),
                line.0[2].load(SeqCst),
                line.0[3].load(SeqCst)
            );
        }
        for (thread, line) in SLEEPS.iter().enumerate() {
            say!("# thread {thread} sleeps at {:x}", get(line));
        }
        crate::psci::off();
    }
    (expected.wrapping_sub(came).cast_signed(), bad)
}

/// This vCPU's timer and other vCPUs interrupt it, and EL0 may read the clock and wait.
fn join() {
    gic::join();
    gic::mark(gic::ENABLE, VIRTUAL);
    hook(Some(interrupted));
    set!("cntkctl_el1", 1 << 1);
    set!("sctlr_el1", read!("sctlr_el1") | 1 << 16 | 1 << 18);
    use_low(ROOT.0[0].load(SeqCst));
}

pub(crate) fn other(cpu: usize) -> ! {
    join();
    let mut step = 0;
    loop {
        while STEP.0[0].load(SeqCst) == step {
            spin_loop();
        }
        step += 1;
        let order = ORDER.0[0].load(SeqCst);
        if order == u64::MAX {
            cpu_off();
        }
        follow(cpu, Order::from(order));
    }
}

/// A thread's registers as it begins.
fn begin(thread: usize, order: Order) -> Frame {
    let at = low(physical(at_el0 as *const ()));
    let mut frame = user(at, thread as u64, order.number());
    frame.x[2] = rounds_of(order.which);
    frame.sp = low(physical(&raw const SHARED.stacks[thread])) + size_of::<Stack>() as u64;
    frame
}

/// Does this vCPU's part of an order.
fn follow(cpu: usize, order: Order) {
    // All say that they are done, or one that comes late would take the next order for this one, and do it twice.
    let has_part = cpu < order.of || order.level == Level::Moved;
    if has_part {
        set!("cntv_ctl_el0", 1);
        if order.which == TURNS && order.level != Level::Moved {
            // Nothing but the store ends a `wfe`, where one lasts until then.
            set!("cntv_cval_el0", now() + (LOST + 1) * read!("cntfrq_el0"));
        } else {
            interrupt_soon();
        }
        match order.level {
            Level::Kernel => {
                // SAFETY: lets interrupts in, for which the hook is there.
                unsafe { asm!("msr daifclr, #2") };
                order.run(cpu, rounds_of(order.which));
                // SAFETY: masks them again.
                unsafe { asm!("msr daifset, #2") };
            }
            Level::User => {
                let mut frame = begin(cpu, order);
                while serve(cpu, &mut frame) != Went::Over {}
            }
            Level::Moved => take_up(),
        }
        set!("cntv_ctl_el0", 2);
    }
    DONES.0[0].fetch_add(1, SeqCst);
}

/// Runs any thread that no other vCPU runs, each until some interrupt, until all are over.
fn take_up() {
    let mut random = Random(now() | 1);
    let state = |thread: usize| &THREADS[thread].0[0];
    while (0..CPUS).any(|thread| state(thread).load(Relaxed) != 0) {
        let first = random.below(CPUS);
        let mut all = (0..CPUS).map(|n| (first + n) % CPUS);
        let Some(thread) = all.find(|&thread| {
            let state = state(thread);
            state.load(Relaxed) == READY
                && state
                    .compare_exchange(READY, RUNS_NOW, Acquire, Relaxed)
                    .is_ok()
        }) else {
            spin_loop();
            continue;
        };
        let own = number() as u64;
        if THREADS[thread].0[1].swap(own, Relaxed) != own {
            MOVED.0[0].fetch_add(1, Relaxed);
        }
        // SAFETY: the word says that this vCPU has it.
        let mut frame = unsafe { FRAMES.0[thread].get().read() };
        let next = loop {
            match serve(thread, &mut frame) {
                Went::On => (),
                Went::Over => break 0,
                Went::Interrupted if random.below(2) == 0 => (),
                Went::Interrupted => break READY,
            }
        };
        // SAFETY: as above.
        unsafe { FRAMES.0[thread].get().write(frame) };
        state(thread).store(next, Release);
        // Another one may take it now.
        (0..random.below(64)).for_each(|_| spin_loop());
    }
}

/// What a thread stopped for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Went {
    On,
    Interrupted,
    Over,
}

/// Runs a thread until it wants something, and does that.
fn serve(thread: usize, frame: &mut Frame) -> Went {
    enter(frame);
    if frame.vector == 0x480 {
        interrupted(frame);
        return Went::Interrupted;
    }
    match (frame.class(), frame.esr & 0xffff) {
        (SVC, SLEEP) => sleep(thread, frame.x[0], frame.x[1]),
        (SVC, WAKE) => wake(frame.x[0]),
        (SVC, DONE) => return Went::Over,
        _ => {
            say!(
                "thread {thread} has esr {:08x} at {:x}, far {:x}",
                frame.esr,
                frame.elr,
                frame.far
            );
            wrong();
            return Went::Over;
        }
    }
    Went::On
}

/// Has the timer interrupt this vCPU within 50 us.
fn interrupt_soon() {
    let mut random = Random(now() | 1);
    let ticks = random.below((read!("cntfrq_el0") / 20_000) as usize);
    set!("cntv_cval_el0", now() + 1 + ticks as u64);
}

fn interrupted(frame: &mut Frame) {
    if frame.vector & 0x80 == 0 {
        say!(
            "vCPU {} has esr {:08x} at {:x}, far {:x}",
            number(),
            frame.esr,
            frame.elr,
            frame.far
        );
        crate::psci::off();
    }
    let taken = acknowledge();
    if taken >= NONE {
        return;
    }
    if taken == VIRTUAL {
        INTERRUPTS.0[0].fetch_add(1, Relaxed);
        interrupt_soon();
    }
    end(taken);
}
