//! Where a branch through a register goes, as far as it can be read from the table that a compiler made
//! for a `switch`, or from the pointer that it loads.
//!
//! What comes out is a hint. The unit has its own check of the real address, so a wrong target costs a few
//! instructions that nobody runs, and a missing one a lookup.

use alloc::vec::Vec;

use a64::{
    Addr, Auth, BranchOp, Cond, Extend, Fill, Flow, Inst, Order, Reg, Shift, Size, Wb, decode,
};
use unit::Peek;

use crate::region::Pointer;

/// How far back the parts of one computation are looked for, in words.
const NEAR: usize = 24;
/// The same for what is computed once, before a loop.
const FAR: usize = 1024;
/// The entries of the longest table.
const MOST: usize = 256;
/// Entries taken where nothing says how many there are.
const UNKNOWN: usize = 64;

/// Where an instruction puts its result, and what that is.
#[derive(Clone, Copy)]
enum Value {
    /// So many bytes from the first word.
    Place(i64),
    /// `rn + imm`.
    Sum(Reg, i64),
    /// `rn + (extend(rm) << shift)`.
    Scaled(Reg, Reg, Extend, u8),
    /// What is in memory at `rn + (extend(rm) << shift)`.
    Entry(Size, Fill, Reg, Reg),
    Other,
}

/// The targets of the branch at `at`, as indices into `words`, each once.
pub(crate) fn targets(words: &[u32], at: u32, peek: &mut dyn Peek) -> Vec<u32> {
    Code { words }
        .targets(at as usize, peek)
        .unwrap_or_default()
}

/// The pointer that the branch at `at` goes to, if the word before loads it from a place that is computed on the way there
/// from `from`, and the word of the ADR or ADRP that this begins with.
pub(crate) fn pointer(
    words: &[u32],
    from: u32,
    at: u32,
    peek: &mut dyn Peek,
) -> Option<(u32, Pointer)> {
    let (from, load) = (from as usize, (at as usize).checked_sub(1)?);
    let Inst::BranchReg {
        op: BranchOp::Br,
        rn: to,
        auth: Auth::No | Auth::With { .. },
    } = decode(words[at as usize])
    else {
        return None;
    };
    let Inst::Load {
        size: Size::D,
        fill: Fill::Zero,
        order: Order::No,
        user: false,
        rt,
        addr: Addr::Imm {
            rn,
            wb: Wb::No,
            off,
        },
    } = decode(*words.get(load)?)
    else {
        return None;
    };
    let code = Code {
        words: words.get(..load)?,
    };
    let last = |before: usize| {
        let (at, value) = code.last(rn, before, NEAR)?;
        (at >= from).then_some((at, value))
    };
    let (first, base) = match last(load)? {
        (at, Value::Place(place)) => (at, place),
        (at, Value::Sum(of, add)) if of == rn => match last(at)? {
            (at, Value::Place(place)) => (at, place + add),
            _ => return None,
        },
        _ => return None,
    };
    let straight = |&word: &u32| decode(word).flow() == Flow::Next;
    if rt != to || !words[first..load].iter().all(straight) {
        return None;
    }
    let target = peek.pointer(base + i64::from(off));
    // As far as a branch out of a unit goes: macOS's libraries take over 4 GiB. Where it won't last, `Peek` says so.
    let good = |target: i64| target % 4 == 0 && i32::try_from(target / 4).is_ok();
    target.is_none_or(good).then_some((
        first as u32,
        Pointer {
            load: load as u32,
            target,
        },
    ))
}

struct Code<'a> {
    words: &'a [u32],
}

