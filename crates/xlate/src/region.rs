//! Which ARM instructions a unit is made of, and which of the flags each one's successors read.

use alloc::vec::Vec;

use a64::{Flow, HintOp, Inst, Mask, Reg, Wb, decode};
use runtime::Peek;
use unit::Ctx;

use crate::switch::targets;
use crate::system::DC_ZVA;

/// The most words a request has: a page of 16 KiB.
pub(crate) const MOST_WORDS: usize = 4096;
/// The largest table of a branch in the unit, in entries of 4 bytes: one for each word from its first
/// target to its last.
const MOST_PLACES: u32 = 1024;

/// A set of words.
#[derive(Clone)]
struct Words([u64; MOST_WORDS / 64]);

impl Words {
    fn has(&self, word: u32) -> bool {
        self.0[word as usize / 64] >> (word % 64) & 1 != 0
    }

    fn add(&mut self, word: u32) {
        self.0[word as usize / 64] |= 1 << (word % 64);
    }
}

/// One instruction of the region.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Step {
    /// Counted from the request's first.
    pub(crate) word: u32,
    pub(crate) inst: Inst,
    /// Something but the instruction before it leads here, so it has an entry: registers in the plan,
    /// flags saved.
    pub(crate) leader: bool,
    /// The flags that are read before they are written, once this instruction is done. One bit each, as
    /// in [`a64::Mask::nzcv`].
    pub(crate) live: u8,
    /// Those that are read before they are written from here on, this instruction included.
    pub(crate) needs: u8,
    pub(crate) uses: Mask,
    pub(crate) defs: Mask,
    pub(crate) after: After,
    /// The place in the region of the word it jumps to, if that is one of the region's.
    pub(crate) to: Option<u32>,
    /// For a branch through a register whose targets are known, their number in [`Region::switches`].
    pub(crate) switch: Option<u16>,
}

/// Everything reached from an entry.
#[derive(Debug, Default)]
pub(crate) struct Region {
    /// In the order of their addresses.
    pub(crate) steps: Vec<Step>,
    /// The places of the steps that a branch through a register may go to, sorted. No step has the
    /// number of an empty one.
    pub(crate) switches: Vec<Vec<u32>>,
}

/// Where control goes after an instruction, as far as the region is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct After {
    /// To the next instruction.
    pub(crate) next: bool,
    /// To this word, which may be outside the request.
    pub(crate) jump: Option<i64>,
}

/// All flags.
pub(crate) const ALL: u8 = 15;

/// What happens after `inst`, at `word`. An instruction whose stub never comes back has no successor: the
/// vCPU goes on through a lookup.
pub(crate) fn after(word: u32, inst: &Inst, ctx: Ctx) -> After {
    let to = |offset: i64| Some(i64::from(word) + offset / 4);
    let (next, jump) = match inst.flow() {
        Flow::Next => (comes_back(inst, ctx), None),
        Flow::Jump(offset) => (false, to(offset)),
        Flow::Cond(offset) => (true, to(offset)),
        // The function called is another unit's. It comes back to the next instruction.
        Flow::Call(_) | Flow::CallReg => (true, None),
        Flow::JumpReg | Flow::Ret | Flow::Exception => (false, None),
    };
    After { next, jump }
}

/// Whether an instruction that branches nowhere is one the runtime goes on after by itself.
fn comes_back(inst: &Inst, ctx: Ctx) -> bool {
    use a64::BarrierOp::{Clrex, Dmb, Dsb, DsbNxs, Isb, Sb};
    match inst {
        Inst::Sys { op, .. } => *op == DC_ZVA,
        Inst::Sve(_) | Inst::Sme(_) | Inst::Amx(_) | Inst::WaitUntil { .. } => false,
        Inst::Barrier { op, .. } => match op {
            Dmb | Clrex | Isb | Sb => true,
            Dsb | DsbNxs => ctx.has(Ctx::EL1),
        },
        Inst::Hint { op, .. } => !waits(*op),
        _ => true,
    }
}

/// The hints that aren't taken for nothing.
pub(crate) fn waits(op: HintOp) -> bool {
    matches!(
        op,
        HintOp::Yield | HintOp::Wfe | HintOp::Wfi | HintOp::Sev | HintOp::Sevl
    )
}

