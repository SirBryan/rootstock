//! The stubs, one kind of instruction each.
//!
//! Each keeps to one rule: what can fault, and nothing that the guest can see, comes before the first
//! [`At::After`]. LL/SC loops change memory at the store that succeeds, so the word behind it is
//! [`At::Tried`].
//!
//! `taken` names the registers that a stub must not borrow: the instruction's own, and those of the loop around it.

use a64::{AtomicOp, Cond, Mask, Reg, Size, SysReg, V, Wb};

use crate::asm;
use crate::fate::Tags;
use crate::stub::{At, Builder, Stub, save};

const fn wide(size: Size) -> bool {
    matches!(size, Size::D)
}

/// Atomics that acquire and release order everything before them with everything behind them. An
/// LL/SC loop with LDAXR and STLXR lets a later access go before its store, so a barrier follows.
fn order(b: &mut Builder, acquire: bool, release: bool) {
    if acquire && release {
        b.push(At::After, asm::DMB_ISH);
    }
}

pub(crate) struct Atomic {
    pub(crate) op: AtomicOp,
    pub(crate) size: Size,
    pub(crate) acquire: bool,
    pub(crate) release: bool,
    pub(crate) rs: Reg,
    pub(crate) rt: Reg,
    pub(crate) rn: Reg,
}

pub(crate) fn atomic(taken: Mask, a: &Atomic) -> Stub {
    let (size, is_wide) = (a.size, wide(a.size));
    // The least and the greatest take a comparison, and the flags are the guest's.
    let choice = match a.op {
        AtomicOp::Smax => Some((true, Cond::Gt)),
        AtomicOp::Smin => Some((true, Cond::Lt)),
        AtomicOp::Umax => Some((false, Cond::Hi)),
        AtomicOp::Umin => Some((false, Cond::Cc)),
        _ => None,
    };
    let borrowed = match a.op {
        AtomicOp::Swp => 2,
        _ => 3 + usize::from(choice.is_some()),
    };
    let mut b = Builder::new(taken, borrowed, 0);
    let (status, old) = (b.x(0), b.x(1));
    if choice.is_some() {
        let flags = b.x(3);
        b.push(At::Before, asm::mrs(flags, SysReg::NZCV));
    }
    let again = b.here();
    b.push(At::Before, asm::load_exclusive(size, a.acquire, old, a.rn));
    let new = if a.op == AtomicOp::Swp { a.rs } else { b.x(2) };
    let word = match a.op {
        AtomicOp::Add => Some(asm::add(is_wide, new, old, a.rs)),
        AtomicOp::Clr => Some(asm::bic(is_wide, new, old, a.rs)),
        AtomicOp::Eor => Some(asm::eor(is_wide, new, old, a.rs)),
        AtomicOp::Set => Some(asm::orr(is_wide, new, old, a.rs)),
        _ => None,
    };
    if let Some(word) = word {
        b.push(At::Before, word);
    }
    if let Some((signed, cond)) = choice {
        let flags = b.x(3);
        let mut left = old;
        if signed && size < Size::S {
            b.push(At::Before, asm::extend(size, true, new, old));
            left = new;
        }
        b.push(At::Before, asm::cmp(size, signed, left, a.rs));
        let at = At::BeforeFlags(flags);
        b.push(at, asm::csel(is_wide, new, old, a.rs, cond));
        b.push(at, asm::msr(SysReg::NZCV, flags));
    }
    b.push(
        At::Before,
        asm::store_exclusive(size, a.release, status, new, a.rn),
    );
    b.push(
        At::Tried(status),
        asm::cbnz(false, status, again - b.here()),
    );
    order(&mut b, a.acquire, a.release);
    if a.rt != Reg::ZR {
        b.push(At::After, asm::mov(is_wide, a.rt, old));
    }
    b.finish()
}

pub(crate) struct Swap {
    pub(crate) size: Size,
    pub(crate) acquire: bool,
    pub(crate) release: bool,
    pub(crate) rs: Reg,
    pub(crate) rt: Reg,
    pub(crate) rn: Reg,
}

