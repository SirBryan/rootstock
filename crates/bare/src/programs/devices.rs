//! Registers of a device, as a driver reaches them: the same few instructions again and again, which a machine may do the
//! first times by other means than the later ones. What an access does to everything but its own register; one place that
//! reaches a device and memory by turns; and an address that is a device's, then memory, another space's or nobody's.
//!
//! **Choices.** Accesses are of the sizes and forms that every machine's device takes: one register, not written back, aligned.
//! What more there is of a device's memory, as its order, no program can see from inside one CPU.
use core::arch::{asm, naked_asm};

use crate::cpu::{FLAGS, Frame, Told, enter, seen, tell_el0, user};
use crate::mmu::{
    ACCESSED, DEVICE, Granule, MEMORY, NOT_GLOBAL, PXN, READ_ONLY, TABLE, Tables, USER, UXN, VALID,
    climb, fresh, reach, use_low,
};

/// The rate of the serial port, in two registers of which no other does anything here: 16 bits, and 6.
const WHOLE: u64 = 0x24;
const PART: u64 = 0x28;
const LOW: u64 = 0x10_0000_0000;
const OURS: u64 = VALID | DEVICE | ACCESSED | PXN | UXN;
/// An access is done by all means there are in so many times.
const ROUNDS: u64 = 5;
/// PSTATE.PAN in its register.
const PAN: u64 = 1 << 22;

/// X0 to X28, and then NZCV.
type All = [u64; 30];
/// Runs one instruction with the first ones, and gives the others that it leaves.
type One = unsafe extern "C" fn(&All, &mut All);

/// An instruction among 29 registers and flags that are in use.
macro_rules! one {
    ($code:expr) => {{
        #[unsafe(naked)]
        unsafe extern "C" fn one(_: &All, _: &mut All) {
            naked_asm!(
                "stp x19, x20, [sp, #-96]!",
                "stp x21, x22, [sp, #16]",
                "stp x23, x24, [sp, #32]",
                "stp x25, x26, [sp, #48]",
                "stp x27, x28, [sp, #64]",
                "stp x29, x30, [sp, #80]",
                "mov x29, x1",
                "mov x30, x0",
                ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28",
                "ldr x\\n, [x30, #8 * \\n]",
                ".endr",
                "cmp x3, x4",
                $code,
                "mrs x30, nzcv",
                ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,30",
                "str x\\n, [x29, #8 * (\\n - \\n / 30)]",
                ".endr",
                "ldp x29, x30, [sp, #80]",
                "ldp x27, x28, [sp, #64]",
                "ldp x25, x26, [sp, #48]",
                "ldp x23, x24, [sp, #32]",
                "ldp x21, x22, [sp, #16]",
                "ldp x19, x20, [sp], #96",
                "ret",
            )
        }
        one as One
    }};
}

/// The same with each register but X28, which has the address.
macro_rules! each {
    ($op:literal) => {
        each!(@ $op, 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27)
    };
    (@ $op:literal, $($n:literal)*) => {
        [$(($n, one!(concat!($op, $n, ", [x28]")))),*]
    };
}

/// A register of the device, by the block that the high half has it in.
fn register(at: u64) -> *mut u32 {
    reach(bare::SERIAL + at)
}

fn write(at: u64, value: u32) {
    // SAFETY: a register of the device that only keeps what is written.
    unsafe { register(at).write_volatile(value) };
}

fn read(at: u64) -> u32 {
    // SAFETY: as above.
    unsafe { register(at).read_volatile() }
}

/// Other bits in every register, but for what `known` says. The flags are those of X3 and X4.
fn registers(seed: u64, known: &[(usize, u64)]) -> All {
    let mut state = seed;
    let mut all = [0; 30].map(|_: u64| {
        state = state
            .wrapping_mul(0x5851_f42d_4c95_7f2d)
            .wrapping_add(0x1405_7b7e_f767_814f);
        state ^ state >> 29
    });
    for &(n, value) in known {
        all[n] = value;
    }
    let (less, no_borrow) = all[3].overflowing_sub(all[4]);
    let overflow = (all[3] ^ all[4]) & (all[3] ^ less);
    all[29] = less >> 63 << 31
        | u64::from(less == 0) << 30
        | u64::from(!no_borrow) << 29
        | overflow >> 63 << 28;
    all
}

