//! Which host registers hold which ARM registers in each part of a unit.
//!
//! The plan has places for 11 general registers and 13 vector ones. Code that works with others loads and
//! stores them at every instruction, so a part of a unit may keep them elsewhere than the plan does. A
//! part is the whole region, or a loop in it: all from the target of a branch backwards to that branch, if
//! the one leads to the other. If a loop is more than that, or not a loop at all, that costs time and
//! nothing else, as whatever goes from one part to another moves the registers.
//!
//! A part starts from the map around it. It then takes in the register it uses most among those that are
//! in the vCPU, in place of the one it uses least, and so on, as long as that saves more than the moves
//! cost: on the way in and out, around each call, and before what else leaves the unit, as that is all
//! done in the plan. Each use and each move counts as often as it is likely to happen: a loop goes round
//! [`TURNS`] times, and a branch goes either way as often.

use alloc::vec::Vec;
use core::cmp::Reverse;
use core::ops::Range;

use a64::{ExcOp, Inst};
use unit::{Home, MapId, RegisterMap};

use crate::region::{Kind, Region, Step};

/// How often a loop is taken to go round.
const TURNS: u32 = 8;
/// What stands for once.
const ONCE: u32 = 1 << 9;
/// The most often anything is taken to happen. The uses in the largest region then add up in 32 bits.
const MOST: u32 = ONCE * TURNS.pow(3);
/// A region with fewer instructions, and without a loop, is left in the plan.
const SMALL: usize = 12;

/// A set of X0 to X30 and SP, and one of V0 to V31, as in [`a64::Mask`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Set {
    pub(crate) x: u32,
    pub(crate) v: u32,
}

impl Set {
    const ALL: Set = Set { x: !0, v: !0 };
}

/// A register map in use.
#[derive(Clone, Debug)]
pub(crate) struct Kept {
    pub(crate) map: RegisterMap,
    pub(crate) id: MapId,
    /// The registers that are not where the plan has them.
    pub(crate) moved: Set,
    /// Of those in host registers, the ones whose place in the vCPU may hold an old value.
    pub(crate) stale: Set,
}

impl Kept {
    /// The registers whose place in the vCPU has their value, by this map.
    pub(crate) fn current(&self) -> Set {
        let slots = |homes: &[Home; 32]| {
            (0..32).fold(0, |slots, at| {
                slots | u32::from(homes[at] == Home::Slot) << at
            })
        };
        Set {
            x: !self.stale.x | slots(&self.map.x),
            v: !self.stale.v | slots(&self.map.v),
        }
    }
}

/// The maps of a region. The first is the plan's.
#[derive(Debug)]
pub(crate) struct Maps {
    pub(crate) kept: Vec<Kept>,
    /// For each step, the number of its map.
    pub(crate) of: Vec<u16>,
}

/// The members of a set.
pub(crate) fn members(mut set: u32) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let first = set.trailing_zeros() as usize;
        set &= set.checked_sub(1)?;
        Some(first)
    })
}

impl Maps {
    /// The number of a map that holds in between.
    pub(crate) fn between(&mut self, map: RegisterMap) -> u16 {
        let known = self.kept.iter().position(|kept| kept.map == map);
        let number = known.unwrap_or_else(|| {
            self.kept.push(Kept {
                map,
                id: MapId(self.kept.len() as u16),
                moved: Set::default(),
                stale: Set::ALL,
            });
            self.kept.len() - 1
        });
        number as u16
    }

    /// All but the plan's, as a unit has them.
    pub(crate) fn finish(self, out: &mut Vec<RegisterMap>) {
        let own = self.kept.into_iter().skip(1);
        out.extend(own.map(|kept| kept.map));
    }
}

/// The number of the plan's map.
pub(crate) const PLAN: u16 = 0;

/// The whole region, or a loop.
struct Part {
    start: usize,
    end: usize,
    /// The one around it, which comes before it.
    parent: usize,
    /// How often each register is read or written, X0 to SP and then V0 to V31.
    uses: [u32; 64],
    /// The registers written.
    defs: Set,
    /// How often control comes from the part around it or goes there.
    ways: u32,
    /// How often control comes from the plan or goes there, those inside it included.
    plan: u32,
    /// The number of its map.
    map: u16,
}

