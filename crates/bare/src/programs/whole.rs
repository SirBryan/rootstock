//! Stores of 16 bytes and of 32, of every form. With FEAT_LSE2 an STP of two X registers is one step where its address is a multiple
//! of 16. That it is one, `order` tests. A machine whose CPU stores two times 8 does it by other means, so here is all else that a
//! store has to be: one that writes these bytes and no others, moves its base register, and tells of a page that it can't write as a store does,
//! in memory of every type and with the MMU off.
//!
//! Each runs often enough to be done in every way that a machine has.
use core::arch::{asm, global_asm};

use crate::cpu::{DONE, FLAGS, Frame, SVC, enter, forget, seen, user};
use crate::mmu::{
    ACCESSED, DEVICE, Granule, MEMORY, PXN, READ_ONLY, Tables, UNCACHED, USER, UXN, VALID, climb,
    fresh, physical, reach, use_low,
};

const TIMES: usize = 60;
const FPEN: u64 = 3 << 20;
const PAGE: u64 = 1 << 14;
/// The code, then a page to write, one that can only be read, and nothing. Behind these the page to write twice more, as other types
/// of memory.
const CODE: u64 = 0x10_0000_0000;
const OPEN: u64 = CODE + PAGE;
const CLOSED: u64 = OPEN + PAGE;
const NOTHING: u64 = CLOSED + PAGE;
const AS_UNCACHED: u64 = CODE + 8 * PAGE;
const AS_DEVICE: u64 = CODE + 16 * PAGE;
const VALUES: [u64; 2] = [0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00];
/// What memory has before.
const OLD: u8 = 0x5e;
/// Bytes of memory that are looked at, and where the stores go in them.
const AROUND: usize = 192;
const MIDDLE: u64 = 64;

/// The stores, at `x0`, of `x2` and `x3`, which `v0` has as well, and `v1` the other way round. `x1` is 1.
macro_rules! stores {
    ($($store:literal)*) => {
        const STORES: &[&str] = &[$($store),*];
        global_asm!(
            ".arch_extension fp",
            ".arch_extension simd",
            ".global whole_begin, whole_end",
            ".balign 64",
            "whole_begin:",
            $("fmov d0, x2", "mov v0.d[1], x3", "fmov d1, x3", "mov v1.d[1], x2", $store, "ret", "nop", "nop",)*
            "whole_end:",
            // Behind them: calls x12 for EL0.
            "blr x12",
            "svc #0xfff",
            "nop", "nop",
            "ldxr x5, [x4]",
            "stp x2, x3, [x0]",
            "stxr w6, x2, [x4]",
            "ret",
            "whole_last:",
        );
    };
}
stores! {
    "stp x2, x3, [x0]"
    "stp x2, x3, [x0, #16]!"
    "stp x2, x3, [x0], #-16"
    "stp x2, xzr, [x0, #-32]"
    "stnp x2, x3, [x0, #32]"
    "str q0, [x0]"
    "str q0, [x0, #16]!"
    "str q0, [x0], #48"
    "stur q0, [x0, #-16]"
    "str q0, [x0, x1, lsl #4]"
    "str q0, [x0, w1, sxtw #4]"
    "stp q0, q1, [x0]"
    "stp q0, q1, [x0, #-32]!"
    "stp q0, q1, [x0], #32"
    "stnp q0, q1, [x0, #32]"
}
/// Bytes of each, and where the store itself is in them.
const EACH: u64 = 32;
const STORE: u64 = 16;

unsafe extern "C" {
    static whole_begin: [u32; 0];
    static whole_end: [u32; 0];
    static whole_last: [u32; 0];
}

fn offset_of(place: *const [u32; 0]) -> u64 {
    place as u64 - &raw const whole_begin as u64
}

/// What came of a store: its base register, and the exception if there was one, with the address from the store itself.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Came {
    base: u64,
    fault: Option<[u64; 3]>,
}

fn store(at: u64, base: u64, el0: bool) -> Came {
    let told = |frame: &Frame| [frame.esr, frame.far, frame.elr.wrapping_sub(at + STORE)];
    if el0 {
        let mut frame = user(CODE + offset_of(&raw const whole_end), base, 1);
        (frame.x[2], frame.x[3], frame.x[12]) = (VALUES[0], VALUES[1], at);
        enter(&mut frame);
        let is_done = frame.class() == SVC && frame.esr & 0xffff == DONE;
        return Came {
            base: frame.x[0],
            fault: (!is_done).then(|| told(&frame)),
        };
    }
    forget();
    let after: u64;
    // SAFETY: the code above, which changes no register that a function has to keep, and memory of `fresh` alone.
    unsafe {
        asm!("blr {at}", at = in(reg) at, inout("x0") base => after, in("x1") 1, in("x2") VALUES[0],
            in("x3") VALUES[1], in("x10") FLAGS, clobber_abi("C"));
    };
    Came {
        base: after,
        fault: seen().map(|frame| told(&frame)),
    }
}

