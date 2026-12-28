//! Code that changes: written and announced by `dc cvau` and `ic`, at both levels, under another
//! address, by another vCPU, and by a new mapping.
//!
//! **Choices.** Nothing runs changed code before it is announced, except where one `b` becomes
//! another, which the architecture allows while others run it: they take one or the other.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

use crate::cpu::{enter, user};
use crate::mmu::{
    Granule, MEMORY, NOT_GLOBAL, READ_ONLY, Tables, USER, climb, fresh, reach, use_low,
};
use crate::psci::cpu_off;

const LOW: u64 = 0x10_0000_0000;
/// Two addresses of one page.
const REPLACED: u64 = LOW + (1 << 14);
const OTHER: u64 = LOW + (2 << 14);
const RET: u32 = 0xd65f_03c0;
const CPUS: usize = 4;

/// `mov w0, #n`.
fn give(n: u64) -> u32 {
    0x5280_0000 | (n as u32 & 0xffff) << 5
}

/// `b` to an instruction some words further.
fn branch(words: u32) -> u32 {
    0x1400_0000 | words
}

fn put(at: u64, word: u32) {
    // SAFETY: memory from `fresh`.
    unsafe { reach::<u32>(at).write_volatile(word) };
}

/// Tells that code at an address has changed, as a program does.
fn announce(va: u64) {
    // SAFETY: cleans and drops cache lines, which changes no contents.
    unsafe { asm!("dc cvau, {a}", "dsb ish", "ic ivau, {a}", "dsb ish", "isb", a = in(reg) va) };
}

fn call(va: u64) -> u64 {
    let answer: u64;
    // SAFETY: the code there only sets x0 and x1.
    unsafe { asm!("blr {f}", f = in(reg) va, inout("x0") 0_u64 => answer, clobber_abi("C")) };
    answer
}

static PAGE: AtomicU64 = AtomicU64::new(0);
static VERSION: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static OLD: AtomicU64 = AtomicU64::new(0);
static STRANGE: AtomicU64 = AtomicU64::new(0);
static SEEN: [AtomicU64; CPUS] = [const { AtomicU64::new(0) }; CPUS];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let low = Tables::new(Granule::K16);
    use_low(low.root);
    let (a, b) = (fresh(1), fresh(1));
    let high = |physical: u64| reach::<u8>(physical) as u64;
    put(a + 4, RET);
    put(b + 4, RET);

    let good = (0..2000).filter(|n| {
        put(a, give(*n));
        announce(high(a));
        call(high(a)) == *n
    });
    say!("written and announced: {} of 2000", good.count());

    let good = (0..200).filter(|n| {
        put(a, give(*n));
        maintain!("dc cvau", high(a));
        maintain!("ic iallu");
        let one = call(high(a)) == *n;
        put(a, give(*n + 1));
        maintain!("dc cvau", high(a));
        maintain!("ic ialluis");
        one && call(high(a)) == *n + 1
    });
    say!("announced for all: {} of 200", good.count());

    // Run by one address, written and announced by another.
    low.map(LOW, 3, a, MEMORY | READ_ONLY | USER);
    let good = (0..200).filter(|n| {
        put(a, give(*n));
        announce(high(a));
        call(LOW) == *n
    });
    say!("run at another address: {} of 200", good.count());

    // EL0, by its own `dc` and `ic`: x1 has the address to run it at, w2 the word, and x3 the address to write and announce it by.
    // That is in the page of the code that writes, and then in another by a second address, among code that a machine may have
    // to replace. If it lets the `ic` through, the CPU knows nothing of what has replaced it.
    set!("sctlr_el1", read!("sctlr_el1") | 1 << 26);
    let c = fresh(1);
    put(c + 4, 0xdac1_43e5); // xpaci x5
    put(c + 8, RET);
    low.set(LOW, 3, 0);
    maintain!("tlbi vaae1is", LOW >> 12);
    low.map(LOW, 3, a, MEMORY | USER);
    low.map(REPLACED, 3, c, MEMORY | USER | READ_ONLY);
    low.map(OTHER, 3, c, MEMORY | USER);
    let own = [
        0xb900_0062_u32, // str w2, [x3]
        0xd50b_7b23,     // dc cvau, x3
        0xd503_3b9f,     // dsb ish
        0xd50b_7523,     // ic ivau, x3
        0xd503_3b9f,     // dsb ish
        0xd503_3fdf,     // isb
        0xd63f_0020,     // blr x1
        0xd401_ffe1,     // svc #0xfff
    ];
    for (n, word) in own.into_iter().enumerate() {
        put(a + 256 + n as u64 * 4, word);
    }
    for (what, run, write) in [
        ("itself", LOW, LOW),
        ("itself at another address", REPLACED, OTHER),
    ] {
        announce(high(a) + 256);
        let good = (0..500).filter(|n| {
            let mut frame = user(LOW + 256, 0, run);
            frame.x[2] = u64::from(give(*n));
            frame.x[3] = write;
            enter(&mut frame);
            frame.x[0] == *n && frame.esr & 0xffff == 0xfff
        });
        say!("changed by el0 {what}: {} of 500", good.count());
    }

    // An instruction right behind the one that announces it, in the same line.
    let ahead = [
        0xb900_0022_u32, // str w2, [x1]
        0xd50b_7b21,
        0xd503_3b9f,
        0xd50b_7521,
        0xd503_3b9f,
        0xd503_3fdf,
        0x5280_0000, // the word that changes
        RET,
    ];
    for (n, word) in ahead.into_iter().enumerate() {
        put(b + 64 + n as u64 * 4, word);
    }
    announce(high(b) + 64);
    let good = (1..500).filter(|n| {
        let answer: u64;
        // SAFETY: the code above, which writes its own page alone.
        unsafe {
            asm!("blr {f}", f = in(reg) high(b) + 64, out("x0") answer, in("x1") high(b) + 88,
                in("x2") u64::from(give(*n)), clobber_abi("C"))
        };
        answer == *n
    });
    say!("changed right ahead: {} of 499", good.count());

    // The same address, another page.
    put(a, give(1));
    put(b, give(2));
    announce(high(a));
    announce(high(b));
    let good = (0..200).filter(|n| {
        let (page, want) = if n % 2 == 0 { (a, 1) } else { (b, 2) };
        low.set(LOW, 3, 0);
        maintain!("tlbi vaae1is", LOW >> 12);
        low.map(LOW, 3, page, MEMORY | READ_ONLY | USER);
        call(LOW) == want
    });
    say!("another page at the address: {} of 200", good.count());

    // As a kernel announces a page: every line, and one DSB for all.
    const LINES: u64 = 256;
    let good = (0..100).filter(|n| {
        for line in 0..LINES {
            put(a + line * 64, give(n + line));
            put(a + line * 64 + 4, RET);
        }
        each_line(high(a), LINES);
        (0..LINES).all(|line| call(high(a) + line * 64) == n + line)
    });
    say!("announced line by line: {} of 100", good.count());

    // One address in two spaces, announced in both of them before the DSB.
    let second = Tables::new(Granule::K16);
    let bits = MEMORY | READ_ONLY | NOT_GLOBAL;
    second.map(LOW, 3, b, bits);
    low.set(LOW, 3, 0);
    maintain!("tlbi vaae1is", LOW >> 12);
    low.map(LOW, 3, a, bits);
    let spaces = [1 << 48 | low.root, 2 << 48 | second.root];
    // Without the DSB of `maintain`.
    let drop_there = |space: u64| {
        set!("ttbr0_el1", space);
        // SAFETY: drops a cache line, which changes no contents.
        unsafe { asm!("ic ivau, {a}", a = in(reg) LOW) };
    };
    let good = (0..200).filter(|n| {
        put(a, give(*n));
        put(b, give(*n + 500));
        for page in [a, b] {
            maintain!("dc cvau", high(page));
        }
        spaces.into_iter().for_each(drop_there);
        // SAFETY: waits for both.
        unsafe { asm!("dsb ish", "isb") };
        let second = call(LOW);
        set!("ttbr0_el1", spaces[0]);
        (call(LOW), second) == (*n, *n + 500)
    });
    say!("announced in two spaces: {} of 200", good.count());
    use_low(low.root);

    others(a, high(a));
}