/// Runs `one` with these, and says in how many registers it left something else than `after` says.
fn wrong(one: One, before: &All, after: &All) -> usize {
    let mut left = [0; 30];
    // SAFETY: it keeps to the registers that a function may use, and the address in X28 is one of the callers' here.
    unsafe { one(before, &mut left) };
    left.iter()
        .zip(after)
        .filter(|(left, after)| left != after)
        .count()
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    every_register();
    every_form();
    by_turns();
    one_address();
    changes();
    tables_as_a_device();
    two_spaces();
}

fn every_register() {
    let whole = register(WHOLE) as u64;
    let mut bad = 0;
    for (n, one) in each!("ldr w") {
        for round in 0..ROUNDS {
            let value = (n as u64 * 0x111 + round) * 7 % 0x1_0000;
            write(WHOLE, value as u32);
            let before = registers(n as u64 + round * 100, &[(28, whole)]);
            // Those that the flags come from are compared before the load.
            let mut after = before;
            after[n] = value;
            bad += wrong(one, &before, &after);
        }
    }
    say!("a load to each register: {bad} registers or flags are not as they should be");
    let mut bad = 0;
    for (n, one) in each!("str w") {
        for round in 0..ROUNDS {
            let value = (n as u64 * 0x123 + round) * 5 % 0x1_0000;
            let before = registers(n as u64 + round * 100, &[(28, whole), (n, value)]);
            write(WHOLE, !value as u32 & 0xffff);
            bad += wrong(one, &before, &before);
            bad += usize::from(u64::from(read(WHOLE)) != value);
        }
    }
    say!("a store of each register: {bad} registers, flags or stores are not as they should be");
}

fn every_form() {
    let whole = register(WHOLE) as u64;
    write(WHOLE, 0x8a93);
    for (what, one, value) in [
        ("ldr w5", one!("ldr w5, [x28]"), 0x8a93),
        ("ldrh w5", one!("ldrh w5, [x28]"), 0x8a93),
        ("ldrsh w5", one!("ldrsh w5, [x28]"), 0xffff_8a93),
        ("ldrsh x5", one!("ldrsh x5, [x28]"), 0xffff_ffff_ffff_8a93),
        ("ldrb w5", one!("ldrb w5, [x28]"), 0x93),
        ("ldrsb w5", one!("ldrsb w5, [x28]"), 0xffff_ff93),
        ("ldrsb x5", one!("ldrsb x5, [x28]"), 0xffff_ffff_ffff_ff93),
        ("ldrsw x5", one!("ldrsw x5, [x28]"), 0x8a93),
        (
            "a register's distance",
            one!("ldr w5, [x28, w6, uxtw #2]"),
            0x3a,
        ),
        ("a distance", one!("ldr w5, [x28, #4]"), 0x3a),
        (
            "one before",
            one!("ldur w5, [x28, #-12]"),
            read(0x18).into(),
        ),
        (
            "two in a row",
            one!("ldr w5, [x28]\nldr w5, [x28, #4]"),
            0x3a,
        ),
        ("its own address", one!("mov x5, x28\nldr w5, [x5]"), 0x8a93),
        (
            "the flags' own",
            one!("cset w5, hs\nldr w5, [x28]\nsub x5, x5, #1"),
            0x8a92,
        ),
    ] {
        write(PART, 0x3a);
        let mut bad = 0;
        for round in 0..ROUNDS {
            let before = registers(round, &[(28, whole), (6, 1)]);
            let mut after = before;
            after[5] = value;
            bad += wrong(one, &before, &after);
        }
        say!("{what}: {bad} registers are not as they should be");
    }
    let (nothing, zero) = (one!("ldr wzr, [x28]"), one!("str wzr, [x28]"));
    let mut bad = 0;
    for round in 0..ROUNDS {
        let before = registers(round, &[(28, whole)]);
        write(WHOLE, 0x8a93);
        bad += wrong(nothing, &before, &before);
        bad += usize::from(read(WHOLE) != 0x8a93);
        bad += wrong(zero, &before, &before);
        bad += usize::from(read(WHOLE) != 0);
    }
    say!("wzr: {bad} registers are not as they should be");
}

