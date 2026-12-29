//! Memory shared by several vCPUs: exclusive and atomic instructions, order, sleep until a store.
//!
//! **Choices.** Whether an exclusive store succeeds behind other accesses of the same vCPU, or behind
//! one to another address, is up to the machine and only remarked. The machine has 16-byte accesses
//! that are single (FEAT_LSE2), as every Mac has.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cpu::{Frame, forget, hook, step_over};
use crate::mmu::{Granule, climb};
use crate::psci::{call, cpu_off};
use crate::start::number;

const CPUS: usize = 4;
const ROUNDS: u64 = 20_000;

/// Memory of its own cache lines.
#[repr(C, align(128))]
struct Line([AtomicU64; 2]);
impl Line {
    const fn new() -> Line {
        Line([const { AtomicU64::new(0) }; 2])
    }
    fn at(&self) -> *mut u64 {
        self.0[0].as_ptr()
    }
    fn get(&self) -> u64 {
        self.0[0].load(SeqCst)
    }
    fn set(&self, value: u64) {
        self.0[0].store(value, SeqCst);
    }
}

static A: Line = Line::new();
static B: Line = Line::new();
static LOCK: Line = Line::new();
static WRONG: Line = Line::new();
/// The step that all vCPUs are at, and how many have done it.
static STEP: Line = Line::new();
static DONE: Line = Line::new();

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// Runs instructions on `A` with fixed registers: x0 its address, x1 a value, w2 and w3 answers.
macro_rules! on_a {
    ($($code:literal),+) => {{
        let (first, second): (u64, u64);
        // SAFETY: the code touches `A` and `B` alone, and the handler keeps all registers.
        unsafe {
            asm!($($code),+, in("x0") A.at(), in("x1") 7_u64, inout("x2") 9_u64 => first,
                inout("x3") 9_u64 => second, in("x4") B.at(), clobber_abi("C"))
        };
        (first, second)
    }};
}

extern "C" fn main() {
    alone();
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    for (step, (name, _)) in (1..).zip(STEPS) {
        A.set(0);
        A.0[1].store(0, SeqCst);
        B.set(0);
        DONE.set(0);
        WRONG.set(0);
        LOCK.set(0);
        STEP.set(step);
        run_step(0, step);
        while DONE.get() != CPUS as u64 {
            spin_loop();
        }
        say!(
            "{name}: {} {}, wrong {}",
            A.get(),
            A.0[1].load(SeqCst),
            WRONG.get()
        );
    }
    STEP.set(STEPS.len() as u64 + 1);
}

fn alone() {
    A.set(5);
    say!("stxr alone: {}", on_a!("clrex", "stxr w2, x1, [x0]").0);
    say!(
        "ldxr, stxr: {:?}, now {}",
        on_a!("ldxr x3, [x0]", "stxr w2, x1, [x0]"),
        A.get()
    );
    say!(
        "  a second stxr: {}",
        on_a!("ldxr x3, [x0]", "stxr w2, x1, [x0]", "stxr w2, x1, [x0]").0
    );
    say!(
        "  with clrex between: {}",
        on_a!("ldxr x3, [x0]", "clrex", "stxr w2, x1, [x0]").0
    );
    // Both words are inside of 16 bytes. The machine may do such a pair by other means than an aligned one.
    say!(
        "ldxr, stxr of 8 bytes at a multiple of 4: {}",
        on_a!("add x5, x0, #4", "ldxr x3, [x5]", "stxr w2, x1, [x5]").0
    );
    for _ in 0..2 {
        say!(
            "  with clrex between: {}",
            on_a!(
                "add x5, x0, #4",
                "ldxr x3, [x5]",
                "clrex",
                "stxr w2, x1, [x5]"
            )
            .0
        );
    }
    say!(
        "ldxp, stxp: {:?}",
        on_a!("ldxp x2, x3, [x0]", "stxp w2, x1, x1, [x0]")
    );
    say!("  now {} {}", A.get(), A.0[1].load(SeqCst));
    say!(
        "ldaxrb, stlxrb: {:?}",
        on_a!("ldaxrb w3, [x0]", "stlxrb w2, w1, [x0]")
    );
    say!(
        "ldxrh, stxrh: {:?}",
        on_a!("ldxrh w3, [x0]", "stxrh w2, w1, [x0]")
    );
    // `eret` ends the exclusive state, an exception alone need not.
    hook(Some(step_over));
    say!(
        "ldxr, svc and back, stxr: {}",
        on_a!("ldxr x3, [x0]", "svc #1", "stxr w2, x1, [x0]").0
    );
    fn store(frame: &mut Frame) {
        let failed: u64;
        // SAFETY: a store to `A`, whose address the code before had in x0.
        unsafe {
            asm!("stxr {f:w}, xzr, [{a}]", "clrex", f = out(reg) failed, a = in(reg) frame.x[0])
        };
        frame.x[2] = failed & 1;
        step_over(frame);
    }
    hook(Some(store));
    say!(
        "# ldxr, svc, stxr in the handler: {}",
        on_a!("ldxr x3, [x0]", "svc #1").0
    );
    hook(None);
    forget();
    say!(
        "# a store of its own between: {}",
        on_a!("ldxr x3, [x0]", "str x1, [x0]", "stxr w2, x1, [x0]").0
    );
    say!(
        "# a load of its own between: {}",
        on_a!("ldxr x3, [x0]", "ldr x3, [x0]", "stxr w2, x1, [x0]").0
    );
    say!(
        "# stxr elsewhere: {}",
        on_a!("ldxr x3, [x0]", "stxr w2, x1, [x4]").0
    );
}

