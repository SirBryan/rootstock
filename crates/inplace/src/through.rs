//! Loads from pages of code whose copies run.
//!
//! A copy can't be read, as replaced words among its constants would be wrong. Where the guest's addresses leave bit
//! [`OTHER`] of the CPU's unused, the host maps such a page once more with that bit inverted: itself, to be read. A load that has hit a copy
//! gets a stub that inverts the bit.
//!
//! No register is borrowed where that can be avoided, as to give one back takes longer than everything else here:
//! the base register's own bit is inverted and given back, or the register that is loaded is used, whose old value is
//! kept in TPIDR_EL0 for as long as the load may fault.

use a64::{Addr, Inst, Mask, Post, Reg, Wb, decode};

use crate::asm;
use crate::fate::{Fate, Guest, vet};
use crate::stub::{At, Builder, Stub};

/// The bit of an address that leads to the other view of a page, where [`Guest::has_other_view`] is set.
pub const OTHER: u64 = 1 << 47;

/// How much there is at either end of each half of the addresses that the host may map in neither view, for data. The
/// base register of a load may be on the other side of such an end than what it reads, and then the stub
/// reads close to the end of another half, which has to fault.
pub const EDGE: u64 = 1 << 16;

/// The stub for a load that has hit a copy, at the address `pc`: it reads the page itself. `None`: it is no load, or one
/// that nobody uses to read constants with.
///
/// It reads what the guest's load would. At an address where the guest has nothing it faults, unless that is
/// the guest's own with bit [`OTHER`] inverted.
#[must_use]
pub fn load_through(word: u32, guest: &Guest, pc: u64) -> Option<Stub> {
    through(word, guest, pc, None)
}

/// The same. `loop_with`: the registers of the loop that it is to stand in, where TPIDR_EL0 is in use.
pub(crate) fn through(word: u32, guest: &Guest, pc: u64, loop_with: Option<Mask>) -> Option<Stub> {
    if !guest.has_other_view {
        return None;
    }
    // A load that checks a signature is another load here.
    let word = match vet(word, guest) {
        Fate::Same => word,
        Fate::Word(new) => new,
        Fate::Stub(_) | Fate::Trap => return None,
    };
    let inst = decode(word);
    let access = inst.access()?;
    if !access.load || access.store || access.user {
        return None;
    }
    let taken = inst.uses() | inst.defs();
    let to = Target {
        taken: taken | loop_with.unwrap_or_default(),
        can_hold: loop_with.is_none(),
        // Where the base register is loaded as well, there is nothing to give back.
        is_lost: |rn: Reg| !access.write_back && inst.defs().x >> rn.0 & 1 != 0,
    };
    match inst {
        Inst::Load { rt, addr, .. } => match addr {
            // The architecture lets this one do anything.
            Addr::Imm { rn, wb, .. } if wb != Wb::No && rn == rt => None,
            Addr::Imm { rn, .. } => to.at_base(word, rn),
            Addr::Reg { rn, rm, shift, .. } => Some(to.at_sum(word, [rn, rm], shift, Some(rt))),
        },
        Inst::VLoad { addr, .. } => match addr {
            Addr::Imm { rn, .. } => to.at_base(word, rn),
            Addr::Reg { rn, rm, shift, .. } => Some(to.at_sum(word, [rn, rm], shift, None)),
        },
        Inst::LoadPair {
            rt, rt2, rn, wb, ..
        } if wb == Wb::No || rn != rt && rn != rt2 => to.at_base(word, rn),
        Inst::VLoadPair { rn, .. } => to.at_base(word, rn),
        // With a register added to it, the base may end anywhere.
        Inst::VMulti { rn, post, .. }
        | Inst::VLane { rn, post, .. }
        | Inst::VLoadDup { rn, post, .. }
            if !matches!(post, Post::Reg(_)) =>
        {
            to.at_base(word, rn)
        }
        Inst::LoadLit { rt, off, .. } => Some(to.at_pc(word, pc, off, Some(rt))),
        Inst::VLoadLit { off, .. } => Some(to.at_pc(word, pc, off, None)),
        _ => None,
    }
}

struct Target<F> {
    taken: Mask,
    /// Whether TPIDR_EL0 is free, to hold what a register had before the load.
    can_hold: bool,
    /// Whether the load writes this base register.
    is_lost: F,
}

impl<F: Fn(Reg) -> bool> Target<F> {
    /// The load itself, with the bit of its base register inverted meanwhile. That inverts the bit of the sum
    /// as well, but where the constant leads out of the half: see [`EDGE`].
    fn at_base(&self, word: u32, rn: Reg) -> Option<Stub> {
        // Code isn't on a stack, and no exclusive or reads SP.
        if rn == Reg::SP {
            return None;
        }
        let mut b = Builder::new(Mask::default(), 0, 0);
        self.turned(&mut b, word, rn, false);
        Some(b.finish())
    }

    /// The load itself between two inversions. `is_held`: what it loads has no old value to keep any more behind it.
    fn turned(&self, b: &mut Builder, word: u32, rn: Reg, is_held: bool) {
        b.push(At::Before, asm::eor_other(rn, rn));
        b.push(At::Turned(rn), word);
        if is_held {
            b.keep();
        }
        if !(self.is_lost)(rn) {
            b.push(At::Behind(rn), asm::eor_other(rn, rn));
        }
    }

    /// A register for an address: the one that is loaded, or a borrowed one.
    fn address(&self, rt: Option<Reg>) -> (Builder, Reg, bool) {
        match rt {
            Some(rt) if self.can_hold && rt != Reg::ZR => (Builder::holding(rt), rt, true),
            _ => {
                let b = Builder::new(self.taken, 1, 0);
                let address = b.x(0);
                (b, address, false)
            }
        }
    }

    fn done(mut b: Builder, is_held: bool) -> Stub {
        if is_held {
            b.back();
            b.done()
        } else {
            b.finish()
        }
    }

    /// A load at the sum of two registers. Either may be the one that has the bit.
    fn at_sum(&self, word: u32, [rn, rm]: [Reg; 2], shift: u8, rt: Option<Reg>) -> Stub {
        let (mut b, address, is_held) = self.address(rt);
        b.push(At::Before, asm::add_as(address, word, shift));
        // The load itself waits for nothing but its own registers, if both are still there: the sum only says whether it
        // has the bit from `rn`. A vector takes longer to arrive anyway.
        if rt.is_some() && rn != Reg::SP && rn != rm && address != rn && address != rm {
            b.push(At::Before, asm::eor(true, address, address, rn));
            b.push(At::Before, asm::tbz_high(address, OTHER.ilog2(), 2));
            b.push(At::Before, asm::UDF);
            self.turned(&mut b, word, rn, is_held);
        } else {
            b.push(At::Before, asm::eor_other(address, address));
            b.push(At::Through, asm::load_at(word, address));
            if is_held {
                b.keep();
            }
        }
        Self::done(b, is_held)
    }

    /// A load at so many bytes from its own address.
    fn at_pc(&self, word: u32, pc: u64, off: i32, rt: Option<Reg>) -> Stub {
        let (mut b, address, is_held) = self.address(rt);
        let low = pc.wrapping_add_signed(off.into()) & 0xfff;
        b.page_of(At::Before, address, off);
        b.push(At::Before, asm::add_imm(address, address, low as i32));
        b.push(At::Before, asm::eor_other(address, address));
        b.push(At::Through, asm::literal_at(word, address));
        if is_held {
            b.keep();
        }
        Self::done(b, is_held)
    }
}
