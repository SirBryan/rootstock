//! The AES engine of QEMU's `vmapple` board, as macOS uses it: how long one of its commands takes, with 40 accesses to the engine and an
//! interrupt. It needs a machine that has the engine.
//!
//! With [`bare::COMPARED`] or more in the upper half of `x0` it is a test instead, which says what the engine answers and what is in memory
//! then: at first the things that macOS does, then one that it doesn't, by how much more it is, and then the first ones again. Whoever
//! answers has to say the same: QEMU, the monitor, or the one and then the other.
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cases::common::Line;
use crate::cases::{Samples, now};
use crate::cpu::{Frame, hook};
use crate::gic::{self, GROUP, get, put};
use crate::mmu::{ACCESSED, DEVICE, Granule, HIGH, PXN, Tables, UXN, VALID, climb, fresh, reach};
use crate::programs::EFFORT;
use crate::psci;

const ENGINE: u64 = 0x3022_0000;
const INTERRUPT: u64 = 50;

/// Registers.
const CONTROL: u64 = 0x08;
const STATUS: u64 = 0x18;
const MASK: u64 = 0x1c;
const STATE: u64 = 0x24;
const FLAG: u64 = 0x30;
const QUEUE: u64 = 0x200;

/// In the status: a command that asked for an interrupt is done.
const DONE: u32 = 0x20;

/// Words of the queue: a key of the machine's to encrypt with and to decrypt with.
const ENCRYPT: u32 = 0x1191_0000;
const DECRYPT: u32 = 0x1181_0000;
const CHAIN: u32 = 0x2000_0000;
const DATA: u32 = 0x5000_0000;
const STORE: u32 = 0x6000_0000;
const TELL: u32 = 0x8000_0000;
const INTERRUPTS: u32 = 0x0800_0000;

/// Bytes of each place in memory.
const PLACE: u64 = 0x1_0000;

/// How many interrupts were taken, and by the other vCPU: what it saw then.
static CAME: AtomicU64 = AtomicU64::new(0);
/// How many were taken once more, as the interrupt controller hears of a line that has fallen a moment later. No fault, but none that is waited for.
static AGAIN: AtomicU64 = AtomicU64::new(0);
static SEEN: Line = Line::new();
/// Where the other vCPU is to look at an interrupt.
static LOOK_AT: Line = Line::new();

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let tables = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_c000,
    };
    let block = Granule::K16.entry(2);
    let at = ENGINE / block * block;
    tables.map(HIGH + at, 2, at, VALID | DEVICE | ACCESSED | PXN | UXN);
    gic::start();
    gic::join();
    gic::mark(GROUP, INTERRUPT);
    gic::set_priority(INTERRUPT, 0xa0);
    gic::route(INTERRUPT, 0);
    let from = fresh(3 * PLACE.div_ceil(1 << 14));
    let places = Places {
        from,
        to: from + PLACE,
        saved: from + 2 * PLACE,
    };
    match EFFORT.load(SeqCst) {
        which if which >= bare::COMPARED => compare(&places, which - bare::COMPARED),
        _ => measure(&places),
    }
}

/// Physical addresses.
struct Places {
    from: u64,
    to: u64,
    saved: u64,
}

fn queue(words: &[u32]) {
    for &word in words {
        put(ENGINE + QUEUE, word);
    }
}

/// So many bytes from one place to another.
fn data(len: u32, from: u64, to: u64) -> [u32; 4] {
    let high = (from >> 32) << 16 | to >> 32;
    [DATA | len, high as u32, from as u32, to as u32]
}

fn begin() {
    for (at, value) in [(STATUS, 0), (MASK, 0x3_effe), (0x20, 0x40), (CONTROL, 1)] {
        put(ENGINE + at, value);
    }
}

fn end() {
    for (at, value) in [(CONTROL, 2), (MASK, 0), (STATUS, 0)] {
        put(ENGINE + at, value);
    }
}

/// One command as macOS gives it: three parts of data, of which two are short, and an interrupt at the end.
fn command(places: &Places, number: u32) {
    get(ENGINE + 0xc);
    get(ENGINE + STATUS);
    begin();
    let part = |words: &[u32]| {
        get(ENGINE + STATE);
        get(ENGINE + STATE);
        queue(words);
    };
    part(&[DECRYPT, CHAIN, 1, 2, 3, number]);
    part(&data(0x1000, places.from, places.to));
    part(&[TELL | 0x100]);
    let high = (places.saved >> 32) as u32;
    part(&[
        STORE | high,
        places.saved as u32,
        TELL | INTERRUPTS | number & 0xff,
    ]);
}