type Step = fn(cpu: usize);
/// What all vCPUs do at once. Each step has the memory zeroed before.
const STEPS: [(&str, Step); 18] = [
    ("add by ldxr and stxr", |_| {
        repeat(|| {
            // SAFETY: an addition to `A`, here and in the steps below.
            unsafe {
                asm!("2: ldxr {v}, [{a}]", "add {v}, {v}, #1", "stxr {f:w}, {v}, [{a}]", "cbnz {f:w}, 2b",
                    a = in(reg) A.at(), v = out(reg) _, f = out(reg) _)
            };
        });
    }),
    ("add by ldaxr and stlxr, 32 bits", |_| {
        repeat(|| {
            // SAFETY: as above.
            unsafe {
                asm!("2: ldaxr {v:w}, [{a}]", "add {v:w}, {v:w}, #3", "stlxr {f:w}, {v:w}, [{a}]", "cbnz {f:w}, 2b",
                    a = in(reg) A.at(), v = out(reg) _, f = out(reg) _)
            };
        });
    }),
    ("neighbouring bytes by ldxrb and stxrb", |cpu| {
        repeat(|| {
            // SAFETY: as above, to the vCPU's own byte, so that the neighbours' stores come between.
            unsafe {
                asm!("2: ldxrb {v:w}, [{a}]", "add {v:w}, {v:w}, #1", "stxrb {f:w}, {v:w}, [{a}]", "cbnz {f:w}, 2b",
                    a = in(reg) A.at().cast::<u8>().wrapping_add(cpu), v = out(reg) _, f = out(reg) _)
            };
        });
    }),
    ("add to a pair by ldxp and stxp", |_| {
        repeat(|| {
            // SAFETY: as above.
            unsafe {
                asm!("2: ldaxp {v}, {w}, [{a}]", "add {v}, {v}, #1", "add {w}, {w}, #2",
                    "stlxp {f:w}, {v}, {w}, [{a}]", "cbnz {f:w}, 2b",
                    a = in(reg) A.at(), v = out(reg) _, w = out(reg) _, f = out(reg) _)
            };
        });
    }),
    ("add by ldadd", |_| {
        repeat(|| {
            // SAFETY: as above.
            unsafe {
                asm!(".arch_extension lse", "ldadd {o}, {o}, [{a}]", a = in(reg) A.at(), o = inout(reg) 1_u64 => _)
            };
        });
    }),
    ("add by cas", |_| {
        repeat(|| {
            // SAFETY: as above.
            unsafe {
                asm!(".arch_extension lse", "ldr {v}, [{a}]", "2: mov {e}, {v}", "add {n}, {v}, #1", "casal {v}, {n}, [{a}]",
                    "cmp {v}, {e}", "b.ne 2b",
                    a = in(reg) A.at(), v = out(reg) _, e = out(reg) _, n = out(reg) _)
            };
        });
    }),
    ("add to a pair by casp", |_| {
        repeat(|| {
            // SAFETY: as above.
            unsafe {
                asm!(".arch_extension lse", "ldp x2, x3, [{a}]", "2: mov {e}, x2", "mov {g}, x3", "add x4, x2, #1", "add x5, x3, #2",
                    "caspal x2, x3, x4, x5, [{a}]", "cmp x2, {e}", "ccmp x3, {g}, #0, eq", "b.ne 2b",
                    a = in(reg) A.at(), e = out(reg) _, g = out(reg) _, out("x2") _, out("x3") _,
                    out("x4") _, out("x5") _)
            };
        });
    }),
    ("add behind a lock of swpa and stlr", |_| {
        repeat(|| {
            // SAFETY: as above, and only by who has the lock.
            unsafe {
                asm!(".arch_extension lse", "2: mov {v:w}, #1", "swpa {v:w}, {v:w}, [{l}]", "cbnz {v:w}, 2b", "ldr {v}, [{a}]",
                    "add {v}, {v}, #1", "str {v}, [{a}]", "stlr wzr, [{l}]",
                    a = in(reg) A.at(), l = in(reg) LOCK.at(), v = out(reg) _)
            };
        });
    }),
    // As kernels do it: a waiting vCPU sleeps until the lock's word is written.
    ("add behind a ticket lock with wfe", |_| {
        repeat(|| {
            // SAFETY: as above.
            unsafe {
                asm!(".arch_extension lse", "mov {t:w}, #0x10000", "ldadda {t:w}, {t:w}, [{l}]", "lsr {m:w}, {t:w}, #16",
                    "cmp {m:w}, {t:w}, uxth", "b.eq 3f", "sevl",
                    "2: wfe", "ldaxrh {t:w}, [{l}]", "cmp {t:w}, {m:w}", "b.ne 2b",
                    "3: ldr {v}, [{a}]", "add {v}, {v}, #1", "str {v}, [{a}]",
                    "ldrh {t:w}, [{l}]", "add {t:w}, {t:w}, #1", "stlrh {t:w}, [{l}]",
                    a = in(reg) A.at(), l = in(reg) LOCK.at(), v = out(reg) _, t = out(reg) _, m = out(reg) _)
            };
        });
    }),
    // The first counts, the others sleep until it says so.
    ("a count told by sev", |cpu| {
        for n in 1..=ROUNDS {
            if cpu == 0 {
                A.set(n);
                // SAFETY: only wakes the others.
                unsafe { asm!("dsb ish", "sev") };
                while n % 1000 == 0 && B.get() < n / 1000 * (CPUS as u64 - 1) {
                    spin_loop();
                }
                continue;
            }
            while A.get() < n {
                // SAFETY: only waits. An event that came since the look at the count ends it at once.
                unsafe { asm!("wfe") };
            }
            if n % 1000 == 0 {
                B.0[0].fetch_add(1, SeqCst);
            }
        }
    }),
    // One writes a number and then another with stlr, or behind dmb: who sees the second sees the first.
    ("a message by stlr and ldar", |cpu| message(cpu, true)),
    ("a message by dmb ishst and dmb ishld", |cpu| {
        message(cpu, false)
    }),
    ("both stores before both loads, with dmb ish", |cpu| {
        // Two pairs of vCPUs would disturb each other, so two of them look on.
        if cpu > 1 {
            return;
        }
        let (own, others) = if cpu == 0 { (&A, &B) } else { (&B, &A) };
        for n in 1..=ROUNDS {
            meet(n * 2 - 1);
            let seen: u64;
            // SAFETY: a store to one line and a load of another.
            unsafe {
                asm!("str {n}, [{own}]", "dmb ish", "ldr {seen}, [{others}]", n = in(reg) n,
                    own = in(reg) own.at(), others = in(reg) others.at(), seen = out(reg) seen)
            };
            SEEN[cpu].set(seen);
            meet(n * 2);
            if cpu == 0 && SEEN[0].get() < n && SEEN[1].get() < n {
                WRONG.set(WRONG.get() + 1);
            }
        }
    }),
    ("a pair stored and loaded at once", |cpu| {
        for n in 1..=ROUNDS * 5 {
            if cpu == 0 {
                // SAFETY: 16 aligned bytes of `A`.
                unsafe { asm!("stp {n}, {n}, [{a}]", n = in(reg) n, a = in(reg) A.at()) };
                continue;
            }
            let (x, y): (u64, u64);
            // SAFETY: as above.
            unsafe {
                asm!("ldp {x}, {y}, [{a}]", x = out(reg) x, y = out(reg) y, a = in(reg) A.at())
            };
            if x != y {
                wrong();
            }
        }
    }),
    // A list whose head comes back while its first node's successor is another. Whoever takes a node with what it read before that makes a
    // node the head that somebody has, unless the store-exclusive sees that the head was written, whatever is there now.
    ("a list taken from and given back to", |cpu| list(cpu, 0)),
    ("the same, and one waits before its stxr", |cpu| {
        list(cpu, if cpu == 0 { 300 } else { 0 });
    }),
    (
        "objects that all hold, and the last holder of each is told",
        |_| holders(),
    ),
    (
        "a turn that goes round, and whoever waits for it sleeps",
        |cpu| {
            let kicks = kicks();
            for n in 0..ROUNDS / 4 {
                let mine = n * CPUS as u64 + cpu as u64;
                while A.get() != mine {
                    if kicks {
                        call(AWAIT_KICK, [0; 3]);
                    }
                    spin_loop();
                }
                // From no time to longer than a waiter goes on looking before it sleeps.
                (0..n % 64 * 32).for_each(|_| spin_loop());
                A.set(mine + 1);
                if kicks {
                    call(KICK, [(cpu as u64 + 1) % CPUS as u64, 0, 0]);
                }
            }
        },
    ),
];