/// One load and one store, whose address is a device's or in memory.
fn by_turns() {
    let words = [fresh(1), fresh(1)].map(|at| reach::<u32>(at + WHOLE));
    let places = [
        [register(WHOLE), words[0], register(PART), words[1]],
        [register(WHOLE), register(PART), words[0], words[0]],
        [words[1], words[1], register(PART), register(WHOLE)],
    ];
    let (load, store) = (one!("ldr w7, [x28]"), one!("str w8, [x28]"));
    let mut bad = 0;
    for round in 0..ROUNDS * 12 {
        let place = places[round as usize / 4 % 3][round as usize % 4];
        let value = round * 5 % 0x40;
        let before = registers(round, &[(28, place as u64), (8, value)]);
        bad += wrong(store, &before, &before);
        // SAFETY: a register of the device, or a word that nobody else has.
        bad += usize::from(u64::from(unsafe { place.read_volatile() }) != value);
        let mut after = before;
        after[7] = value;
        bad += wrong(load, &before, &after);
    }
    say!("a device and memory by turns: {bad} are not as they should be");
}

/// What one instruction at EL1 did: where it was, X0 behind it, and the exception that it raised.
macro_rules! done {
    ($code:literal, $a:expr, $b:expr) => {{
        crate::cpu::forget();
        let (at, x0): (u64, u64);
        // SAFETY: a load or a store of what no compiled code uses, or an exception, whose handler keeps all registers.
        unsafe {
            asm!("adr x9, 2f", "msr nzcv, x10", "2:", $code, out("x9") at, in("x10") FLAGS,
                inout("x0") $a => x0, in("x1") $b, options(nostack))
        };
        (at, x0, seen())
    }};
}

/// So many times one after the other, and nothing of a device between them.
const IN_A_ROW: usize = 3;

fn tell(what: &str, all: &[(u64, u64, Option<Frame>); IN_A_ROW]) {
    for &(at, x0, frame) in all {
        match frame {
            Some(frame) => say!("{what}: {}", Told { frame, at }),
            None => say!("{what}: nothing, x0 {x0:#x}"),
        }
    }
}

/// The same instructions for all that an address can be, one after the other.
fn one_address() {
    #[inline(never)]
    fn load(at: u64) {
        let mut all = [(0, 0, None); IN_A_ROW];
        for done in &mut all {
            *done = done!("ldr w0, [x0]", at, 0_u64);
        }
        tell("a load", &all);
    }
    #[inline(never)]
    fn store(at: u64, value: u64) {
        let mut all = [(0, 0, None); IN_A_ROW];
        for (done, value) in all.iter_mut().zip(value..) {
            *done = done!("str w1, [x0]", at, value);
        }
        tell("a store", &all);
    }
    #[inline(never)]
    fn program(at: u64, value: u64) {
        let code = [el0_code!("ldr w0, [x0]"), el0_code!("str w1, [x0]")];
        for (what, code) in ["a load", "a store"].into_iter().zip(code) {
            let mut frames = [user(code, at, value); IN_A_ROW];
            for frame in &mut frames {
                enter(frame);
            }
            for frame in &frames {
                tell_el0(what, code, frame);
            }
        }
    }
    let (low, other) = (Tables::new(Granule::K16), Tables::new(Granule::K16));
    use_low(low.root);
    let memory = fresh(1);
    let word = reach::<u32>(memory + WHOLE);
    // SAFETY: memory that nobody else has.
    unsafe { word.write_volatile(0x6d65) };
    let at = LOW + WHOLE;
    let change = |level, entry: u64| {
        low.set(LOW, level, 0);
        maintain!("tlbi vaae1is", LOW >> 12 & ((1 << 44) - 1));
        maintain!("dc civac", word as u64);
        low.set(LOW, level, entry);
    };
    let page = |physical, bits| physical | bits | TABLE;
    for (n, (what, entry)) in (1..).zip([
        ("a device", page(bare::SERIAL, OURS)),
        ("memory", page(memory, MEMORY)),
        ("the device again", page(bare::SERIAL, OURS)),
        (
            "the device to read only",
            page(bare::SERIAL, OURS | READ_ONLY),
        ),
        ("nothing", 0),
        (
            "the device, not accessed yet",
            page(bare::SERIAL, OURS & !ACCESSED),
        ),
        ("the device for a program", page(bare::SERIAL, OURS | USER)),
        ("the device for the kernel", page(bare::SERIAL, OURS)),
        ("memory as a device", page(memory, OURS)),
        (
            "memory as a device, for a program",
            page(memory, OURS | USER),
        ),
    ]) {
        change(3, entry);
        let value = n * 0x100;
        say!("{what}");
        write(WHOLE, value as u32 + 0x80);
        load(at);
        store(at, value);
        load(at);
        program(at, value + 0x10);
        set!("s3_0_c4_c2_3", PAN);
        load(at);
        set!("s3_0_c4_c2_3", 0);
        // What a device's accesses wrote is in no cache.
        maintain!("dc civac", word as u64);
        // SAFETY: as above.
        let memory = unsafe { word.read_volatile() };
        say!("the device has {:#x}, the memory {memory:#x}", read(WHOLE));
    }
    // By another table, whose entry for the address is memory's.
    change(3, page(bare::SERIAL, OURS));
    load(at);
    other.map(LOW, 3, memory, MEMORY);
    // SAFETY: an entry of a table of ours.
    let next = unsafe { other.place(LOW, 2).read_volatile() };
    change(2, next);
    say!("another table");
    load(at);
    store(at, 0xa00);
}

