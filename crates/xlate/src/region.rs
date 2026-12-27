//! Which ARM instructions a unit is made of, and which of the flags each one's successors read.

use alloc::vec::Vec;

use a64::{Flow, HintOp, Inst, Mask, Order, Reg, Size, Wb, decode};
use runtime::Peek;
use unit::{Ctx, Words};

use crate::switch::targets;
use crate::system::{DC_ZVA, IC_IVAU, cleans_address, cleans_set};

/// The largest table of a branch in the unit, in entries of 4 bytes: one for each word from its first
/// target to its last.
pub(crate) const MOST_PLACES: u32 = 1024;

/// The places of a region's words among its steps, by the count of those before each: no search.
#[derive(Clone, Debug)]
struct Places {
    words: Words,
    /// How many of them are before each 64.
    before: [u16; Words::MOST / 64],
}

impl Places {
    fn new(words: Words) -> Places {
        let mut sum = 0;
        let before = words.0.map(|of| {
            let before = sum;
            sum += of.count_ones() as u16;
            before
        });
        Places { words, before }
    }

    fn of(&self, word: i64) -> Option<usize> {
        let word = usize::try_from(word).ok()?;
        let all = self.words.0.get(word / 64)?;
        let own = 1 << (word % 64);
        let below = (all & (own - 1)).count_ones() as usize;
        (all & own != 0).then(|| usize::from(self.before[word / 64]) + below)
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
    /// Control goes on to the next instruction.
    pub(crate) next: bool,
    pub(crate) kind: Kind,
    pub(crate) jump: Jump,
    /// For a branch through a register whose targets are known, their number in [`Region::switches`].
    pub(crate) switch: Option<u16>,
    /// The pages of programs are open to EL1 as it starts: [`Region::open_for_users`].
    pub(crate) open: bool,
}

// Many of them are written and read for each unit, and a larger one is copied by a call.
const _: () = assert!(size_of::<Step>() == 64);

impl Step {
    /// Whether it may jump somewhere, which the region need not have.
    pub(crate) fn jumps(&self) -> bool {
        self.jump != Jump::Never
    }

    /// The place in the region of what it jumps to, if that is one of the region's.
    pub(crate) fn to(&self) -> Option<usize> {
        match self.jump {
            Jump::To(place) => Some(place as usize),
            Jump::Never | Jump::Out => None,
        }
    }
}

/// What an instruction does to the flow of control: [`Flow`] without where to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Next,
    Jump,
    Cond,
    Call,
    JumpReg,
    Ret,
    Exception,
}

impl From<Flow> for Kind {
    fn from(flow: Flow) -> Kind {
        match flow {
            Flow::Next => Kind::Next,
            Flow::Jump(_) => Kind::Jump,
            Flow::Cond(_) => Kind::Cond,
            Flow::Call(_) | Flow::CallReg => Kind::Call,
            Flow::JumpReg => Kind::JumpReg,
            Flow::Ret => Kind::Ret,
            Flow::Exception => Kind::Exception,
        }
    }
}

/// Where a branch goes whose target is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Jump {
    /// It is no such branch.
    Never,
    /// Out of the region.
    Out,
    /// To the step at this place in the region.
    To(u32),
}

/// Everything reached from an entry.
#[derive(Debug)]
pub(crate) struct Region {
    /// In the order of their addresses.
    pub(crate) steps: Vec<Step>,
    /// The places of the steps that a branch through a register may go to, sorted. No step has the
    /// number of an empty one.
    pub(crate) switches: Vec<Vec<u32>>,
    places: Places,
}

impl Region {
    /// The place of `word` among the steps.
    pub(crate) fn find(&self, word: i64) -> Option<usize> {
        self.places.of(word)
    }