/// Of Apple's hypervisor's own service: whose it is, and the calls by which a vCPU sleeps until another one wakes it.
const OWNER: u64 = 0x8300_ff01;
pub(super) const AWAIT_KICK: u64 = 0xc300_0005;
pub(super) const KICK: u64 = 0xc300_0006;

/// Whether the machine has that service. Without it vCPUs only look again.
pub(super) fn kicks() -> bool {
    call(OWNER, [0; 3]) == 0x9cbb_6ebb
}

/// Of each: the next node's address, and how many vCPUs have it.
static NODES: [Line; 3] = [const { Line::new() }; 3];

/// All take nodes from the list and give them back. The head is the second word of `A`, whose address is no multiple of 16, as who has 16 bytes there
/// counts how often it was written. `waits` turns of a loop pass before a store-exclusive. The last one leaves the list's length in `A`.
fn list(cpu: usize, waits: u64) {
    let head = A.0[1].as_ptr();
    let give = |node: *mut u64| {
        // SAFETY: the node is this vCPU's own until it is the head.
        unsafe {
            asm!("ldr {v}, [{h}]", "2: str {v}, [{n}]", "ldxr {w}, [{h}]", "cmp {v}, {w}", "mov {v}, {w}", "b.ne 2b",
                "stlxr {f:w}, {n}, [{h}]", "cbnz {f:w}, 2b",
                h = in(reg) head, n = in(reg) node, v = out(reg) _, w = out(reg) _, f = out(reg) _)
        };
    };
    if cpu == 0 {
        for node in &NODES {
            node.0[1].store(0, SeqCst);
            give(node.at());
        }
    }
    for _ in 0..ROUNDS {
        let node: *mut u64;
        // SAFETY: all nodes are there for good, so the first one's successor can be read, whoever has it.
        unsafe {
            asm!("2: ldaxr {n}, [{h}]", "cbz {n}, 4f", "ldr {v}, [{n}]", "mov {t}, {waits}",
                "3: cbz {t}, 5f", "sub {t}, {t}, #1", "b 3b",
                "5: stxr {f:w}, {v}, [{h}]", "cbnz {f:w}, 2b", "b 6f", "4: clrex", "6:",
                h = in(reg) head, waits = in(reg) waits, n = out(reg) node, v = out(reg) _, t = out(reg) _, f = out(reg) _)
        };
        if let Some(node) = NODES.iter().find(|its| its.at() == node) {
            if node.0[1].fetch_add(1, SeqCst) != 0 {
                wrong();
            }
            node.0[1].fetch_sub(1, SeqCst);
            give(node.at());
        }
    }
    if B.0[0].fetch_add(1, SeqCst) + 1 == CPUS as u64 {
        let mut at = A.0[1].swap(0, SeqCst);
        let mut len = 0;
        while let Some(node) = NODES.iter().find(|its| its.at() as u64 == at)
            && len < 10
        {
            (at, len) = (node.get(), len + 1);
        }
        A.set(len);
    }
}

