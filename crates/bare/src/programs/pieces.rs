//! Much code, that lies as macOS's shared library cache does: in pieces of up to 125 MiB, with 1.1 to 4 MiB between two of them
//! where nothing is mapped, all at multiples of 16 KiB and no larger power of two.
//!
//! A machine that puts code of its own near the program's, within a branch's reach, has these gaps for it and nothing else. A
//! function lies in each of some thousand pages of 4 KiB, spread over all pieces, with four instructions that such a machine may do by
//! other means, as many as such a page of macOS has. Each function mixes the address that it finds itself at into the result. The
//! time of a call is told, and that with much room between the pieces.
//!
//! Then the gaps get code too, by entries of page tables that said nothing before, so without a `TLBI`. Whoever had something of
//! its own there has to leave, and all functions, old and new, have to be what they are.
use super::{EFFORT, now};
use crate::cpu::{DONE, SVC, enter, user};
use crate::mmu::{Granule, MEMORY, PXN, Tables, USER, UXN, climb, fresh, reach, settle, use_low};

const PAGE: u64 = 1 << 14;
/// Each has its own copy, where copies are made.
const PART: u64 = 1 << 12;
const MIB: u64 = 1 << 20;
/// Not a multiple of 32 KiB.
const LOW: u64 = 0x10_0000_0000 + 1639 * PAGE;
/// Each piece's length, and that of the gap behind it, in pages of 16 KiB, and how many functions there are in it. Of an hour of macOS
/// some 90,000 pages of 4 KiB had run, 2,700 for each of 35 pieces if they are spread evenly.
const PIECES: [(u64, u64, u64); 4] = [
    (8000, 71, 1200),
    (7987, 183, 8000),
    (7951, 256, 2700),
    (7993, 119, 5300),
];
const CALLED: u64 = 1200 + 8000 + 2700 + 5300;
const LISTS: u64 = (CALLED * 8 + 8).div_ceil(PAGE);
/// The functions that the gaps get, one for each part of a page.
const FILLING: u64 = (71 + 183 + 256 + 119) * PAGE / PART;
const FILLINGS: u64 = (FILLING * 8 + 8).div_ceil(PAGE);
/// The gaps of the other layout.
const FAR: u64 = 2 * 128 * MIB / PAGE;
/// The program that calls them all, and its data.
const CALLER: u64 = 0x20_0000_0000;
const LIST: u64 = CALLER + 64 * PAGE;
/// The pages of memory that all the code is.
const BODIES: u64 = 64;

const RET: u32 = 0xd65f_03c0;
/// Behind the prologue, x0 is the result so far and x1 16 aligned bytes of data.
const FUNCTION: [u32; 12] = [
    0x1000_0005, // adr x5, .
    0xca05_0000, // eor x0, x0, x5
    0xf820_0024, // ldadd x0, x4, [x1]
    0xcac4_5c00, // eor x0, x0, x4, ror #23
    0xa901_1020, // stp x0, x4, [x1, #16]
    0xa941_0c22, // ldp x2, x3, [x1, #16]
    0x8b03_0440, // add x0, x2, x3, lsl #1
    0xc8e4_fc20, // casal x4, x0, [x1]
    0x8b04_0c00, // add x0, x0, x4, lsl #3
    0xa902_0022, // stp x2, x0, [x1, #32]
    0xd280_0006, // mov x6, #0, or the number of the function
    RET,
];
/// x0 is the list of functions, which ends with 0, and x1 their data.
const CALLS: [u32; 8] = [
    0xaa00_03f4, // mov x20, x0
    0xaa1f_03e0, // mov x0, xzr
    0xf840_8688, // ldr x8, [x20], #8
    0xb400_0068, // cbz x8, 3
    0xd63f_0100, // blr x8
    0x17ff_fffd, // b -3
    0xd401_ffe1, // svc #DONE
    0,
];
const _: () = assert!(DONE == 0xfff);

fn write(at: u64, word: u32) {
    // SAFETY: a page of ours, which nothing runs yet.
    unsafe { reach::<u32>(at).write_volatile(word) };
}