impl Code<'_> {
    fn targets(&self, at: usize, peek: &mut dyn Peek) -> Option<Vec<u32>> {
        let Inst::BranchReg {
            op: BranchOp::Br,
            rn,
            ..
        } = decode(self.words[at])
        else {
            return None;
        };
        let (sum, Value::Scaled(one, other, extend, shift)) = self.last(rn, at, NEAR)? else {
            return None;
        };
        let entry = |register| match self.last(register, sum, NEAR) {
            Some((load, Value::Entry(size, fill, table, index))) => {
                Some((load, size, fill, table, index))
            }
            _ => None,
        };
        // Without a shift, either may be the entry.
        let (base, (load, size, fill, table, index)) = match entry(other) {
            Some(entry) => (one, entry),
            None if shift == 0 => (other, entry(one)?),
            None => return None,
        };
        let base = self.place(base, sum, 4)?;
        let table = self.place(table, load, 4)?;
        let bound = self.bound(index, load);
        let mut count = bound.unwrap_or(UNKNOWN).min(MOST);
        let bytes = size.bytes() as usize;
        let signed =
            fill != Fill::Zero || matches!(extend, Extend::Sxtw | Extend::Sxtb | Extend::Sxth);
        let mut read = [0; MOST * 4];
        // There may be nothing behind a short table.
        while !peek.read(table, read.get_mut(..count * bytes)?) {
            count /= 2;
            if bound.is_some() || count == 0 {
                return None;
            }
        }
        let read = &read[..count * bytes];
        let mut targets = Vec::new();
        for entry in read.chunks_exact(bytes) {
            let mut value = [0; 8];
            value[..bytes].copy_from_slice(entry);
            let unused = 64 - 8 * bytes as u32;
            let value = i64::from_le_bytes(value) << unused;
            let value = if signed {
                value >> unused
            } else {
                (value as u64 >> unused) as i64
            };
            let to = base + (value << shift);
            let word = usize::try_from(to / 4)
                .ok()
                .filter(|&w| w < self.words.len());
            let word = word.filter(|_| to % 4 == 0 && to >= 0);
            let Some(word) = word else {
                break;
            };
            // Behind the end of a table whose length is not known, anything may come. A case mostly
            // begins behind something that doesn't go on to it.
            if bound.is_none() && !self.begins(word) {
                continue;
            }
            targets.push(word as u32);
        }
        targets.sort_unstable();
        targets.dedup();
        Some(targets)
    }

    fn begins(&self, word: usize) -> bool {
        let before = word
            .checked_sub(1)
            .map(|before| decode(self.words[before]).flow());
        !matches!(
            before,
            Some(Flow::Next | Flow::Cond(_) | Flow::Call(_) | Flow::CallReg)
        )
    }

    /// The last instruction before `at` that writes a register, by address, and what it computes.
    fn last(&self, register: Reg, at: usize, far: usize) -> Option<(usize, Value)> {
        // Nothing writes ZR.
        let own = 1u32.checked_shl(register.0.into())?;
        let from = at.saturating_sub(far);
        let found = (from..at).rev().find_map(|at| {
            let inst = decode(self.words[at]);
            (inst.defs().x & own != 0).then_some((at, inst))
        });
        let (at, inst) = found?;
        let value = match inst {
            Inst::Adr { off, .. } => Value::Place(at as i64 * 4 + i64::from(off)),
            Inst::Adrp { off, .. } => Value::Place(((at as i64 * 4) & !0xfff) + off),
            Inst::AddSubImm {
                sf: true,
                sub,
                rn,
                imm,
                ..
            } => Value::Sum(rn, if sub { -i64::from(imm) } else { imm.into() }),
            Inst::LogicReg {
                rn: Reg::ZR,
                rm,
                amount: 0,
                op: a64::LogicOp::Orr,
                ..
            } => Value::Sum(rm, 0),
            Inst::AddSubReg {
                sf: true,
                sub: false,
                rn,
                rm,
                shift: Shift::Lsl,
                amount,
                ..
            } => Value::Scaled(rn, rm, Extend::Uxtx, amount),
            Inst::AddSubExt {
                sf: true,
                sub: false,
                rn,
                rm,
                ext,
                amount,
                ..
            } => Value::Scaled(rn, rm, ext, amount),
            Inst::Load {
                size: size @ (Size::B | Size::H | Size::S),
                fill,
                addr: Addr::Reg { rn, rm, .. },
                ..
            } => Value::Entry(size, fill, rn, rm),
            _ => Value::Other,
        };
        Some((at, value))
    }

    /// The place in memory that a register holds, before `at`.
    fn place(&self, register: Reg, at: usize, depth: u32) -> Option<i64> {
        match self.last(register, at, FAR)? {
            (_, Value::Place(place)) => Some(place),
            (at, Value::Sum(from, add)) if depth > 0 => {
                Some(self.place(from, at, depth - 1)? + add)
            }
            _ => None,
        }
    }

    /// How many values a register has at `at`, by a comparison with a constant and a branch for all
    /// others, or for these.
    fn bound(&self, register: Reg, at: usize) -> Option<usize> {
        let mut above = None;
        for at in (at.saturating_sub(NEAR)..at).rev() {
            match decode(self.words[at]) {
                Inst::BCond { cond, .. } => above = Some(cond),
                Inst::CondSel { cond, .. } => above = Some(cond),
                Inst::AddSubImm {
                    sub: true,
                    s: true,
                    rd: Reg::ZR,
                    rn,
                    imm,
                    ..
                } if rn == register => {
                    return match above? {
                        Cond::Hi | Cond::Ls => Some(imm as usize + 1),
                        Cond::Cs | Cond::Cc => Some(imm as usize),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RET: u32 = 0xd65f_03c0;
    const BR_X16: u32 = 0xd61f_0200;

    /// The targets of the last word but for those that a table leads to.
    fn found(words: &[u32], at: u32, table: (i64, &[u8])) -> Vec<u32> {
        targets(words, at, &mut |offset: i64, into: &mut [u8]| {
            assert_eq!(offset, table.0);
            let count = into.len().min(table.1.len());
            into[..count].copy_from_slice(&table.1[..count]);
            true
        })
    }

    #[test]
    fn a_table_of_bytes_is_read_as_far_as_the_comparison_says() {
        let words = [
            0x7100_0c1f, // cmp w0, #3
            0x5400_0148, // b.hi, to word 11
            0xb000_0009, // adrp x9, the next page
            0x9110_0129, // add x9, x9, #0x400
            0x1000_0070, // adr x16, to word 7
            0x3860_692a, // ldrb w10, [x9, x0]
            0x8b0a_0a10, // add x16, x16, x10, lsl #2
            BR_X16,
            RET,
            RET,
            RET,
            RET,
        ];
        // The entry behind the last one is not looked at.
        let table = (0x1400, &[1, 2, 1, 4, 3][..]);
        assert_eq!(found(&words, 7, table), [8, 9, 11]);
    }

    #[test]
    fn a_table_of_distances_from_itself_is_read_until_it_makes_no_sense() {
        let words = [
            0x1000_0109, // adr x9, to word 8
            0xb8a0_7930, // ldrsw x16, [x9, x0, lsl #2]
            0x8b09_0210, // add x16, x16, x9
            BR_X16,
            RET,
            RET,
            0,
            0,
        ];
        let entries: Vec<u8> = [-16, -12, 1 << 20, -16]
            .iter()
            .flat_map(|entry: &i32| entry.to_le_bytes())
            .collect();
        assert_eq!(found(&words, 3, (32, &entries)), [4, 5]);
    }

    #[test]
    fn any_other_branch_has_no_known_targets() {
        let none = |_: i64, _: &mut [u8]| -> bool { panic!("nothing to read") };
        assert!(targets(&[RET, BR_X16], 1, &mut { none }).is_empty());
        assert!(targets(&[0xf940_0010, BR_X16], 1, &mut { none }).is_empty());
    }

    /// The blocks that `tests/blocks.rs` runs on the CPU have to meet each limit of a unit from both sides.
    #[test]
    fn large_blocks_go_beyond_every_limit() {
        extern crate std;
        use std::sync::OnceLock;

        use a64_tests::block::{Kind, LARGE, Maker};
        use a64_tests::table::Table;
        use a64_tests::{CODE_AT, WINDOW_AT};

        use unit::Words;

        use crate::maker::LIMIT;
        use crate::region::{MOST_PLACES, region};

        static TABLE: OnceLock<Table> = OnceLock::new();
        let maker = Maker::new(TABLE.get_or_init(Table::new));
        // Of each limit, how many are within it and how many beyond.
        let [mut words, mut steps, mut wide, mut near, mut far, mut bound] = [[0u32; 2]; 6];
        for number in LARGE..LARGE + 1000 {
            let block = maker.block(Kind::Memory, number);
            words[usize::from(block.words.len() > Words::MOST)] += 1;
            let page = &block.words[..block.words.len().min(Words::MOST)];
            let mut peek = |offset: i64, to: &mut [u8]| {
                let at = CODE_AT.wrapping_add_signed(offset).wrapping_sub(WINDOW_AT);
                let from = usize::try_from(at).ok().and_then(|at| {
                    let memory: &[u8] = &*block.memory;
                    memory.get(at..at.checked_add(to.len())?)
                });
                from.inspect(|from| to.copy_from_slice(from)).is_some()
            };
            let taken = region(
                page,
                0,
                LIMIT,
                unit::Ctx::TBI,
                [&Words::NONE; 2],
                &mut peek,
                &mut crate::region::Buffers::default(),
            );
            steps[usize::from(taken.steps.len() == LIMIT as usize)] += 1;
            let code = Code { words: page };
            for step in &taken.steps {
                let at = step.word as usize;
                let to = targets(page, step.word, &mut peek);
                if let (Some(first), Some(last)) = (to.first(), to.last()) {
                    wide[usize::from(last - first >= MOST_PLACES)] += 1;
                }
                let Inst::Load {
                    addr: Addr::Reg { rn, rm, .. },
                    ..
                } = step.inst
                else {
                    continue;
                };
                let branch = page[at..]
                    .iter()
                    .take(4)
                    .position(|&word| matches!(decode(word).flow(), Flow::JumpReg));
                if branch.is_none() {
                    continue;
                }
                // A table's entry is loaded: where its address and its index come from.
                if let Some((from, _)) = code.last(rn, at, at) {
                    far[usize::from(at - from > FAR)] += 1;
                }
                let compared = page[..at].iter().rposition(|&word| {
                    matches!(decode(word), Inst::AddSubImm { s: true, rd: Reg::ZR, rn, .. } if rn == rm)
                });
                if let Some(from) = compared {
                    near[usize::from(at - from > NEAR)] += 1;
                    if let Inst::AddSubImm { imm, .. } = decode(page[from]) {
                        bound[usize::from(imm as usize + 1 > MOST)] += 1;
                    }
                }
            }
        }
        let limits = [
            ("Words::MOST", words),
            ("LIMIT", steps),
            ("MOST_PLACES", wide),
            ("NEAR", near),
            ("FAR", far),
            ("MOST", bound),
        ];
        std::println!("{limits:?}");
        for (name, [within, beyond]) in limits {
            assert!(within > 2 && beyond > 2, "{name}: {within}, {beyond}");
        }
    }
}
