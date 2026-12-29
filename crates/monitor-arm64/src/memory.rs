//! What is at the system's physical addresses, and its memory as one of its instructions sees it, for what
//! the monitor does by hand.
use alloc::boxed::Box;

use a64::decode;
use mmu::{Access, Fault, Leaf, Regime, Tables};
use runtime::{Memory, Undone};
use state::Vcpu;
use unit::Ctx;

use monitor_arm64::MEMORY;

use crate::copies::Words;
use crate::{regions, start, system, way};

/// A page of this CPU's tables.
pub(crate) const PAGE: u64 = 4096;

/// Where the monitor has the byte at a physical address, if it is one of the system's memory.
pub(crate) fn ram(at: u64) -> Option<*mut u8> {
    (at.wrapping_sub(MEMORY) < start::boot().ram).then(|| start::at(at))
}

/// The devices that the machine has for the system: the serial port.
pub(crate) fn device(at: u64) -> Option<*mut u8> {
    const SERIAL: u64 = 0x0900_0000;
    (at.wrapping_sub(SERIAL) < PAGE).then(|| start::at(at))
}

/// Whether anything answers there.
pub(crate) fn answers(at: u64) -> bool {
    ram(at).or_else(|| device(at)).is_some() || system::has(at)
}

/// The system's memory, as its page tables are read in.
pub(crate) struct Physical;

impl Tables for Physical {
    fn read(&self, at: u64) -> Option<u64> {
        let from = ram(at)?;
        // SAFETY: that memory is mapped for good, and the address is a multiple of 8.
        Some(unsafe { way::load(from, 8) })
    }
}

/// A word of the system's memory.
pub(crate) fn word(at: u64) -> Option<u32> {
    let from = ram(at)?;
    // SAFETY: that memory is mapped for good.
    Some(unsafe { way::load(from, 4) } as u32)
}

/// Whether every word of the system's memory in the page at `at`, a multiple of its size, is as `is` says.
#[inline]
pub(crate) fn all_words(at: u64, is: impl Fn(u32) -> bool) -> bool {
    /// This far ahead a line is asked for.
    const AHEAD: usize = 512;
    let Some(from) = ram(at) else { return false };
    (0..PAGE as usize).step_by(64).all(|line| {
        way::prefetch(from.wrapping_add(line + AHEAD));
        (line..line + 64).step_by(8).all(|n| {
            // SAFETY: that memory is mapped for good, and the page is all of it.
            let two = unsafe { way::load(from.wrapping_add(n), 8) };
            is(two as u32) & is((two >> 32) as u32)
        })
    })
}

/// The page of the system's memory at `at`, a multiple of its size.
pub(crate) fn page(at: u64) -> Option<Box<Words>> {
    let from = ram(at)?.cast::<u64>();
    // All at once: one after the other, these lines are most of the time that a copy takes.
    for line in (0..PAGE as usize).step_by(64) {
        way::prefetch(from.wrapping_byte_add(line).cast());
    }
    let mut page = Box::new(Words([0; PAGE as usize / 4]));
    let (words, _) = page.0.as_chunks_mut::<2>();
    for (n, to) in words.iter_mut().enumerate() {
        // SAFETY: that memory is mapped for good, and its size is a multiple of a page.
        let both = unsafe { way::load(from.wrapping_add(n).cast(), 8) };
        *to = [both as u32, (both >> 32) as u32];
    }
    Some(page)
}

pub(crate) fn at_el0(vcpu: &Vcpu) -> bool {
    !vcpu.private.ctx.has(Ctx::EL1)
}

/// Whose rights an access has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rights {
    /// EL0's.
    pub(crate) user: bool,
    /// PAN keeps EL1 from what EL0 may touch.
    pub(crate) pan: bool,
}

impl Rights {
    /// Those of the vCPU's level.
    pub(crate) fn of(regime: &Regime, vcpu: &Vcpu) -> Rights {
        Rights {
            user: at_el0(vcpu),
            // Without the MMU nothing is EL0's.
            pan: vcpu.private.pan != 0 && regime.on,
        }
    }

    /// Those of the instruction `word`, which the vCPU is at: LDTR and its like have EL0's at EL1 too.
    pub(crate) fn of_word(regime: &Regime, vcpu: &Vcpu, word: u32) -> Rights {
        let as_user = decode(word).access().is_some_and(|access| access.user);
        let own = Rights::of(regime, vcpu);
        Rights {
            user: own.user || as_user,
            ..own
        }
    }
}

/// Finds the mapping of `va`, an address without a tag, for an access with these rights.
pub(crate) fn walk(
    regime: &Regime,
    va: u64,
    access: Access,
    rights: Rights,
) -> Result<Leaf, Fault> {
    let leaf = mmu::walk(&Physical, regime, va, rights.user)?;
    leaf.check(access, rights.user, rights.pan).map(|()| leaf)
}

/// The system's word at the vCPU's PC, if it can still be fetched.
pub(crate) fn instruction(regime: &Regime, vcpu: &Vcpu) -> Option<u32> {
    let at = regime.untag(vcpu.cpu.pc, true);
    let leaf = walk(regime, at, Access::Fetch, Rights::of(regime, vcpu)).ok()?;
    word(leaf.at(at))
}

/// Memory for one instruction done by hand, with the rights that this one has.
pub(crate) struct ByHand<'a> {
    pub(crate) regime: &'a Regime,
    pub(crate) rights: Rights,
    /// The bytes that the instruction was kept from writing, as [`regions::before_write`] has to know first. It has
    /// done nothing then, and its fault is none.
    pub(crate) held_up: Option<(u64, u64)>,
}