fn take(_: &mut Frame) {
    let interrupt = gic::acknowledge();
    let at = LOOK_AT.get();
    // SAFETY: memory of its own that is mapped.
    let there = (at != 0).then(|| unsafe { reach::<u64>(at).read_volatile() });
    if get(ENGINE + STATUS) & DONE == 0 {
        AGAIN.fetch_add(1, SeqCst);
        return gic::end(interrupt);
    }
    if let Some(there) = there {
        SEEN.set(there);
    }
    put(ENGINE + STATUS, DONE);
    get(ENGINE + FLAG);
    put(ENGINE + CONTROL, 2);
    put(ENGINE + MASK, 0);
    get(ENGINE + STATE);
    get(ENGINE + STATUS);
    put(ENGINE + STATUS, 0);
    gic::end(interrupt);
    CAME.fetch_add(1, SeqCst);
}

fn unmask() {
    // SAFETY: the handler keeps all registers.
    unsafe { core::arch::asm!("msr daifclr, #2", "isb", options(nostack)) };
}

/// Waits for the interrupt behind so many.
fn wait(known: u64) -> bool {
    let since = now();
    while CAME.load(SeqCst) == known {
        if now() - since > read!("cntfrq_el0") * 2 {
            return false;
        }
    }
    true
}

fn measure(places: &Places) {
    hook(Some(take));
    gic::mark(gic::ENABLE, INTERRUPT);
    unmask();
    let mut samples = Samples::begin("a command for the AES engine, with 4 KiB");
    let mut number = 0;
    while !samples.is_full() {
        let since = now();
        for _ in 0..4 {
            let known = CAME.load(SeqCst);
            command(places, number);
            if !wait(known) {
                return say!("an interrupt was lost");
            }
            number += 1;
        }
        samples.add(now() - since, 4);
    }
    samples.tell();
    say!("{number} commands, {} interrupts", CAME.load(SeqCst));
}

/// Has the first bytes of what each command writes looked at by another vCPU, when that takes the interrupt.
fn from_elsewhere(places: &Places) {
    psci::start(1);
    SEEN.wait_for(|it| it == u64::MAX);
    gic::route(INTERRUPT, 1);
    gic::mark(gic::ENABLE, INTERRUPT);
    let mut right = 0;
    for round in 0..500 {
        let known = CAME.load(SeqCst);
        for (at, value) in [(places.from, round), (places.to, 0)] {
            fill(at, 8, move |_| value as u8);
        }
        begin();
        queue(&[ENCRYPT, CHAIN, 1, 2, 3, round]);
        queue(&data(0x1000, places.from, places.from + 0x4000));
        queue(&[DECRYPT]);
        LOOK_AT.set(places.to + 0xff8);
        fill(places.to + 0xff8, 8, |_| 0xee);
        queue(&data(0x1000, places.from + 0x4000, places.to));
        queue(&[TELL | INTERRUPTS | 1]);
        if !wait(known) {
            return say!("an interrupt was lost");
        }
        // SAFETY: memory of its own.
        right +=
            u32::from(SEEN.get() == unsafe { reach::<u64>(places.from + 0xff8).read_volatile() });
    }
    say!("another vCPU saw the end of {right} of 500 data at its interrupt");
    let (came, again) = (CAME.load(SeqCst), AGAIN.load(SeqCst));
    if (came, again) != (500, 0) {
        say!("{came} interrupts, and {again} taken once more");
    }
}

/// What the other vCPU does.
pub(crate) fn other() -> ! {
    gic::join();
    hook(Some(take));
    SEEN.set(u64::MAX);
    unmask();
    loop {
        core::hint::spin_loop();
    }
}

fn fill(at: u64, len: u64, with: impl Fn(u64) -> u8) {
    for n in 0..len {
        // SAFETY: memory of its own that is mapped.
        unsafe { reach::<u8>(at + n).write_volatile(with(n)) };
    }
}

fn tell(what: &str, at: u64, len: u64) {
    let byte = |n: u64| {
        // SAFETY: memory of its own that is mapped.
        unsafe { reach::<u8>(at + n).read_volatile() }
    };
    let first: [u8; 16] = core::array::from_fn(|n| byte(n as u64));
    // FNV-1a.
    let sum = (0..len).fold(0xcbf2_9ce4_8422_2325, |sum: u64, n| {
        (sum ^ u64::from(byte(n))).wrapping_mul(0x100_0000_01b3)
    });
    say!("  {what}: {first:02x?}, {len} have {sum:016x}");
}