    /// For EL1: decides where the pages of programs stay open from one LDTR or STTR to the next, as opening
    /// and closing them takes longer than several accesses. They do as long as nothing comes in between that
    /// can't have them open. In a loop that copies, that is from before its first round to after its last.
    pub(crate) fn open_for_users(&mut self) {
        let steps = &mut self.steps;
        if !steps.iter().any(|step| is_users(&step.inst)) {
            return;
        }
        let next = |steps: &[Step], at: usize| {
            let step = &steps[at];
            let follows = |next: &&Step| step.next && next.word == step.word + 1;
            steps.get(at + 1).filter(follows).map(|_| at + 1)
        };
        // Those from which one is reached.
        let mut before = alloc::vec![false; steps.len()];
        loop {
            let mut changed = false;
            for at in (0..steps.len()).rev() {
                let ways = [next(steps, at), steps[at].to()];
                let reached = is_users(&steps[at].inst)
                    || stays_open(&steps[at].inst)
                        && ways.into_iter().flatten().any(|to| before[to]);
                changed |= reached != before[at];
                before[at] = reached;
            }
            if !changed {
                break;
            }
        }
        loop {
            let mut changed = false;
            for at in 0..steps.len() {
                if steps[at].open || is_users(&steps[at].inst) {
                    let ways = [next(steps, at), steps[at].to()];
                    for to in ways.into_iter().flatten().filter(|&to| before[to]) {
                        changed |= !steps[to].open;
                        steps[to].open = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }
}

/// An access of EL1 with EL0's rights.
pub(crate) fn is_users(inst: &Inst) -> bool {
    match *inst {
        Inst::Load { user, size, .. } | Inst::Store { user, size, .. } => user && size != Size::Q,
        _ => false,
    }
}

/// Whether an instruction of EL1 may run while the pages of programs are open: it leaves the unit in no way
/// that does not close them, and if it accesses memory, its code sees to it that PAN holds.
fn stays_open(inst: &Inst) -> bool {
    match *inst {
        Inst::Load { size, order, .. } | Inst::Store { size, order, .. } => {
            size != Size::Q && order == Order::No
        }
        Inst::LoadPair { .. }
        | Inst::StorePair { .. }
        | Inst::Prefetch { .. }
        | Inst::Adr { .. }
        | Inst::Adrp { .. }
        | Inst::AddSubImm { .. }
        | Inst::AddSubReg { .. }
        | Inst::AddSubExt { .. }
        | Inst::AddSubCarry { .. }
        | Inst::LogicImm { .. }
        | Inst::LogicReg { .. }
        | Inst::MovWide { .. }
        | Inst::Bitfield { .. }
        | Inst::Extr { .. }
        | Inst::ShiftReg { .. }
        | Inst::Unary { .. }
        | Inst::CondSel { .. }
        | Inst::CondCmpReg { .. }
        | Inst::CondCmpImm { .. }
        | Inst::B { .. }
        | Inst::BCond { .. }
        | Inst::Cbz { .. }
        | Inst::Tbz { .. } => true,
        Inst::Hint { op, .. } => !waits(op),
        _ => false,
    }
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

/// What happens after `inst`, at `word`, with this flow. An instruction whose stub never comes back has no
/// successor: the vCPU goes on through a lookup.
pub(crate) fn after(word: u32, inst: &Inst, flow: Flow, ctx: Ctx) -> After {
    let to = |offset: i64| Some(i64::from(word) + offset / 4);
    let (next, jump) = match flow {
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
        Inst::Sys { op, .. } => {
            *op == DC_ZVA
                || ctx.has(Ctx::EL1) && (cleans_address(*op) || cleans_set(*op) || *op == IC_IVAU)
        }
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

/// Whether a unit that has the instruction `word` goes on with the next one, and only code that looks for it there
/// would begin at that.
pub(crate) fn goes_on(word: u32, ctx: Ctx) -> bool {
    let inst = decode(word);
    let flow = inst.flow();
    after(0, &inst, flow, ctx).next && Kind::from(flow) != Kind::Call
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

/// Everything reached from `entry` without leaving `words`, up to `limit` instructions, but for the words in `ends`
/// and what is reached from those alone.
pub(crate) fn region(
    words: &[u32],
    entry: u32,
    limit: u32,
    ctx: Ctx,
    ends: &Words,
    peek: &mut Peek<'_>,
) -> Region {
    let inside = |word: i64| {
        u32::try_from(word)
            .ok()
            .filter(|&w| (w as usize) < words.len())
    };
    let mut seen = Words::NONE;
    let mut leaders = seen.clone();
    leaders.add(entry);
    let mut steps = Vec::new();
    let mut switches = Vec::new();
    let mut open = Vec::from([entry]);
    // Where each stretch of words begins among the steps.
    let mut stretches = Vec::new();
    while let Some(start) = open.pop() {
        let mut word = start;
        stretches.push(steps.len());
        while (word as usize) < words.len() && !seen.has(word) && (steps.len() as u32) < limit {
            seen.add(word);
            let inst = decode(words[word as usize]);
            let flow = inst.flow();
            let kind = Kind::from(flow);
            let after = after(word, &inst, flow, ctx);
            let mut switch = None;
            if kind == Kind::JumpReg {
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
                next: after.next,
                kind,
                // Its word until all places are known.
                jump: match after.jump {
                    Some(target) => inside(target).map_or(Jump::Out, Jump::To),
                    None => Jump::Never,
                },
                switch,
                open: false,
            });
            if let Some(target) = after.jump.and_then(inside) {
                leaders.add(target);
                open.push(target);
            }
            if !after.next {
                break;
            }
            word += 1;
            if kind == Kind::Call
                && let Some(&next) = words.get(word as usize)
            {
                if begins_function(&decode(next)) {
                    break;
                }
                leaders.add(word);
            }
        }
    }
    let mut steps = in_order(steps, &stretches);
    let mut places = Places::new(seen);
    if steps
        .iter()
        .any(|step| step.word != entry && ends.has(step.word))
    {
        (places, leaders) = cut(&mut steps, &places, &switches, entry, ends);
    }
    for step in &mut steps {
        if let Jump::To(word) = step.jump {
            let place = places.of(word.into());
            step.jump = place.map_or(Jump::Out, |place| Jump::To(place as u32));
        }
        step.leader = leaders.has(step.word);
    }
    for targets in &mut switches {
        // Some may have been too many for the limit.
        let found = targets.iter().filter_map(|&to| places.of(to.into()));
        *targets = found.map(|place| place as u32).collect();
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
    Region {
        steps,
        switches,
        places,
    }
}

/// Leaves out what is reached only through a word in `ends`, and gives the places and leaders of the rest. A word
/// in the middle of a loop ends nothing, or the loop would be in two units, unless the entry is in the middle of it
/// too: then this is only the way back to it.
fn cut(
    steps: &mut Vec<Step>,
    places: &Places,
    switches: &[Vec<u32>],
    entry: u32,
    ends: &Words,
) -> (Places, Words) {
    let from = places.of(entry.into()).unwrap_or_default();
    // How many more loops each step is in the middle of than the one before it.
    let mut loops = alloc::vec![0i32; steps.len() + 1];
    for (at, step) in steps.iter().enumerate() {
        if let Jump::To(word) = step.jump
            && let Some(to) = places.of(word.into())
            && to < at
            && !(to < from && from <= at)
        {
            loops[to + 1] += 1;
            loops[at + 1] -= 1;
        }
    }
    let mut depth = 0;
    let mut is_end = Words::NONE;
    for (step, change) in steps.iter().zip(loops) {
        depth += change;
        if depth == 0 && step.word != entry && ends.has(step.word) {
            is_end.add(step.word);
        }
    }
    let (mut seen, mut leaders) = (Words::NONE, Words::NONE);
    leaders.add(entry);
    let mut open = Vec::from([entry]);
    while let Some(mut word) = open.pop() {
        while !seen.has(word)
            && !is_end.has(word)
            && let Some(at) = places.of(word.into())
        {
            seen.add(word);
            let step = &steps[at];
            let targets = step.switch.and_then(|at| switches.get(usize::from(at)));
            let targets = targets.map_or(&[][..], Vec::as_slice);
            let jump = match step.jump {
                Jump::To(word) => Some(word),
                Jump::Never | Jump::Out => None,
            };
            for &to in targets.iter().chain(&jump) {
                leaders.add(to);
                open.push(to);
            }
            if !step.next {
                break;
            }
            word += 1;
            if step.kind == Kind::Call {
                leaders.add(word);
            }
        }
    }
    steps.retain(|step| seen.has(step.word));
    (Places::new(seen), leaders)
}

/// The steps by their words. Each stretch, of which `stretches` has the first places, is so already.
fn in_order(steps: Vec<Step>, stretches: &[usize]) -> Vec<Step> {
    if steps.is_sorted_by_key(|step| step.word) {
        return steps;
    }
    let ends = stretches[1..].iter().copied().chain([steps.len()]);
    let all = stretches
        .iter()
        .zip(ends)
        .map(|(&start, end)| &steps[start..end]);
    let mut all: Vec<&[Step]> = all.filter(|stretch| !stretch.is_empty()).collect();
    all.sort_unstable_by_key(|stretch| stretch[0].word);
    all.concat()
}

/// Fills in [`Step::live`] and [`Step::needs`]. Whoever comes after the region may read every flag.
fn flags(steps: &mut [Step]) {
    // A loop's end is met before its start, so what it needs shows in the round after.
    let mut loops = false;
    loop {
        let mut again = false;
        for at in (0..steps.len()).rev() {
            let step = &steps[at];
            let next = match step.kind {
                // What a called function does with them is not known.
                Kind::Call => ALL,
                _ if step.next => match steps.get(at + 1) {
                    Some(next) if next.word == step.word + 1 => next.needs,
                    _ => ALL,
                },
                _ if !step.jumps() => ALL,
                _ => 0,
            };
            let jump = match step.jump {
                Jump::To(to) => steps[to as usize].needs,
                Jump::Out => ALL,
                Jump::Never => 0,
            };
            let live = next | jump;
            let needs = step.uses.nzcv | live & !step.defs.nzcv;
            // Only where a branch goes backwards can have been looked at before its own turn.
            loops |= step.to().is_some_and(|to| to <= at);
            again |= loops && step.leader && needs != step.needs;
            steps[at].needs = needs;
            steps[at].live = live;
        }
        if !again {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn reach(words: &[u32], entry: u32, limit: u32) -> Vec<Step> {
        region(words, entry, limit, Ctx::EL1, &Words::NONE, &mut |_, _| {
            false
        })
        .steps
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
    fn a_region_ends_where_it_is_told_to() {
        //          0    1        2    3      4    5
        let code = [NOP, b_eq(3), NOP, b(-2), NOP, RET];
        let mut ends = Words::NONE;
        let mut reach = |entry, end| {
            ends.add(end);
            let region = region(&code, entry, 100, Ctx::EL1, &ends, &mut |_, _| false);
            let jumps = region.steps.iter().map(|step| step.jump);
            (words(&region.steps), jumps.collect::<Vec<_>>())
        };
        let (never, out) = (Jump::Never, Jump::Out);
        // Its first word is there, whoever else begins at it.
        let all = vec![never, Jump::To(4), never, Jump::To(1), never, never];
        assert_eq!(reach(0, 0), (vec![0, 1, 2, 3, 4, 5], all));
        assert_eq!(
            reach(0, 4),
            (vec![0, 1, 2, 3], vec![never, out, never, Jump::To(1)])
        );
        assert_eq!(reach(2, 1), (vec![2, 3], vec![never, out]));
    }

    #[test]
    fn a_loop_stays_whole() {
        //          0    1    2    3         4
        let code = [NOP, CMP, NOP, b_eq(-2), RET];
        let reach = |entry, ends: &[u32]| {
            let mut words = Words::NONE;
            ends.iter().for_each(|&end| words.add(end));
            let steps = region(&code, entry, 100, Ctx::EL1, &words, &mut |_, _| false).steps;
            let words: Vec<u32> = steps.iter().map(|step| step.word).collect();
            (words, leaders(&steps))
        };
        // Others go to the middle of it.
        assert_eq!(reach(0, &[2]), (vec![0, 1, 2, 3, 4], vec![0, 1]));
        assert_eq!(reach(1, &[2, 3, 4]), (vec![1, 2, 3], vec![1]));
        // It is theirs.
        assert_eq!(reach(0, &[1]), (vec![0], vec![0]));
        // The way back to it, from its middle.
        assert_eq!(reach(2, &[1]), (vec![2, 3, 4], vec![2]));
        assert_eq!(reach(2, &[1, 3, 4]), (vec![2], vec![2]));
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

    /// Which instructions start with the pages of programs open.
    fn open(code: &[u32]) -> Vec<bool> {
        let mut region = region(code, 0, 100, Ctx::EL1, &Words::NONE, &mut |_, _| false);
        region.open_for_users();
        region.steps.iter().map(|step| step.open).collect()
    }

    #[test]
    fn the_pages_of_programs_stay_open_from_one_access_to_the_next() {
        const LDTR: u32 = 0xf840_0802;
        const LDR: u32 = 0xf940_0003;
        const DSB: u32 = 0xd503_3b9f;
        // No longer than to the last one, and not over what may leave the unit.
        assert_eq!(
            open(&[LDTR, LDR, LDTR, LDR, RET]),
            [false, true, true, false, false]
        );
        assert_eq!(open(&[LDTR, bl(9), LDTR, RET]), [false; 4]);
        assert_eq!(open(&[LDTR, DSB]), [false; 2]);
        assert_eq!(open(&[LDR, CMP, RET]), [false; 3]);
        // Around a loop, from its start on, but not on the way there.
        let copy = [NOP, LDTR, LDR, CMP, b_eq(-3), LDR, RET];
        assert_eq!(open(&copy), [false, true, true, true, true, false, false]);
        // A branch over an access may lead to another.
        let both = [LDTR, b_eq(2), LDTR, LDTR, RET];
        assert_eq!(open(&both), [false, true, true, true, false]);
    }
}