fn code(at: u64, len: u64) {
    for line in (at..at + len).step_by(16) {
        maintain!("dc cvau", reach::<u8>(line) as u64);
    }
    maintain!("ic ialluis");
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let bodies = fresh(BODIES);
    for part in 0..BODIES * PAGE / PART {
        for word in 0..PART / 4 {
            let what = match FUNCTION.get(word as usize) {
                Some(0xd280_0006) => 0xd280_0006 | (part as u32) << 5,
                Some(&word) => word,
                None => FUNCTION[6],
            };
            write(bodies + part * PART + word * 4, what);
        }
    }
    code(bodies, BODIES * PAGE);
    let caller = fresh(1);
    for (n, word) in CALLS.iter().enumerate() {
        write(caller + 4 * n as u64, *word);
    }
    code(caller, PAGE);
    let lists = fresh(LISTS);
    let fillings = fresh(FILLINGS);
    let data = fresh(1);
    for (name, gap) in [("as in macOS", None), ("far apart", Some(FAR))] {
        let low = Tables::new(Granule::K16);
        low.map(CALLER, 3, caller, MEMORY | USER | PXN);
        let its = MEMORY | USER | PXN | UXN;
        for page in 0..LISTS {
            low.map(LIST + page * PAGE, 3, lists + page * PAGE, its);
        }
        let more = LIST + 32 * PAGE;
        for page in 0..FILLINGS {
            low.map(more + page * PAGE, 3, fillings + page * PAGE, its);
        }
        let last = LIST + 64 * PAGE;
        low.map(last, 3, data, its);
        let mut at = LOW;
        let mut next = 0;
        for (piece, (len, behind, called)) in PIECES.into_iter().enumerate() {
            for page in 0..len {
                low.map(
                    at + page * PAGE,
                    3,
                    bodies + (page * 13 + piece as u64) % BODIES * PAGE,
                    MEMORY | USER | PXN,
                );
            }
            // All over the piece, and one after the other in no order.
            for n in 0..called {
                let which = (n * 1009 + 7) % called;
                let part = which * (len * PAGE / PART) / called;
                // Those of all pieces by turns, by a step that has no factor in common with their number.
                let to = lists + next * 5471 % CALLED * 8;
                next += 1;
                // SAFETY: as above.
                unsafe { reach::<u64>(to).write_volatile(at + part * PART) };
            }
            at += (len + gap.unwrap_or(behind)) * PAGE;
        }
        use_low(low.root);
        // SAFETY: as above.
        unsafe { reach::<u8>(data).write_bytes(0, 64) };
        let mut all = 0u64;
        let rounds = 1 + EFFORT.load(core::sync::atomic::Ordering::SeqCst) * 4;
        let (mut first, mut rest) = (0, 0);
        for round in 0..rounds {
            let since = now();
            let result = call(LIST, last);
            let took = now() - since;
            if round == 0 {
                first = took;
            } else {
                rest += took;
            }
            all = all.rotate_left(9) ^ result;
        }
        say!("{name}: {all:#018x}");
        let ns = |ticks: u64, rounds: u64| {
            ticks * 1000 / (CALLED * rounds) * 1_000_000 / read!("cntfrq_el0")
        };
        say!(
            "# {name}: a call took {} ns the first time, then {}",
            ns(first, 1),
            ns(rest, rounds - 1)
        );
        if gap.is_some() {
            continue;
        }
        let (mut at, mut next) = (LOW, 0);
        for (len, behind, _) in PIECES {
            at += len * PAGE;
            for page in 0..behind {
                let body = bodies + page * 7 % BODIES * PAGE;
                low.map(at + page * PAGE, 3, body, MEMORY | USER | PXN);
                for part in (0..PAGE).step_by(PART as usize) {
                    let to = fillings + next * 1009 % FILLING * 8;
                    next += 1;
                    // SAFETY: as above.
                    unsafe { reach::<u64>(to).write_volatile(at + page * PAGE + part) };
                }
            }
            at += behind * PAGE;
        }
        settle();
        say!("{name}, the gaps: {:#018x}", call(more, last));
        say!(
            "{name}, all but the gaps once more: {:#018x}",
            call(LIST, last)
        );
    }
}

/// What the functions of the list at `list` come to.
fn call(list: u64, data: u64) -> u64 {
    let mut frame = user(CALLER, list, data);
    enter(&mut frame);
    if frame.class() != SVC {
        say!("ended with esr {:08x} at {:x}", frame.esr, frame.elr);
    }
    frame.x[0]
}