/// Announces lines of code from an address on.
fn each_line(va: u64, lines: u64) {
    // SAFETY: cleans and drops cache lines, which changes no contents.
    unsafe {
        asm!("mov {a}, {va}", "2:", "dc cvau, {a}", "add {a}, {a}, #64", "cmp {a}, {end}", "b.lo 2b",
            "dsb ish", "mov {a}, {va}", "3:", "ic ivau, {a}", "add {a}, {a}, #64", "cmp {a}, {end}",
            "b.lo 3b", "dsb ish", "isb", a = out(reg) _, va = in(reg) va, end = in(reg) va + lines * 64)
    };
}

/// The other vCPUs run code that this one changes.
fn others(page: u64, va: u64) {
    put(page, give(0));
    // At 128: a `b` that goes to one of two places, which this vCPU changes without telling.
    put(page + 128, branch(1));
    put(page + 132, give(1));
    put(page + 136, RET);
    put(page + 140, give(2));
    put(page + 144, RET);
    announce(va);
    announce(va + 128);
    announce(va + 192);
    PAGE.store(va, SeqCst);
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    for n in 1..=2000 {
        put(page, give(n));
        announce(va);
        VERSION.store(n, SeqCst);
        put(page + 128, branch(if n % 2 == 0 { 1 } else { 3 }));
        announce(va + 128);
        if n % 100 == 0 {
            // Everybody has to have run this one, so that all take part.
            while SEEN[1..].iter().any(|seen| seen.load(SeqCst) < n) {
                spin_loop();
            }
        }
    }
    STOP.store(true, SeqCst);
    while SEEN[1..].iter().any(|seen| seen.load(SeqCst) != u64::MAX) {
        spin_loop();
    }
    say!(
        "changed by another vCPU 2000 times: old {}, strange {}",
        OLD.load(SeqCst),
        STRANGE.load(SeqCst)
    );
}

pub(crate) fn other(cpu: usize) -> ! {
    let va = PAGE.load(SeqCst);
    while !STOP.load(SeqCst) {
        let announced = VERSION.load(SeqCst);
        // SAFETY: only waits, for what was announced to count here.
        unsafe { asm!("isb") };
        let got = call(va);
        if got < announced {
            OLD.fetch_add(1, SeqCst);
        }
        if !(1..=2).contains(&call(va + 128)) {
            STRANGE.fetch_add(1, SeqCst);
        }
        SEEN[cpu].store(got, SeqCst);
    }
    SEEN[cpu].store(u64::MAX, SeqCst);
    cpu_off()
}