const OBJECTS: usize = 64;
/// Each with its count of holders in the upper half, and in the lower one how far behind [`CLASS`] its class is.
static HELD: [Line; OBJECTS] = [const { Line::new() }; OBJECTS];
static CLASS: [AtomicU64; 8] = [const { AtomicU64::new(4) }; 8];

/// Adds `more` holders to an object and gives how many it has then, with a load through the object's word between the load-exclusive and its store,
/// as runtimes do it that ask the class first whether it counts by itself.
fn holds(object: &Line, more: i64) -> u64 {
    let now: u64;
    // SAFETY: loads and stores of the object and its class, and registers of its own.
    unsafe {
        asm!("2: ldxr {w}, [{o}]", "add {c}, {b}, {w:w}, uxtw", "ldr {f}, [{c}]", "tbz {f:w}, #2, 3f",
            "add {f}, {w}, {m}", "stlxr {w:w}, {f}, [{o}]", "cbnz {w:w}, 2b", "b 4f", "3: clrex", "4:",
            o = in(reg) object.at(), b = in(reg) CLASS.as_ptr(), m = in(reg) more << 32,
            w = out(reg) _, c = out(reg) _, f = out(reg) now)
    };
    now >> 32
}

/// Each vCPU holds each object once from the start, and more often for a while. Whoever is the last to let go of one says so in the second word of
/// `A`, whose first one gets how many objects nobody holds in the end.
fn holders() {
    let all = CPUS as u64;
    // Whoever comes first gets them ready, and the others wait for that.
    if B.0[1].fetch_add(1, SeqCst) == 0 {
        for (n, object) in (0..).zip(&HELD) {
            object.set((all << 32) | (n % 8 * 8));
        }
        B.set(1);
    }
    while B.get() == 0 {
        spin_loop();
    }
    for object in &HELD {
        for _ in 0..ROUNDS / 100 {
            if holds(object, 1) < 2 || holds(object, -1) == 0 {
                wrong();
            }
        }
        if holds(object, -1) == 0 {
            A.0[1].fetch_add(1, SeqCst);
        }
    }
    if B.0[1].fetch_add(1, SeqCst) == 2 * all - 1 {
        let free = HELD.iter().filter(|object| object.get() >> 32 == 0);
        A.set(free.count() as u64);
    }
}