/// Whether functions begin like this. Behind a call, it means that the call does not come back, and what
/// follows it is another function. Where it does come back, the unit is left there.
fn begins_function(inst: &Inst) -> bool {
    matches!(
        *inst,
        Inst::Pac {
            auth: false,
            rd: Reg(30),
            ..
        } | Inst::AddSubImm {
            sf: true,
            sub: true,
            s: false,
            rd: Reg::SP,
            rn: Reg::SP,
            ..
        } | Inst::StorePair {
            rn: Reg::SP,
            wb: Wb::Pre,
            ..
        }
    )
}

/// Everything reached from `entry` without leaving `words`, up to `limit` instructions.
pub(crate) fn region(
    words: &[u32],
    entry: u32,
    limit: u32,
    ctx: Ctx,
    peek: &mut Peek<'_>,
) -> Region {
    let inside = |word: i64| {
        u32::try_from(word)
            .ok()
            .filter(|&w| (w as usize) < words.len())
    };
    let mut seen = Words([0; MOST_WORDS / 64]);
    let mut leaders = seen.clone();
    leaders.add(entry);
    let mut steps = Vec::new();
    let mut switches = Vec::new();
    let mut open = Vec::from([entry]);
    while let Some(start) = open.pop() {
        let mut word = start;
        while (word as usize) < words.len() && !seen.has(word) && (steps.len() as u32) < limit {
            seen.add(word);
            let inst = decode(words[word as usize]);
            let after = after(word, &inst, ctx);
            let mut switch = None;
            if inst.flow() == Flow::JumpReg {
                let targets = targets(words, word, peek);
                if !targets.is_empty() {
                    targets.iter().for_each(|&to| leaders.add(to));
                    open.extend(&targets);
                    switch = Some(switches.len() as u16);
                    switches.push(targets);
                }
            }
            steps.push(Step {
                word,
                inst,
                leader: false,
                live: ALL,
                needs: 0,
                uses: inst.uses(),
                defs: inst.defs(),
                after,
                to: None,
                switch,
            });
            if let Some(target) = after.jump.and_then(inside) {
                leaders.add(target);
                open.push(target);
            }
            if !after.next {
                break;
            }
            word += 1;
            let called = matches!(inst.flow(), Flow::Call(_) | Flow::CallReg);
            if called && let Some(&next) = words.get(word as usize) {
                if begins_function(&decode(next)) {
                    break;
                }
                leaders.add(word);
            }
        }
    }
    steps.sort_unstable_by_key(|step| step.word);
    for at in 0..steps.len() {
        let to = steps[at].after.jump.and_then(|word| find(&steps, word));
        steps[at].to = to.map(|to| to as u32);
        steps[at].leader = leaders.has(steps[at].word);
    }
    for targets in &mut switches {
        // Some may have been too many for the limit.
        let places = targets.iter().filter_map(|&to| find(&steps, to.into()));
        *targets = places.map(|place| place as u32).collect();
        // They are sorted. A branch over more than that goes by a lookup, and so is no switch to anyone: what
        // comes before it has to leave the registers where a lookup's target has them.
        let word = |at: Option<&u32>| at.map_or(0, |&at| steps[at as usize].word);
        if word(targets.last()) - word(targets.first()) >= MOST_PLACES {
            targets.clear();
        }
    }
    for step in &mut steps {
        let targets = step.switch.and_then(|at| switches.get(usize::from(at)));
        if targets.is_none_or(Vec::is_empty) {
            step.switch = None;
        }
    }
    flags(&mut steps);
    Region { steps, switches }
}

/// The place of `word` in the region.
pub(crate) fn find(steps: &[Step], word: i64) -> Option<usize> {
    let word = u32::try_from(word).ok()?;
    steps.binary_search_by_key(&word, |step| step.word).ok()
}