impl ByHand<'_> {
    /// Calls `each` with every aligned piece of `len` bytes from `va` on: its physical address, how far it is
    /// from `va`, and its length of 1, 2, 4 or 8 bytes, and of `widest` at most for a device. The error is the first
    /// address that the access cannot reach; then nothing was called.
    fn pieces(
        &mut self,
        va: u64,
        len: usize,
        access: Access,
        widest: usize,
        mut each: impl FnMut(u64, usize, usize),
    ) -> Result<(), u64> {
        let first = len.min((PAGE - va % PAGE) as usize);
        let mut found = [0; 2];
        let parts = [(0, first), (first, len)];
        for (found, (from, to)) in found.iter_mut().zip(parts) {
            if from < to {
                *found = self.physical(va.wrapping_add(from as u64), to - from, access)?;
            }
        }
        for (start, (from, to)) in found.into_iter().zip(parts) {
            let widest = if ram(start).is_some() { 8 } else { widest };
            let mut done = from;
            while done < to {
                let at = va.wrapping_add(done as u64);
                let size = widest.min(1 << at.trailing_zeros().min((to - done).ilog2()));
                each(start + (done - from) as u64, done, size);
                done += size;
            }
        }
        Ok(())
    }

    /// Where the system's memory has the `len` bytes at `va`, if the CPU alone would not load or store them in one step and
    /// Apple's do (FEAT_LSE2): they lie inside 16 aligned bytes, and are 16 or not at a multiple of their size.
    fn whole(&mut self, va: u64, len: usize, access: Access) -> Result<Option<*mut u8>, u64> {
        let is_whole = va % 16 + len as u64 <= 16 && !(len <= 8 && va.is_multiple_of(len as u64));
        if !is_whole {
            return Ok(None);
        }
        self.physical(va, len, access).map(ram)
    }

    fn physical(&mut self, va: u64, len: usize, access: Access) -> Result<u64, u64> {
        let at = self.regime.untag(va, false);
        let pa = walk(self.regime, at, access, self.rights)
            .map_err(|_| va)?
            .at(at);
        if !answers(pa) {
            return Err(va);
        }
        if access == Access::Write && regions::stops_write(pa, len as u64) {
            self.held_up = Some((pa, len as u64));
            return Err(va);
        }
        Ok(pa)
    }

    /// Reads the system's memory in one step where Apple's CPUs do, and a device by accesses of `widest` bytes at most.
    fn load(&mut self, va: u64, to: &mut [u8], widest: usize) -> Result<(), u64> {
        if let Some(from) = self.whole(va, to.len(), Access::Read)? {
            // SAFETY: the system's memory, mapped for good, and no reference of ours is to it. It holds the same after.
            let value = unsafe { runtime::exchange(from, to.len(), 0, 0) };
            to.copy_from_slice(&value.to_le_bytes()[..to.len()]);
            return Ok(());
        }
        self.pieces(va, to.len(), Access::Read, widest, |pa, at, len| {
            let value = system::load(pa, len).unwrap_or_else(|| {
                let from = ram(pa).or_else(|| device(pa));
                // SAFETY: `answers` has said that something is there, and what a device does is the system's
                // affair.
                from.map_or(0, |from| unsafe { way::load(from, len) })
            });
            to[at..][..len].copy_from_slice(&value.to_le_bytes()[..len]);
        })
    }

    /// Writes it, likewise.
    fn store(&mut self, va: u64, from: &[u8], widest: usize) -> Result<(), u64> {
        if let Some(to) = self.whole(va, from.len(), Access::Write)? {
            let mut value = [0; 16];
            value[..from.len()].copy_from_slice(from);
            let value = u128::from_le_bytes(value);
            let mut old = value;
            loop {
                // SAFETY: as in `load`.
                let there = unsafe { runtime::exchange(to, from.len(), old, value) };
                if there == old {
                    return Ok(());
                }
                old = there;
            }
        }
        self.pieces(va, from.len(), Access::Write, widest, |pa, at, len| {
            let mut value = [0; 8];
            value[..len].copy_from_slice(&from[at..][..len]);
            let value = u64::from_le_bytes(value);
            if system::store(pa, len, value).is_none()
                && let Some(to) = ram(pa).or_else(|| device(pa))
            {
                // SAFETY: as in `load`; no reference of ours is to the system's memory.
                unsafe { way::store(to, len, value) };
            }
        })
    }
}

impl Memory for ByHand<'_> {
    fn read(&mut self, _: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        self.load(va, to, 8)
    }

    fn write(&mut self, _: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64> {
        self.store(va, from, 8)
    }

    fn read_words(&mut self, _: &Vcpu, va: u64, to: &mut [u8; 8]) -> Result<(), u64> {
        self.load(va, to, 4)
    }

    fn write_words(&mut self, _: &Vcpu, va: u64, from: &[u8; 8]) -> Result<(), u64> {
        self.store(va, from, 4)
    }

    fn exchange(
        &mut self,
        _: &Vcpu,
        va: u64,
        bytes: usize,
        old: u128,
        new: u128,
    ) -> Result<u128, Undone> {
        let pa = self
            .physical(va, bytes, Access::Write)
            .map_err(|va| Undone::Fault(runtime::Access { va, write: true }))?;
        // All of them lie inside 16 bytes that are aligned.
        let at = ram(pa).ok_or(Undone::Unknown)?;
        // SAFETY: the system's memory, mapped for good, and no reference of ours is to it.
        Ok(unsafe { runtime::exchange(at, bytes, old, new) })
    }
}