/// The bytes around the place that the stores are at.
struct Around(*mut u8);

impl Around {
    fn fill(&self) {
        for n in 0..AROUND {
            // SAFETY: memory from `fresh`, or of this file.
            unsafe { self.0.wrapping_add(n).write_volatile(OLD) };
        }
    }

    fn bytes(&self) -> [u8; AROUND] {
        // SAFETY: as above.
        core::array::from_fn(|n| unsafe { self.0.wrapping_add(n).read_volatile() })
    }
}

/// Which bytes the store wrote, as the first and the one behind the last, and a sum over all.
fn written(bytes: &[u8]) -> (usize, usize, u64) {
    let first = bytes.iter().position(|&byte| byte != OLD);
    let last = bytes.iter().rposition(|&byte| byte != OLD);
    let sum = bytes.iter().fold(0u64, |sum, &byte| {
        (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    (first.unwrap_or(0), last.map_or(0, |last| last + 1), sum)
}

pub(crate) fn run() -> ! {
    without_paging();
    climb(Granule::K16, main)
}

#[repr(C, align(256))]
struct Still(core::cell::UnsafeCell<[u8; AROUND]>);
// SAFETY: only one vCPU runs.
unsafe impl Sync for Still {}
static STILL: Still = Still(core::cell::UnsafeCell::new([0; AROUND]));

/// All memory is a device's then.
fn without_paging() {
    set!("cpacr_el1", FPEN);
    let around = Around(STILL.0.get().cast());
    let middle = around.0 as u64 + MIDDLE;
    let stores = STORES.iter().enumerate();
    for ((n, name), off) in stores.flat_map(|store| [(store, 0), (store, 8)]) {
        let base = middle + off;
        let at = &raw const whole_begin as u64 + n as u64 * EACH;
        let mut first = None;
        let mut others = 0;
        for _ in 0..TIMES {
            around.fill();
            let came = store(at, base, false);
            let now = (
                came.base.wrapping_sub(base) as i64,
                came.fault.map(|f| f[0]),
                written(&around.bytes()),
            );
            others += u64::from(*first.get_or_insert(now) != now);
        }
        say!("the MMU off, {name} and {off}: {first:x?}, {others} times something else");
    }
    set!("cpacr_el1", 0);
}

extern "C" fn main() {
    set!("cpacr_el1", FPEN);
    let low = Tables::new(Granule::K16);
    let (code, open, closed) = (fresh(1), fresh(1), fresh(1));
    let from = physical(&raw const whole_begin);
    for n in (0..offset_of(&raw const whole_last)).step_by(4) {
        // SAFETY: one of the words above.
        let word = unsafe { reach::<u32>(from + n).read_volatile() };
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(code + n).write_volatile(word) };
        maintain!("dc cvau", reach::<u8>(code + n) as u64);
    }
    maintain!("ic ialluis");
    let data = USER | PXN | UXN;
    low.map(CODE, 3, code, MEMORY | READ_ONLY | USER);
    low.map(OPEN, 3, open, MEMORY | data);
    low.map(CLOSED, 3, closed, MEMORY | READ_ONLY | data);
    low.map(AS_UNCACHED, 3, open, VALID | UNCACHED | ACCESSED | data);
    low.map(AS_DEVICE, 3, open, VALID | DEVICE | ACCESSED | data);
    use_low(low.root);

    for el0 in [false, true] {
        let level = if el0 { "el0" } else { "el1" };
        for (n, name) in STORES.iter().enumerate() {
            let at = CODE + n as u64 * EACH;
            say!("{name} at {level}");
            for (what, page, off) in [
                ("at a multiple of 16", OPEN, 0),
                ("8 bytes further", OPEN, 8),
                ("4 bytes further", OPEN, 4),
                ("in uncached memory", AS_UNCACHED, 0),
                ("in a device's memory", AS_DEVICE, 0),
            ] {
                stored(what, at, page, off, el0);
            }
            for (what, page) in [("read only", CLOSED), ("nothing there", NOTHING)] {
                refused(what, at, page + PAGE / 2, el0);
            }
            across(at, [open, closed], el0);
        }
        beside_an_exclusive(open, el0);
    }
    set!("cpacr_el1", 0);
}

/// A store that goes through.
fn stored(what: &str, at: u64, page: u64, off: u64, el0: bool) {
    // Read and written as the store does, as two types of the same memory see each other late.
    let around = Around(core::ptr::with_exposed_provenance_mut(page as usize));
    let base = page + MIDDLE + off;
    let (mut first, mut others) = (None, 0);
    for _ in 0..TIMES {
        around.fill();
        let came = store(at, base, el0);
        let now = (
            came.base.wrapping_sub(base) as i64,
            came.fault,
            written(&around.bytes()),
        );
        others += u64::from(*first.get_or_insert(now) != now);
    }
    say!("  {what}: {first:x?}, {others} times something else");
}

fn refused(what: &str, at: u64, base: u64, el0: bool) {
    let first = store(at, base, el0);
    let others = (0..TIMES).filter(|_| store(at, base, el0) != first).count();
    let moved = first.base.wrapping_sub(base) as i64;
    let told = first
        .fault
        .map(|[esr, far, elr]| [esr, far.wrapping_sub(base), elr]);
    say!("  {what}: moved {moved}, {told:x?}, {others} times something else");
}

/// The first half can be written, the second can't. ARM leaves open whether the first is, and which byte FAR has.
fn across(at: u64, [open, closed]: [u64; 2], el0: bool) {
    let end = Around(reach(open + PAGE - AROUND as u64));
    let next = Around(reach(closed));
    next.fill();
    let mut told = None;
    let (mut others, mut faults, mut strange) = (0, 0, 0);
    for round in 0..TIMES as u64 {
        // One after the other, as each has its own distance from its base.
        let base = CLOSED - 8 - 16 * (round % 5);
        end.fill();
        let came = store(at, base, el0);
        let Some([esr, far, elr]) = came.fault else {
            continue;
        };
        faults += 1;
        let page = (far & !(PAGE - 1)).wrapping_sub(CLOSED) as i64;
        let now = (esr, elr, came.base == base, page == 0 || far < CLOSED);
        others += usize::from(*told.get_or_insert(now) != now);
        let values = VALUES.map(u64::to_le_bytes);
        let is_known = |byte: &u8| *byte == OLD || values.iter().flatten().any(|v| v == byte);
        strange += usize::from(!end.bytes().iter().all(is_known));
    }
    let kept = next.bytes().iter().all(|&byte| byte == OLD);
    say!(
        "  into a page that is read only: {told:x?}, {others} times something else, {strange} times other bytes, {}, that page is as it was: {kept}",
        if faults > 0 {
            "it faults"
        } else {
            "it never faults"
        }
    );
}

/// A store between LDXR and STXR may end what the first began, and then the second stores nothing and says so. It must not say one
/// thing and do the other.
fn beside_an_exclusive(open: u64, el0: bool) {
    let code = CODE + offset_of(&raw const whole_end) + STORE;
    let word = |off: u64| reach::<u64>(open + off);
    let (mut lies, mut lost, mut went) = (0, 0, 0);
    for round in 0..4 * TIMES as u64 {
        // The pair is at a multiple of 16, or not, and the word far from it.
        let off = if round % 2 == 0 { 64 } else { 72 };
        for at in [off, off + 8, 512] {
            // SAFETY: a page of ours.
            unsafe { word(at).write_volatile(round) };
        }
        let failed = if el0 {
            let mut frame = user(CODE + offset_of(&raw const whole_end), OPEN + off, 0);
            [frame.x[2], frame.x[3], frame.x[4], frame.x[12]] =
                [VALUES[0], VALUES[1], OPEN + 512, code];
            enter(&mut frame);
            frame.x[6]
        } else {
            let failed: u64;
            // SAFETY: as in `store`.
            unsafe {
                asm!("blr {at}", at = in(reg) code, in("x0") OPEN + off, in("x2") VALUES[0],
                    in("x3") VALUES[1], in("x4") OPEN + 512, lateout("x6") failed, clobber_abi("C"));
            };
            failed
        };
        // SAFETY: as above.
        let there = [off, off + 8, 512].map(|at| unsafe { word(at).read_volatile() });
        went += u64::from(failed == 0);
        lies += u64::from(there[2] != if failed == 0 { VALUES[0] } else { round });
        lost += u64::from(there[..2] != VALUES);
    }
    say!(
        "between ldxr and stxr at {}: {lost} stores lost, {lies} times stxr said other than it did",
        if el0 { "el0" } else { "el1" }
    );
    say!("# {went} of {} stxr went through", 4 * TIMES);
}