/// The register behind `reg` in a pair.
const fn next(reg: Reg) -> Reg {
    // An even register up to 30 has one; behind 30 comes ZR.
    if reg.0 >= 30 { Reg::ZR } else { Reg(reg.0 + 1) }
}

pub(crate) fn compare_and_swap(taken: Mask, c: &Swap) -> Stub {
    let mut b = Builder::new(taken, 2, 0);
    let (status, old) = (b.x(0), b.x(1));
    let again = b.here();
    b.push(
        At::Before,
        asm::load_exclusive(c.size, c.acquire, old, c.rn),
    );
    b.push(At::Before, asm::eor(wide(c.size), status, old, c.rs));
    if c.size < Size::S {
        // `rs` counts in the access's width alone.
        b.push(At::Before, asm::extend(c.size, false, status, status));
    }
    // To the store of what was read, past the other one.
    let differs = 4 + i32::from(c.acquire && c.release);
    b.push(At::Before, asm::cbnz(wide(c.size), status, differs));
    b.push(
        At::Before,
        asm::store_exclusive(c.size, c.release, status, c.rt, c.rn),
    );
    b.push(
        At::Tried(status),
        asm::cbnz(false, status, again - b.here()),
    );
    order(&mut b, c.acquire, c.release);
    b.push(At::After, asm::b(3));
    // A comparison that fails needs the right to write all the same.
    b.push(
        At::Before,
        asm::store_exclusive(c.size, false, status, old, c.rn),
    );
    b.push(
        At::Tried(status),
        asm::cbnz(false, status, again - b.here()),
    );
    if c.rs != Reg::ZR {
        b.push(At::After, asm::mov(wide(c.size), c.rs, old));
    }
    b.finish()
}

pub(crate) fn compare_and_swap_pair(taken: Mask, c: &Swap) -> Stub {
    let is_wide = wide(c.size);
    let mut b = Builder::new(taken, 3, 0);
    let (status, low, high) = (b.x(0), b.x(1), b.x(2));
    let ordered = i32::from(c.acquire && c.release);
    let again = b.here();
    b.push(
        At::Before,
        asm::load_exclusive_pair(c.size, c.acquire, low, high, c.rn),
    );
    // To the store of what was read, past the other one.
    b.push(At::Before, asm::eor(is_wide, status, low, c.rs));
    b.push(At::Before, asm::cbnz(is_wide, status, 6 + ordered));
    b.push(At::Before, asm::eor(is_wide, status, high, next(c.rs)));
    b.push(At::Before, asm::cbnz(is_wide, status, 4 + ordered));
    b.push(
        At::Before,
        asm::store_exclusive_pair(c.size, c.release, status, c.rt, next(c.rt), c.rn),
    );
    b.push(
        At::Tried(status),
        asm::cbnz(false, status, again - b.here()),
    );
    order(&mut b, c.acquire, c.release);
    b.push(At::After, asm::b(3));
    // Both halves were read at once only if a store to them succeeds.
    b.push(
        At::Before,
        asm::store_exclusive_pair(c.size, false, status, low, high, c.rn),
    );
    b.push(
        At::Tried(status),
        asm::cbnz(false, status, again - b.here()),
    );
    b.push(At::After, asm::mov(is_wide, c.rs, low));
    if next(c.rs) != Reg::ZR {
        b.push(At::After, asm::mov(is_wide, next(c.rs), high));
    }
    b.finish()
}