/// An address that is a device's and memory by turns, with nothing but the change between two loads of one place.
fn changes() {
    let load = one!("ldr w9, [x28]");
    let memory = fresh(1);
    let low = Tables::new(Granule::K16);
    use_low(low.root);
    // SAFETY: memory that nobody else has.
    unsafe { reach::<u32>(memory + WHOLE).write_volatile(0x99) };
    write(WHOLE, 0x77);
    let mut bad = 0;
    for round in 0..ROUNDS * 4 {
        let (entry, value) = [
            (bare::SERIAL | OURS | TABLE, 0x77),
            (memory | MEMORY | TABLE, 0x99),
        ][round as usize % 2];
        low.set(LOW, 3, 0);
        maintain!("tlbi vaae1is", LOW >> 12 & ((1 << 44) - 1));
        low.set(LOW, 3, entry);
        for _ in 0..2 {
            let before = registers(round, &[(28, LOW + WHOLE)]);
            let mut after = before;
            after[9] = value;
            bad += wrong(load, &before, &after);
        }
    }
    say!("a device's page and memory's by turns: {bad} registers are not as they should be");
}

/// A table that is written by the stores of a device's memory, after many times a `TLBI` of everything for which nothing had
/// changed: whoever remembers what tables say has to see these stores too.
fn tables_as_a_device() {
    const TABLES: u64 = LOW + (1 << 30);
    let (load, store) = (one!("ldr w9, [x28]"), one!("str x8, [x28]"));
    let low = Tables::new(Granule::K16);
    use_low(low.root);
    let frames = [1, 2].map(|value| {
        let frame = fresh(1);
        // SAFETY: memory that nobody else has.
        unsafe { reach::<u32>(frame).write_volatile(value) };
        frame
    });
    let entry = low.place(LOW, 3) as u64;
    let table = entry & !(Granule::K16.page() - 1);
    low.map(TABLES, 3, table - reach::<u8>(0) as u64, OURS);
    let mut bad = 0;
    for round in 0..ROUNDS {
        for value in [0, frames[round as usize % 2] | MEMORY | TABLE] {
            // What these stores write is in no cache.
            maintain!("dc civac", entry);
            let before = registers(round, &[(28, TABLES + (entry - table)), (8, value)]);
            bad += wrong(store, &before, &before);
            maintain!("dc civac", entry);
            maintain!("tlbi vmalle1");
        }
        // As long as nothing changes, nobody has to look at them.
        for _ in 0..50 {
            let before = registers(round, &[(28, LOW)]);
            let mut after = before;
            after[9] = round % 2 + 1;
            bad += wrong(load, &before, &after);
            maintain!("tlbi vmalle1");
        }
    }
    say!("tables written as a device's memory: {bad} registers are not as they should be");
}

/// Two programs' spaces, with a device and memory at one address, and nothing said to the TLB between them.
fn two_spaces() {
    let load = one!("ldr w9, [x28]");
    let memory = fresh(1);
    let spaces = [bare::SERIAL, memory].map(|at| {
        let tables = Tables::new(Granule::K16);
        let kind = if at == memory { MEMORY } else { OURS };
        tables.map(LOW, 3, at, kind | NOT_GLOBAL);
        tables.root
    });
    // SAFETY: memory that nobody else has.
    unsafe { reach::<u32>(memory + WHOLE).write_volatile(1) };
    write(WHOLE, 0);
    // The last pages at that address were every space's.
    maintain!("tlbi vmalle1");
    let mut bad = 0;
    for round in 0..ROUNDS * 4 {
        let space = round / 2 % 2;
        set!("ttbr0_el1", spaces[space as usize] | (space + 1) << 48);
        let before = registers(round, &[(28, LOW + WHOLE)]);
        let mut after = before;
        after[9] = space;
        bad += wrong(load, &before, &after);
    }
    say!("a device in one space and memory in another: {bad} registers are not as they should be");
}