impl Part {
    fn new(start: usize, end: usize, parent: usize) -> Part {
        Part {
            start,
            end,
            parent,
            uses: [0; 64],
            defs: Set::default(),
            ways: 0,
            plan: 0,
            map: PLAN,
        }
    }

    fn has(&self, step: usize) -> bool {
        (self.start..self.end).contains(&step)
    }
}

/// Instructions that run one after the other.
struct Block {
    start: usize,
    end: usize,
    /// Those it leads to, in [`Blocks::ways`]: the next one, and the targets of its branch.
    to: Range<u32>,
    /// How many ways out of it lead out of the region.
    out: u32,
    /// It ends the program, or leads only to what does, so it hardly ever runs.
    dies: bool,
    /// How often it runs.
    often: u32,
}

struct Blocks {
    /// By their addresses.
    all: Vec<Block>,
    ways: Vec<u16>,
}

impl Blocks {
    /// The numbers of the blocks that one leads to.
    fn to(&self, block: usize) -> &[u16] {
        let Range { start, end } = self.all[block].to;
        &self.ways[start as usize..end as usize]
    }
}

/// Chooses the maps of a region that is entered at the step `entry`.
pub(crate) fn choose(region: &Region, entry: usize, plan: &RegisterMap) -> Maps {
    let steps = &region.steps[..];
    let mut maps = Maps {
        kept: Vec::from([Kept {
            map: plan.clone(),
            id: MapId::PLAN,
            moved: Set::default(),
            stale: Set::ALL,
        }]),
        of: alloc::vec![PLAN; steps.len()],
    };
    let branches_back = |(at, step): (usize, &Step)| step.to().is_some_and(|to| to <= at);
    if steps.len() < SMALL && !steps.iter().enumerate().any(branches_back) {
        return maps;
    }
    let (mut blocks, first) = blocks(region, entry);
    let (order, back) = order(&blocks, first);
    let mut parts = parts(&blocks.all, &back, steps.len());
    frequencies(&mut blocks, &order, first, &mut parts);
    count(steps, &blocks.all, &mut parts, &mut maps.of);
    for at in 0..parts.len() {
        let around = parts[parts[at].parent].map;
        parts[at].map = own(&parts[at], around, &mut maps.kept);
    }
    for of in &mut maps.of {
        *of = parts[usize::from(*of)].map;
    }
    maps
}

/// The blocks, and the number of the one that begins at `entry`.
fn blocks(region: &Region, entry: usize) -> (Blocks, usize) {
    let steps = &region.steps[..];
    let mut blocks: Vec<Block> = Vec::new();
    let mut starts = true;
    // The number of the last block that has begun, for each step.
    let mut number = alloc::vec![0; steps.len()];
    for (at, step) in steps.iter().enumerate() {
        if starts || step.leader {
            blocks.push(Block {
                start: at,
                end: at,
                to: 0..0,
                out: 0,
                dies: false,
                often: 0,
            });
        }
        number[at] = blocks.len() as u16 - 1;
        if let Some(block) = blocks.last_mut() {
            block.end = at + 1;
        }
        let next = steps.get(at + 1);
        starts = step.jumps() || next.is_none_or(|next| next.word != step.word + 1);
        starts |= !step.next;
    }
    let mut all_ways = Vec::with_capacity(blocks.len() * 2);
    for block in &mut blocks {
        let first = all_ways.len() as u32;
        let last = &steps[block.end - 1];
        let next = steps
            .get(block.end)
            .filter(|next| next.word == last.word + 1);
        if last.next && next.is_some() {
            all_ways.push(number[block.end]);
        }
        all_ways.extend(last.to().map(|to| number[to]));
        if let Some(switch) = last.switch {
            let targets = region.switches[usize::from(switch)].iter();
            all_ways.extend(targets.map(|&to| number[to as usize]));
        }
        block.to = first..all_ways.len() as u32;
        let ways = u32::from(last.next) + u32::from(last.jumps());
        // What goes to a register's address, returns or raises an exception leaves in one way too.
        let brk = matches!(
            last.inst,
            Inst::Undefined(_) | Inst::Exc { op: ExcOp::Brk, .. }
        );
        // A call that nothing comes behind doesn't come back.
        block.dies = brk || calls(last) && next.is_none();
        // Where a branch with known targets goes to another one is not worth a guess.
        block.out = ways.max(1).saturating_sub(block.to.end - first);
    }
    let first = usize::from(number[entry]);
    let blocks = Blocks {
        all: blocks,
        ways: all_ways,
    };
    (blocks, first)
}