static SEEN: [Line; 2] = [const { Line::new() }; 2];
static HERE: [Line; 2] = [const { Line::new() }; 2];

/// Waits until both of the first two vCPUs are at a point.
fn meet(point: u64) {
    HERE[number()].set(point);
    while HERE[1 - number()].get() < point {
        spin_loop();
    }
}

fn message(cpu: usize, ordered: bool) {
    for n in 1..=ROUNDS * 5 {
        if cpu == 0 {
            if ordered {
                // SAFETY: stores to `A` and `B`.
                unsafe {
                    asm!("str {n}, [{a}]", "stlr {n}, [{b}]", n = in(reg) n, a = in(reg) A.at(), b = in(reg) B.at())
                };
            } else {
                // SAFETY: as above.
                unsafe {
                    asm!("str {n}, [{a}]", "dmb ishst", "str {n}, [{b}]", n = in(reg) n, a = in(reg) A.at(), b = in(reg) B.at())
                };
            }
            continue;
        }
        let (first, second): (u64, u64);
        if ordered {
            // SAFETY: as above.
            unsafe {
                asm!("ldar {s}, [{b}]", "ldr {f}, [{a}]", s = out(reg) second, f = out(reg) first,
                    a = in(reg) A.at(), b = in(reg) B.at())
            };
        } else {
            // SAFETY: as above.
            unsafe {
                asm!("ldr {s}, [{b}]", "dmb ishld", "ldr {f}, [{a}]", s = out(reg) second, f = out(reg) first,
                    a = in(reg) A.at(), b = in(reg) B.at())
            };
        }
        if first < second {
            wrong();
        }
    }
}

fn wrong() {
    WRONG.0[0].fetch_add(1, SeqCst);
}

fn repeat(what: impl Fn()) {
    (0..ROUNDS).for_each(|_| what());
}

fn run_step(cpu: usize, step: u64) {
    if let Some((_, what)) = STEPS.get(step as usize - 1) {
        what(cpu);
    }
    DONE.0[0].fetch_add(1, SeqCst);
}

pub(crate) fn other(cpu: usize) -> ! {
    for step in 1..=STEPS.len() as u64 {
        while STEP.get() < step {
            spin_loop();
        }
        run_step(cpu, step);
    }
    cpu_off()
}