/// `word`, a store of the X registers `from`, where 16 aligned bytes have to be stored in one step.
///
/// The CPU's own store is two of 8 bytes, so it is done by an exclusive pair, which is one: `LDXP` only takes the right to
/// write. Elsewhere than at a multiple of 16 the store itself does.
pub(crate) fn whole_store(
    taken: Mask,
    word: u32,
    from: [Reg; 2],
    (rn, wb, off): (Reg, Wb, i32),
) -> Stub {
    let mut b = Builder::new(taken, 2, 0);
    let (address, status) = (b.x(0), b.x(1));
    let ahead = if wb == Wb::Post { 0 } else { off };
    b.push(At::Before, asm::add_imm(address, rn, ahead));
    b.push(At::Before, asm::and_bits(status, address, 0, 4));
    // To the store itself, past the loop.
    let further = 6 + i32::from(wb != Wb::No);
    b.push(At::Before, asm::cbnz(false, status, further - 1));
    let again = b.here();
    b.push(
        At::Before,
        asm::load_exclusive_pair(Size::D, false, Reg::ZR, status, address),
    );
    b.push(
        At::Before,
        asm::store_exclusive_pair(Size::D, false, status, from[0], from[1], address),
    );
    b.push(
        At::Tried(status),
        asm::cbnz(false, status, again - b.here()),
    );
    if wb != Wb::No {
        b.push(At::After, asm::add_imm(rn, rn, off));
    }
    b.push(At::After, asm::b(2));
    b.push(At::Before, word);
    b.finish()
}

/// One access between barriers: `first`, the access, `second`.
pub(crate) fn between(first: Option<u32>, access: u32, second: u32) -> Stub {
    let mut b = Builder::new(Mask::default(), 0, 0);
    if let Some(first) = first {
        b.push(At::Before, first);
    }
    b.push(At::Before, access);
    b.push(At::After, second);
    b.finish()
}

/// LDRAA and LDRAB where no single load has the offset.
pub(crate) fn far_load(taken: Mask, rt: Reg, rn: Reg, off: i32, back: bool) -> Stub {
    let mut b = Builder::new(taken, 1, 0);
    let address = b.x(0);
    b.push(At::Before, asm::add_imm(address, rn, off));
    b.push(At::Before, asm::x_at(true, rt, address, 0));
    if back {
        b.push(At::After, asm::add_imm(rn, address, 0));
    }
    b.finish()
}

/// XPACI and XPACD: the bits that a signature would be in become copies of bit 55.
pub(crate) fn strip(rd: Reg, tags: Tags) -> Stub {
    let clear = if tags.low {
        asm::and_but_47_to_54(rd, rd)
    } else {
        asm::and_low_47(rd, rd)
    };
    let set = if tags.high {
        asm::orr_47_to_54(rd, rd)
    } else {
        asm::orr_from_47(rd, rd)
    };
    let mut b = Builder::new(Mask::default(), 0, 0);
    b.push(At::Before, asm::tbnz_high(rd, 55, 3));
    b.push(At::Before, clear);
    // Its own way back: a jump over the other half costs 2 cycles on a Cortex-A72.
    b.back();
    b.push(At::Before, set);
    b.finish()
}

/// PACGA: a checksum of both operands in the upper half, where the signature would be.
pub(crate) fn mix(taken: Mask, rd: Reg, rn: Reg, rm: Reg) -> Stub {
    let mut b = Builder::new(taken, 1, 0);
    let sum = b.x(0);
    b.push(At::Before, asm::crc32cx(sum, Reg::ZR, rn));
    b.push(At::Before, asm::crc32cx(sum, sum, rm));
    b.push(At::Before, asm::lsl_32(rd, sum));
    b.finish()
}

pub(crate) fn invert_carry() -> Stub {
    let mut b = Builder::new(Mask::default(), 1, 0);
    let flags = b.x(0);
    b.push(At::Before, asm::mrs(flags, SysReg::NZCV));
    b.push(At::Before, asm::eor_carry(flags, flags));
    b.push(At::Before, asm::msr(SysReg::NZCV, flags));
    b.finish()
}

