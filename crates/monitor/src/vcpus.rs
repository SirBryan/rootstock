//! Each vCPU's ARM registers and return stacks, as translated code reaches them.
//!
//! There are two windows on the same memory (docs/interfaces.md, rules 5, 11 and 12). In ring 3's, a
//! program can write its `Cpu` and its return stack, only read `Shown`, and has no page where
//! `Private` would be. Ring 0's has all three parts, and the return stack of EL1. PAN forbids ring 0
//! the pages of ring 3, so the monitor uses its own window, or the address among all of its memory.
//!
//! | From a vCPU's place in a window | What |
//! |---|---|
//! | 0x1000 | [`Vcpu`] |
//! | 0x10000 | The return stack, 4096 pairs |
//!
//! Every page not named here is unmapped.
use core::ops::Range;
use core::sync::atomic::Ordering::Release;

use state::{Cpu, Private, Shown, Vcpu};

use crate::heap::{reach, zeroed};
use crate::layout::{self, Layout, PAGE};
use crate::lock::Once;
use crate::log;
use crate::paging::{DATA, Error, USER_CONSTANTS, USER_DATA, map};

/// Between one vCPU's place and the next.
const STRIDE: u64 = 0x40000;
const VCPU: u64 = 0x1000;
const RETURNS: u64 = 0x10000;
const RETURNS_LEN: u64 = 0x10000;

/// The level whose code runs, and so the ring and the window it uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum El {
    El0,
    El1,
}

/// Guest-physical addresses: of the [`Vcpu`]s, one after the other, and of the return stacks, EL0's
/// and EL1's of each vCPU.
#[derive(Clone, Copy)]
struct Memory {
    vcpus: u64,
    returns: u64,
}

static MEMORY: Once<Memory> = Once::new();

/// Makes both windows under the table `root`.
pub(crate) fn make(root: u64, l: &Layout, cpus: u32) -> Result<(), Error> {
    let cpus = u64::from(cpus);
    let block = |bytes: u64| {
        let frames = bytes.div_ceil(PAGE).next_power_of_two();
        zeroed(frames.ilog2() as usize).ok_or(Error::Memory)
    };
    let memory = Memory {
        vcpus: block(cpus * size_of::<Vcpu>() as u64)?,
        returns: block(cpus * 2 * RETURNS_LEN)?,
    };
    let (cpu, shown, private) = (
        size_of::<Cpu>() as u64,
        size_of::<Shown>() as u64,
        size_of::<Private>() as u64,
    );
    for n in 0..cpus {
        let at = memory.vcpus + n * size_of::<Vcpu>() as u64;
        let [user, kernel] = l.windows.map(|window| window + n * STRIDE);
        let returns = memory.returns + n * 2 * RETURNS_LEN;
        for (va, pa, len, flags) in [
            (user + VCPU, at, cpu, USER_DATA),
            (user + VCPU + cpu, at + cpu, shown, USER_CONSTANTS),
            (user + RETURNS, returns, RETURNS_LEN, USER_DATA),
            (kernel + VCPU, at, cpu + shown + private, DATA),
            (kernel + RETURNS, returns + RETURNS_LEN, RETURNS_LEN, DATA),
        ] {
            // SAFETY: the tables are new, and what ring 3 gets is its own vCPU's part.
            unsafe { map(root, va, pa, len, flags)? };
        }
    }
    MEMORY.set(memory);
    Ok(())
}

/// vCPU `number`'s registers, where code of `el` has them.
pub(crate) fn vcpu(number: u32, el: El) -> *mut Vcpu {
    (place(number, el) + VCPU) as *mut Vcpu
}

/// Its return stack for `el`, where that level's code has it.
pub(crate) fn returns(number: u32, el: El) -> Range<u64> {
    let start = place(number, el) + RETURNS;
    start..start + RETURNS_LEN
}

/// The last pair of [`returns`], where the monitor can write it whatever PAN says.
pub(crate) fn last_pair(number: u32, el: El) -> *mut [u64; 2] {
    let end = (u64::from(number) * 2 + el as u64 + 1) * RETURNS_LEN;
    reach(MEMORY.get().returns + end - 16).cast()
}

fn place(number: u32, el: El) -> u64 {
    layout::get().windows[el as usize] + u64::from(number) * STRIDE
}

/// Gives vCPU `number`'s registers their first values.
///
/// # Safety
/// Nobody uses them.
pub(crate) unsafe fn reset(number: u32) {
    // SAFETY: mapped by `make`, and the caller's.
    unsafe { vcpu(number, El::El1).write(Vcpu::RESET) };
}

/// Tells the VMM where the registers are.
pub(crate) fn tell() {
    let shared = log::shared();
    shared.state_at.store(MEMORY.get().vcpus, Release);
    shared.state_size.store(size_of::<Vcpu>() as u64, Release);
}

const _: () = {
    assert!(VCPU + (size_of::<Vcpu>() as u64) < RETURNS && RETURNS + RETURNS_LEN < STRIDE);
    // Whole pairs, so that the first half of one is what finds no room.
    assert!(RETURNS_LEN.is_multiple_of(16));
};