fn calls(step: &Step) -> bool {
    step.kind == Kind::Call
}

/// The blocks that `first` leads to, each behind those that lead to it, but for the ways back: from a
/// block to one that the way to it went through. Those come second.
fn order(blocks: &Blocks, first: usize) -> (Vec<usize>, Vec<(usize, usize)>) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Seen {
        No,
        Open,
        Done,
    }
    let mut seen = alloc::vec![Seen::No; blocks.all.len()];
    let mut order = Vec::with_capacity(blocks.all.len());
    let mut back = Vec::new();
    // The way to where it is, each with how many of its ways on have been taken.
    let mut way = Vec::from([(first, 0)]);
    seen[first] = Seen::Open;
    while let Some((at, taken)) = way.last_mut() {
        let at = *at;
        let Some(to) = blocks.to(at).get(*taken) else {
            seen[at] = Seen::Done;
            order.push(at);
            way.pop();
            continue;
        };
        *taken += 1;
        let to = usize::from(*to);
        match seen[to] {
            Seen::No => {
                seen[to] = Seen::Open;
                way.push((to, 0));
            }
            Seen::Open => back.push((at, to)),
            Seen::Done => {}
        }
    }
    order.reverse();
    (order, back)
}

/// The region and its loops, each behind the one around it, by their starts.
fn parts(blocks: &[Block], back: &[(usize, usize)], len: usize) -> Vec<Part> {
    let mut parts = Vec::from([Part::new(0, len, 0)]);
    let backwards = back.iter().filter(|(from, to)| to <= from);
    let mut loops: Vec<_> = backwards
        .map(|&(from, to)| (blocks[to].start, blocks[from].end))
        .collect();
    loops.sort_unstable_by_key(|&(start, end)| (start, Reverse(end)));
    let mut inner = 0;
    for (start, end) in loops {
        while parts[inner].end <= start {
            inner = parts[inner].parent;
        }
        if inner != 0 && parts[inner].start == start {
            // The same loop, by another way back.
            continue;
        }
        // One that begins inside another ends there too.
        let mut around = inner;
        while parts[around].end < end {
            parts[around].end = end;
            around = parts[around].parent;
        }
        parts.push(Part::new(start, end, inner));
        inner = parts.len() - 1;
    }
    parts
}

/// Fills in how often each block runs, and each part's ways in and out.
fn frequencies(blocks: &mut Blocks, order: &[usize], first: usize, parts: &mut [Part]) {
    // The innermost part of each block.
    let mut inner = alloc::vec![0; blocks.all.len()];
    let (mut part, mut next) = (0, 1);
    for (at, block) in blocks.all.iter().enumerate() {
        while parts[part].end <= block.start {
            part = parts[part].parent;
        }
        while parts
            .get(next)
            .is_some_and(|next| next.start == block.start)
        {
            part = next;
            next += 1;
        }
        inner[at] = part;
    }
    for &at in order.iter().rev() {
        let Block { out, dies, .. } = blocks.all[at];
        let dies_on = |&to: &u16| blocks.all[usize::from(to)].dies;
        blocks.all[at].dies = dies || out == 0 && blocks.to(at).iter().all(dies_on);
    }
    let mut done = alloc::vec![false; blocks.all.len()];
    blocks.all[first].often = ONCE;
    parts[0].plan = ONCE;
    for &at in order {
        done[at] = true;
        let Block { start, out, .. } = blocks.all[at];
        let mut part = inner[at];
        if part != 0 && parts[part].start == start {
            blocks.all[at].often *= TURNS;
        }
        let often = blocks.all[at].often.clamp(1, MOST);
        blocks.all[at].often = often;
        parts[part].plan += out * often;
        let to = blocks.to(at).iter().map(|&to| usize::from(to));
        let lives = to.filter(|&to| !blocks.all[to].dies).count() as u32;
        let ways = (out + lives).max(1);
        for way in 0..blocks.to(at).len() {
            let to = usize::from(blocks.to(at)[way]);
            // Each time round takes one of the ways, but a way out only the last.
            let mut share = if blocks.all[to].dies { 0 } else { often / ways };
            part = inner[at];
            while !parts[part].has(blocks.all[to].start) {
                share = (often / TURNS).min(share);
                parts[part].ways += share;
                part = parts[part].parent;
            }
            let mut into = inner[to];
            while into != part && !parts[into].has(start) {
                parts[into].ways += share;
                into = parts[into].parent;
            }
            if !done[to] {
                blocks.all[to].often += share;
            }
        }
    }
}