/// SDOT and UDOT. `lane`: with one group of `vm` for all.
pub(crate) fn dot(
    taken: Mask,
    signed: bool,
    full: bool,
    vd: V,
    vn: V,
    vm: V,
    lane: Option<u8>,
) -> Stub {
    let mut b = Builder::new(taken, 1, 2);
    let (low, high) = (b.v(0), b.v(1));
    let with = match lane {
        Some(lane) => {
            b.push(At::Before, asm::dup_word(high, vm, lane));
            high
        }
        None => vm,
    };
    b.push(At::Before, asm::mull_bytes(signed, false, low, vn, with));
    if full {
        b.push(At::Before, asm::mull_bytes(signed, true, high, vn, with));
        b.push(At::Before, asm::addlp_halves(signed, high, high));
    }
    b.push(At::Before, asm::addlp_halves(signed, low, low));
    let upper = if full { high } else { low };
    b.push(At::Before, asm::addp_words(low, low, upper));
    b.push(At::Before, asm::add_words(full, vd, vd, low));
    b.finish()
}

/// EOR3, in the order that needs no register besides.
pub(crate) fn eor3(vd: V, mut from: [V; 3]) -> Stub {
    from.sort_unstable_by_key(|&v| v != vd);
    let [a, b, c] = from;
    let mut s = Builder::new(Mask::default(), 0, 0);
    if b == vd && a == vd {
        // Two of them are nothing.
        s.push(At::Before, asm::orr_vectors(vd, c, c));
    } else {
        s.push(At::Before, asm::eor_vectors(vd, a, b));
        s.push(At::After, asm::eor_vectors(vd, vd, c));
    }
    s.finish()
}

/// BCAX: `vn ^ (vm & !va)`.
pub(crate) fn bcax(taken: Mask, vd: V, vn: V, vm: V, va: V) -> Stub {
    let is_free = vd != vn;
    let mut b = Builder::new(taken, usize::from(!is_free), if is_free { 0 } else { 2 });
    let (part, then) = if is_free {
        (vd, At::After)
    } else {
        (b.v(0), At::Before)
    };
    b.push(At::Before, asm::bic_vectors(part, vm, va));
    b.push(then, asm::eor_vectors(vd, vn, part));
    b.finish()
}

/// RAX1: `vn ^ (vm rotated left by 1)`, in each half.
pub(crate) fn rax1(taken: Mask, vd: V, vn: V, vm: V) -> Stub {
    let mut b = Builder::new(taken, 1, 2);
    let rotated = b.v(0);
    b.push(At::Before, asm::shl_doubles(rotated, vm, 1));
    b.push(At::Before, asm::sri_doubles(rotated, vm, 63));
    b.push(At::Before, asm::eor_vectors(vd, vn, rotated));
    b.finish()
}

/// XAR: `(vn ^ vm) rotated right`, in each half.
pub(crate) fn xar(taken: Mask, vd: V, vn: V, vm: V, by: u8) -> Stub {
    let mut b = Builder::new(taken, 1, 2);
    let (sum, rotated) = (b.v(0), b.v(1));
    b.push(At::Before, asm::eor_vectors(sum, vn, vm));
    if by != 0 {
        b.push(At::Before, asm::shl_doubles(rotated, sum, 64 - by));
        b.push(At::Before, asm::sri_doubles(rotated, sum, by));
    }
    let done = if by == 0 { sum } else { rotated };
    b.push(At::Before, asm::orr_vectors(vd, done, done));
    b.finish()
}

/// `MRS rt, TPIDR_EL0` where the guest's is in the save area.
pub(crate) fn thread_read(rt: Reg) -> Stub {
    let mut b = Builder::new(Mask::default(), 0, 0);
    b.save_area(At::Before, rt);
    b.push(At::After, asm::x_at(true, rt, rt, save::THREAD as u32));
    b.finish()
}

/// `MSR TPIDR_EL0, rt` there.
pub(crate) fn thread_write(taken: Mask, rt: Reg) -> Stub {
    let mut b = Builder::new(taken, 1, 0);
    let area = b.x(0);
    b.save_area(At::Before, area);
    // Not the guest's memory, and it can be written again.
    b.push(At::Before, asm::x_at(false, rt, area, save::THREAD as u32));
    b.finish()
}