fn look(what: &str) {
    let row = [0xc, STATUS, MASK, STATE, FLAG].map(|at| get(ENGINE + at));
    let line = get(bare::GICD + gic::PEND + 4) >> (INTERRUPT - 32) & 1;
    say!("  {what}: {row:08x?}, the line is {line}");
}

fn compare(places: &Places, which: u64) {
    let Places { from, to, saved } = *places;
    let fresh_data = || {
        fill(from, PLACE, |n| (n >> 4) as u8 ^ n as u8);
        fill(to, PLACE, |_| 0xee);
    };
    let known = |what: &str| {
        say!("{what}");
        fresh_data();
        look("before");
        begin();
        look("begun");
        // By the key and with the beginning that were there.
        queue(&data(64, from, to));
        tell("as it was", to, 80);
        queue(&[ENCRYPT, CHAIN, 1, 2, 3, 4]);
        // The same as what it is chained to.
        fill(from, 16, |n| if n % 4 == 0 { n as u8 / 4 + 1 } else { 0 });
        queue(&data(16, from, to));
        tell("the one of zeros", to, 16);
        fill(from, 16, |n| n as u8);
        for len in [16, 0x1000, 0x4000] {
            queue(&data(len, from, to));
            tell("encrypted", to, 0x4010);
        }
        queue(&[TELL | 0x100, DECRYPT]);
        look("a flag");
        queue(&data(0x4000, to, to));
        tell("back in its place", to, 0x4010);
        queue(&[CHAIN, 5, 6, 7, 8]);
        queue(&data(0x1000, from, from + 0x1000));
        tell("beside it", from + 0x1000, 0x1010);
        queue(&[STORE | (saved >> 32) as u32, saved as u32]);
        tell("the beginning", saved, 32);
        queue(&[TELL | INTERRUPTS | 0x23]);
        look("an interrupt");
        put(ENGINE + MASK, 0);
        look("hidden");
        put(ENGINE + MASK, 0x20);
        look("shown");
        put(ENGINE + STATUS, !0x20);
        look("another cleared");
        put(ENGINE + STATUS, 0x20);
        look("cleared");
        end();
        look("ended");
    };
    // Its key and its beginning are what the first data goes by.
    queue(&[ENCRYPT, CHAIN, 9, 9, 9, 9]);
    known("macOS's");
    fresh_data();
    begin();
    say!("number {which}");
    match which {
        0 => return from_elsewhere(places),
        1 => {
            queue(&[0x1091_0000]);
            queue(&[0, 1, 2, 3, 4, 5, 6, 7].map(|n| 0x0302_0100 + 0x0404_0404 * n));
            queue(&data(32, from, to));
        }
        2 => queue(&data(64, from, from + 16)),
        3 => queue(&data(0x8000, from, to)),
        4 => queue(&[TELL | INTERRUPTS | 0x2b_cdef]),
        5 => {
            get(ENGINE + 0x40);
        }
        6 => put(ENGINE + 0x10, 1),
        // In the middle of one.
        7 => {
            let words = data(48, from, to);
            queue(&words[..2]);
            get(ENGINE + 0x44);
            queue(&words[2..]);
        }
        // While an interrupt is up, and while a hidden one is, with another flag behind it.
        8 => {
            queue(&[TELL | INTERRUPTS | 0x31]);
            look("up");
            get(ENGINE + 0x40);
        }
        9 => {
            put(ENGINE + MASK, 0);
            queue(&[TELL | INTERRUPTS | 0x31, TELL | 0x32]);
            look("hidden");
            get(ENGINE + 0x40);
            look("and then");
            put(ENGINE + MASK, 0x20);
        }
        // Keys of 128 bits that come with the command, and the machine's again behind them.
        11 => {
            for (command, to) in [(0x1011_0000, to), (0x1001_0000, to + 64)] {
                queue(&[command, 0x0302_0100, 0x0706_0504, 0x0b0a_0908, 0x0f0e_0d0c]);
                queue(&data(48, from, to));
            }
            queue(&[ENCRYPT]);
            queue(&data(48, from, to + 128));
        }
        10 => queue(&[CHAIN | 1 << 26, 1, 2, 3, 4]),
        _ => return say!("there is no such"),
    }
    look("then");
    tell("to", to, PLACE);
    tell("from", from, PLACE);
    put(ENGINE + STATUS, 0x20);
    end();
    known("macOS's again");
}