/// Fills in [`Step::live`] and [`Step::needs`]. Whoever comes after the region may read every flag.
fn flags(steps: &mut [Step]) {
    // A loop's end is met before its start, so what it needs shows in the round after.
    loop {
        let mut changed = false;
        for at in (0..steps.len()).rev() {
            let step = steps[at];
            let next = match step.inst.flow() {
                // What a called function does with them is not known.
                Flow::Call(_) | Flow::CallReg => ALL,
                _ if step.after.next => match steps.get(at + 1) {
                    Some(next) if next.word == step.word + 1 => next.needs,
                    _ => ALL,
                },
                _ if step.after.jump.is_none() => ALL,
                _ => 0,
            };
            let jump = match step.to {
                Some(to) => steps[to as usize].needs,
                None if step.after.jump.is_some() => ALL,
                None => 0,
            };
            let live = next | jump;
            let needs = step.uses.nzcv | live & !step.defs.nzcv;
            changed |= needs != step.needs;
            steps[at].needs = needs;
            steps[at].live = live;
        }
        if !changed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reach(words: &[u32], entry: u32, limit: u32) -> Vec<Step> {
        region(words, entry, limit, Ctx::EL1, &mut |_, _| false).steps
    }

    const RET: u32 = 0xd65f_03c0;
    const NOP: u32 = 0xd503_201f;
    /// `cmp x0, x1`
    const CMP: u32 = 0xeb01_001f;
    /// `b.eq`, `b` and `bl` by so many words.
    const fn b_eq(words: i32) -> u32 {
        0x5400_0000 | (words as u32 & 0x7_ffff) << 5
    }
    const fn b(words: i32) -> u32 {
        0x1400_0000 | words as u32 & 0x03ff_ffff
    }
    const fn bl(words: i32) -> u32 {
        0x9400_0000 | words as u32 & 0x03ff_ffff
    }

    fn words(steps: &[Step]) -> Vec<u32> {
        steps.iter().map(|step| step.word).collect()
    }
    fn leaders(steps: &[Step]) -> Vec<u32> {
        let leaders = steps.iter().filter(|step| step.leader);
        leaders.map(|step| step.word).collect()
    }

    #[test]
    fn a_region_is_what_the_entry_reaches_without_calls() {
        //            0    1        2    3        4    5    6
        let code = [RET, b_eq(3), NOP, bl(-3), RET, NOP, RET];
        let steps = reach(&code, 1, 100);
        assert_eq!(words(&steps), [1, 2, 3, 4]);
        assert_eq!(leaders(&steps), [1, 4]);
        let steps = reach(&code, 5, 100);
        assert_eq!(words(&steps), [5, 6]);
    }

    #[test]
    fn a_function_behind_a_call_is_not_part_of_the_region() {
        // PACIBSP; SUB SP, SP, #64; STP X29, X30, [SP, #-16]!
        for begins in [0xd503_237f, 0xd101_03ff, 0xa9bf_7bfd] {
            assert_eq!(words(&reach(&[NOP, bl(9), begins, RET], 0, 100)), [0, 1]);
            assert_eq!(words(&reach(&[NOP, begins, RET], 0, 100)), [0, 1, 2]);
        }
    }

    #[test]
    fn a_branch_out_of_the_words_ends_the_region() {
        let steps = reach(&[NOP, b_eq(100), b(-5)], 0, 100);
        assert_eq!(words(&steps), [0, 1, 2]);
        assert_eq!(leaders(&steps), [0]);
        assert_eq!(words(&reach(&[NOP, NOP], 1, 100)), [1]);
    }

    #[test]
    fn the_limit_holds_however_long_the_code_is() {
        assert_eq!(words(&reach(&[NOP; 50], 3, 4)), [3, 4, 5, 6]);
    }

    #[test]
    fn flags_live_from_their_writing_to_their_last_reading() {
        let live = |code: &[u32]| -> Vec<u8> {
            let steps = reach(code, 0, 100);
            steps.iter().map(|step| step.live).collect()
        };
        const Z: u8 = Mask::Z;
        // Both ways lead to another CMP.
        assert_eq!(live(&[CMP, NOP, b_eq(1), CMP, RET])[..4], [Z, Z, 0, ALL]);
        // One of them leaves.
        assert_eq!(live(&[CMP, b_eq(9), CMP, RET])[..3], [ALL, ALL, ALL]);
        // Around a loop: the second round reads what the first wrote.
        assert_eq!(live(&[CMP, b_eq(2), b(-1), CMP, RET])[..3], [Z, Z, Z]);
    }
}