/// Counts what each part uses, those inside it included, and notes the innermost of each step in `of`.
fn count(steps: &[Step], blocks: &[Block], parts: &mut [Part], of: &mut [u16]) {
    let (mut inner, mut next) = (0, 1);
    for block in blocks {
        while parts[inner].end <= block.start {
            inner = parts[inner].parent;
        }
        while parts
            .get(next)
            .is_some_and(|part| part.start == block.start)
        {
            inner = next;
            next += 1;
        }
        let part = &mut parts[inner];
        for at in block.start..block.end {
            let step = &steps[at];
            of[at] = inner as u16;
            for mask in [step.uses, step.defs] {
                let mut both = u64::from(mask.x) | u64::from(mask.v) << 32;
                while both != 0 {
                    part.uses[both.trailing_zeros() as usize] += block.often;
                    both &= both - 1;
                }
            }
            part.defs.x |= step.defs.x;
            part.defs.v |= step.defs.v;
        }
        let last = &steps[block.end - 1];
        if calls(last) {
            // It is left and entered again.
            part.plan += 2 * block.often;
        }
    }
    for at in (1..parts.len()).rev() {
        let (before, rest) = parts.split_at_mut(at);
        let (part, around) = (&rest[0], &mut before[rest[0].parent]);
        for (all, uses) in around.uses.iter_mut().zip(part.uses) {
            *all += uses;
        }
        around.defs.x |= part.defs.x;
        around.defs.v |= part.defs.v;
        around.plan += part.plan;
    }
}

/// The number of the map for a part, from the one around it.
fn own(part: &Part, around: u16, kept: &mut Vec<Kept>) -> u16 {
    let mut own = kept[usize::from(around)].clone();
    let plan = &kept[usize::from(PLAN)].map;
    let (x, v) = part.uses.split_at(32);
    let general = Class {
        homes: &mut own.map.x,
        moved: &mut own.moved.x,
        stale: &mut own.stale.x,
        plan: &plan.x,
        uses: x,
        defs: part.defs.x,
    };
    let costs = (part.ways, part.plan);
    let general = general.exchange(costs);
    let vector = Class {
        homes: &mut own.map.v,
        moved: &mut own.moved.v,
        stale: &mut own.stale.v,
        plan: &plan.v,
        uses: v,
        defs: part.defs.v,
    };
    if !vector.exchange(costs) && !general {
        return around;
    }
    own.id = MapId(kept.len() as u16);
    kept.push(own);
    kept.len() as u16 - 1
}

/// The general registers, or the vector ones, of one map and part.
struct Class<'a> {
    homes: &'a mut [Home; 32],
    moved: &'a mut u32,
    stale: &'a mut u32,
    plan: &'a [Home; 32],
    uses: &'a [u32],
    defs: u32,
}

