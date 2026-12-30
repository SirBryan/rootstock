//! Entries of page tables that change without a `TLBI` while they are used. The CPU may go by the old entry or by the new one, and
//! which it was is up to nobody. But an access is done or faults for what an entry says, and code comes to its end.
//!
//! A kernel clears the access flag of pages so, to find out which are still used, and takes the fault later.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::EFFORT;
use crate::cpu::{DONE, Frame, SVC, enter, hook, step_over, user};
use crate::mmu::{
    ACCESSED, Granule, HIGH, MEMORY, TABLE, Tables, USER, climb, fresh, reach, settle, use_low,
};
use crate::psci::cpu_off;

/// Behind the memory, where the high half has nothing.
const FREE: u64 = HIGH + 0x10_0000_0000;
const CODE: u64 = 0x20_0000_0000;
const DATA: u64 = 0x10_0000_0000;
const ADDS: u64 = 40_000;
const ROUNDS: u64 = 32;
const VALUE: u64 = 77;
/// `ldr x2, [x0]`, sixteen `add x3, x3, #1`, `svc #0xfff`. A machine that makes code of its own may read a load again once it faults, and keep
/// the words only of what is short.
const WORDS: [u32; 18] = {
    let mut words = [0x9100_0463; 18];
    (words[0], words[17]) = (0xf940_0002, 0xd401_ffe1);
    words
};
/// The classes of a fetch and of an access at EL0 that faulted.
const FETCH_EL0: u64 = 0x20;
const ACCESS_EL0: u64 = 0x24;
/// The kinds of fault in ESR_EL1's status, without the level.
const KIND: u64 = 0x3c;
const NOT_MAPPED: u64 = 0x04;
const NOT_ACCESSED: u64 = 0x08;

/// The place of the entry that comes and goes, and 0 once it is to stay.
static PLACE: AtomicU64 = AtomicU64::new(0);
static READY: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
/// Accesses that faulted as the entry was away, and for any other reason, with the status of the last such.
static AWAY: AtomicU64 = AtomicU64::new(0);
static OTHERWISE: AtomicU64 = AtomicU64::new(0);
static STATUS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let low = Tables::new(Granule::K16);
    use_low(low.root);
    an_entry_comes_and_goes();
    let ends = |&round: &u64| ends(&low, 2 * round, true) && ends(&low, 2 * round + 1, false);
    let ended = (0..ROUNDS).filter(ends).count();
    say!(
        "code whose access flag is cleared, and that then loads: {ended} of {ROUNDS} came to the end"
    );
}

/// Another vCPU takes an entry away and gives the same one back, while this one adds to a number there that is not aligned. A machine
/// may do such an access in several steps, and look the address up in each.
fn an_entry_comes_and_goes() {
    let high = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_f000,
    };
    let frame = fresh(1);
    high.map(FREE, 3, frame, MEMORY);
    PLACE.store(high.place(FREE, 3) as u64, SeqCst);
    crate::psci::start(1);
    while READY.load(SeqCst) == 0 {
        spin_loop();
    }
    hook(Some(faulted));
    let adds = ADDS * EFFORT.load(SeqCst);
    for _ in 0..adds {
        // SAFETY: adds to a number in a page of ours, inside 16 bytes. If the page isn't there, the handler goes on behind it.
        unsafe {
            asm!(".arch_extension lse", "ldadd {one}, {old}, [{at}]", one = in(reg) 1_u64, old = out(reg) _,
                at = in(reg) FREE + 4)
        };
    }
    hook(None);
    PLACE.store(0, SeqCst);
    while LEFT.load(SeqCst) == 0 {
        spin_loop();
    }
    // SAFETY: a page of ours, which nobody else uses any more.
    let sum = unsafe { reach::<u64>(frame + 4).read_unaligned() };
    let [away, otherwise, status] = [&AWAY, &OTHERWISE, &STATUS].map(|n| n.load(SeqCst));
    say!(
        "an entry that comes and goes: {otherwise} faults for another reason, the last {status:#x}; {} sums lost",
        adds - away - otherwise - sum
    );
    say!("# {away} of {adds} met no entry");
}

/// Counts the fault, and goes on behind the access.
fn faulted(frame: &mut Frame) {
    if frame.esr & KIND == NOT_MAPPED {
        AWAY.fetch_add(1, SeqCst);
    } else {
        OTHERWISE.fetch_add(1, SeqCst);
        STATUS.store(frame.esr & 0x3f, SeqCst);
    }
    step_over(frame);
}

/// EL0 code runs, and then its page loses the access flag, without a `TLBI`. The code runs again and loads from a page that is new. The CPU
/// may still have the code's old entry, or fault for the new one: then it gets its flag back. If the new page `is_there` only once the load has
/// faulted, the CPU may tell of either first, but tells of both. Whether the code came to its end.
fn ends(low: &Tables, round: u64, is_there: bool) -> bool {
    let (code, data) = (fresh(1), fresh(1));
    let (at, from) = (CODE + (round << 14), DATA + (round << 14));
    // SAFETY: pages of ours.
    unsafe { reach::<[u32; 18]>(code).write_volatile(WORDS) };
    // SAFETY: as above.
    unsafe { reach::<u64>(data).write_volatile(VALUE) };
    maintain!("dc cvau", reach::<u32>(code) as u64);
    maintain!("dc cvau", reach::<u32>(code + 64) as u64);
    maintain!("ic ialluis");
    low.map(at, 3, code, MEMORY | USER);
    if is_there {
        low.map(from, 3, data, MEMORY | USER);
    }
    // First it loads its own first words.
    enter(&mut user(at, at, 0));
    low.set(at, 3, (code | MEMORY | USER | TABLE) & !ACCESSED);
    let mut frame = user(at, from, 0);
    enter(&mut frame);
    // Each of the two once at most.
    for _ in 0..2 {
        match (frame.class(), frame.esr & KIND) {
            (FETCH_EL0, NOT_ACCESSED) => low.map(at, 3, code, MEMORY | USER),
            (ACCESS_EL0, NOT_MAPPED) => low.map(from, 3, data, MEMORY | USER),
            _ => break,
        }
        enter(&mut frame);
    }
    let is_done = frame.class() == SVC && frame.esr & 0xffff == DONE;
    is_done && [frame.x[2], frame.x[3]] == [VALUE, 16]
}

/// The other vCPU.
pub(crate) fn other() -> ! {
    let place = PLACE.load(SeqCst) as *mut u64;
    // SAFETY: the entry's place, which this vCPU alone writes.
    let entry = unsafe { place.read_volatile() };
    let mut turn: u64 = 0;
    while PLACE.load(SeqCst) != 0 {
        turn += 1;
        // SAFETY: as above. Who uses the entry counts on nothing.
        unsafe { place.write_volatile(0) };
        settle();
        (0..turn * 7919 % 64).for_each(|_| spin_loop());
        // SAFETY: as above.
        unsafe { place.write_volatile(entry) };
        settle();
        READY.store(1, SeqCst);
        (0..turn * 104_729 % 64).for_each(|_| spin_loop());
    }
    LEFT.store(1, SeqCst);
    cpu_off()
}