impl Class<'_> {
    /// Gives host registers to those that gain most. False: to none.
    fn exchange(self, (ways, to_plan): (u32, u32)) -> bool {
        let mut any = false;
        loop {
            let held = |&at: &usize| self.homes[at] != Home::Slot;
            let uses = |&at: &usize| self.uses[at];
            let new = (0..32).filter(|at| !held(at)).max_by_key(uses);
            let old = (0..32).filter(held).min_by_key(uses);
            let (Some(new), Some(old)) = (new, old) else {
                return any;
            };
            let written = self.defs >> new & 1;
            // One is stored and the other loaded, and the same on the way back.
            let moves = 3 + written;
            // One that is not where the plan has it is moved on the way there already.
            let moved = *self.moved >> old & 1 != 0;
            let ways = ways.saturating_add(if moved { 0 } else { to_plan });
            if self.uses[new] <= self.uses[old].saturating_add(ways.saturating_mul(moves) / 2) {
                return any;
            }
            self.homes[new] = core::mem::replace(&mut self.homes[old], Home::Slot);
            for at in [new, old] {
                *self.moved &= !(1 << at);
                *self.moved |= u32::from(self.homes[at] != self.plan[at]) << at;
            }
            *self.stale = *self.stale & !(1 << new | 1 << old) | written << new;
            any = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use state::{Features, Plan};
    use unit::Ctx;

    use super::*;
    use crate::region::region;

    const RET: u32 = 0xd65f_03c0;
    /// `add x4, x5, x6`: none of them is in a host register by the plan.
    const ADD: u32 = 0x8b06_00a4;
    /// `cbnz x4, .` and `b .`, by so many words.
    const fn cbnz(words: i32) -> u32 {
        0xb500_0004 | (words as u32 & 0x7_ffff) << 5
    }
    const fn b(words: i32) -> u32 {
        0x1400_0000 | words as u32 & 0x03ff_ffff
    }

    fn reach(code: &[u32]) -> Region {
        region(code, 0, 100, Ctx(0), &mut |_, _| false)
    }

    /// The blocks and the parts.
    fn parted(code: &[u32]) -> (Blocks, Vec<Part>) {
        let region = reach(code);
        let (mut blocks, first) = blocks(&region, 0);
        let (order, back) = order(&blocks, first);
        let mut parts = parts(&blocks.all, &back, region.steps.len());
        frequencies(&mut blocks, &order, first, &mut parts);
        (blocks, parts)
    }

    fn found(code: &[u32]) -> Vec<(usize, usize, usize)> {
        let (_, parts) = parted(code);
        parts.iter().map(|p| (p.start, p.end, p.parent)).collect()
    }

    fn often(code: &[u32]) -> Vec<(usize, u32)> {
        let (blocks, _) = parted(code);
        blocks.all.iter().map(|b| (b.start, b.often)).collect()
    }

    #[test]
    fn a_loop_keeps_what_it_uses_in_host_registers() {
        let code = [ADD, ADD, ADD, ADD, cbnz(-3), RET];
        let plan = Plan::new(Features::default()).map;
        let maps = choose(&reach(&code), 0, &plan);
        let own = &maps.kept[usize::from(maps.of[1])];
        for used in [4, 5, 6] {
            assert_ne!(own.map.x[used], Home::Slot, "x{used}");
        }
        assert_eq!(own.stale.x >> 4 & 0b111, 0b001, "x4 alone is written");
    }

    #[test]
    fn a_block_behind_the_end_that_branches_back_is_no_loop() {
        // CBNZ to the last ADD, which goes back to behind the CBNZ.
        assert_eq!(
            found(&[ADD, cbnz(4), ADD, ADD, RET, ADD, b(-4)]),
            [(0, 7, 0)]
        );
    }

    #[test]
    fn a_loop_in_a_loop_is_a_part_of_its_own() {
        let code = [ADD, ADD, ADD, cbnz(-1), cbnz(-3), RET];
        assert_eq!(found(&code), [(0, 6, 0), (1, 5, 0), (2, 4, 1)]);
        let runs = [(0, 1), (1, 8), (2, 64), (4, 8), (5, 1)];
        assert_eq!(often(&code), runs.map(|(at, runs)| (at, runs * ONCE)));
        let (_, parts) = parted(&code);
        // Into it and out of it.
        let ways: Vec<_> = parts
            .iter()
            .map(|p| (p.ways / ONCE, p.plan / ONCE))
            .collect();
        assert_eq!(ways, [(0, 2), (2, 0), (16, 0)]);
    }

    #[test]
    fn what_ends_in_a_panic_hardly_ever_runs() {
        const BRK: u32 = 0xd420_0020;
        let code = [cbnz(3), ADD, RET, ADD, BRK];
        assert_eq!(often(&code), [(0, ONCE), (1, ONCE), (3, 1)]);
        assert_eq!(often(&[cbnz(3), ADD, RET, ADD, RET])[2], (3, ONCE / 2));
    }
}
