//! Which host registers hold which ARM registers in each part of a unit.
//!
//! The plan has places for some general registers, and for vector ones, which hold wherever units meet, and
//! leaves [`OWN`] to each unit. A part of a unit may also use the homes of the plan for registers that
//! it needs more. A part is the whole region, or a loop in it: all from the target of a branch backwards to
//! that branch, if the one leads to the other. If a loop is more than that, or not a loop at all, that costs
//! time and nothing else.
//!
//! A register that the plan has elsewhere or nowhere is loaded where it is read first, and not before: at the
//! **borders**, which are calls, returns and whatever else leaves the unit, everything is as the plan has it.
//! It goes back to the vCPU there if it may have changed. Where ways meet, all of them bring those registers
//! that are read before they are written or a border comes, if one of the ways has them. One that is written
//! first stays in hand if the way that is taken most has it, as it needn't be stored then.
//!
//! A part starts from the homes around it. It then takes in the register that gains most, in place of the one
//! it uses least or in a home that is free, as long as that saves more than the moves cost. Each use and each
//! move counts as often as it is likely to happen: a loop goes round [`TURNS`] times, and a branch goes
//! either way as often.

use alloc::vec::Vec;
use core::cmp::Reverse;
use core::ops::Range;

use a64::{ExcOp, Inst, Mask};
use state::host::OWN;
use unit::{Home, MapId, RegisterMap};

use crate::region::{Kind, Region, Step};

/// How often a loop is taken to go round. In programs that call much, a branch back is taken every other time.
const TURNS: u32 = 2;
/// What stands for once.
const ONCE: u32 = 1 << 9;
/// The most often anything is taken to happen. The uses in the largest region then add up in 32 bits.
const MOST: u32 = ONCE << 9;
/// A region with fewer instructions, and without a loop, is left in the plan.
const SMALL: usize = 6;

/// A set of registers: X0 to X30 and SP in the lower half, and V0 to V31 in the upper one.
pub(crate) type Set = u64;
/// All vector registers.
const VECTORS: Set = !0 << 32;

const fn set(mask: Mask) -> Set {
    mask.x as Set | (mask.v as Set) << 32
}

/// The members of a set.
pub(crate) fn members(mut set: Set) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let first = set.trailing_zeros() as usize;
        set &= set.checked_sub(1)?;
        Some(first)
    })
}

/// The homes that a part gives to registers, which have them while a [`Held`] says so.
#[derive(Clone, Debug)]
struct Homes {
    /// The host register of each, or [`NONE`]. One without a home here has that of the plan, as it may still
    /// be there.
    of: [u8; 64],
    /// Those with a home that the plan has elsewhere or nowhere.
    own: Set,
    /// Those that are where the plan has them.
    plan: Set,
}

/// In [`Homes::of`]: no host register.
const NONE: u8 = u8::MAX;

impl Homes {
    fn host(&self, register: usize) -> Option<u8> {
        Some(self.of[register]).filter(|&host| host != NONE)
    }
}

/// Where the registers are at some point: those in neither set are in the vCPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    /// The number of the homes that `own` speaks of.
    part: u16,
    /// Those that are where the plan has them.
    pub(crate) plan: Set,
    /// Those that are where the part has them, and the plan doesn't.
    pub(crate) own: Set,
    /// Of `own`, those that may have changed since they came from the vCPU. Of `plan`, all may.
    pub(crate) changed: Set,
}

impl Held {
    /// Those whose place in the vCPU may have an old value.
    const fn stale(&self) -> Set {
        self.plan | self.own & self.changed
    }

    /// These have new values.
    pub(crate) const fn wrote(&mut self, registers: Mask) {
        self.changed |= set(registers) & self.own;
    }
}

/// What [`Maps::way`] finds between two places.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Way {
    /// Those to be stored, from where they are at the start.
    pub(crate) stores: Set,
    /// Those to be loaded then, to where they are at the end.
    pub(crate) loads: Set,
    /// Where the registers are in between.
    pub(crate) between: Held,
}

impl Way {
    /// Whether there is nothing to do.
    pub(crate) const fn is_none(&self) -> bool {
        self.stores | self.loads == 0
    }
}

/// The maps of a region.
#[derive(Debug)]
pub(crate) struct Maps {
    /// The first is the plan's.
    homes: Vec<Homes>,
    /// For each step, the number of its part's homes.
    part: Vec<u16>,
    /// For the steps where ways meet or another part begins, the number of the state that all ways there
    /// bring, and [`FREE`] for the others.
    fixed: Vec<u16>,
    states: Vec<Held>,
    /// The maps that rows name.
    named: Vec<RegisterMap>,
    /// Some of them, each at a place that [`Held`] says. One that has lost its place gets another number.
    ids: [(Held, MapId); IDS],
}

/// The number of the plan's homes, and of its state.
const PLAN: u16 = 0;
/// How many maps are found again.
const IDS: usize = 32;
/// In [`Maps::fixed`]: the only way there is from the step before, which leaves the registers anywhere.
const FREE: u16 = u16::MAX;

impl Maps {
    fn new(plan: &RegisterMap, steps: &[Step]) -> Maps {
        let mut of = [NONE; 64];
        let mut all = 0;
        for (at, home) in plan.x.iter().chain(&plan.v).enumerate() {
            if let Home::Reg(host) = home {
                of[at] = *host;
                all |= 1 << at;
            }
        }
        let held = Held {
            part: PLAN,
            plan: all,
            own: 0,
            changed: 0,
        };
        let fixed = |step: &Step| if step.leader { PLAN } else { FREE };
        Maps {
            homes: Vec::from([Homes {
                of,
                own: 0,
                plan: all,
            }]),
            part: alloc::vec![PLAN; steps.len()],
            fixed: steps.iter().map(fixed).collect(),
            states: Vec::from([held]),
            named: Vec::new(),
            ids: [(held, MapId::PLAN); IDS],
        }
    }

    /// Every register where the plan has it.
    pub(crate) fn plan(&self) -> Held {
        self.states[usize::from(PLAN)]
    }

    /// Where the registers are at a step to which several ways lead, or a new part begins. `None`: where the
    /// step before it leaves them.
    pub(crate) fn fixed(&self, step: usize) -> Option<Held> {
        self.states.get(usize::from(self.fixed[step])).copied()
    }

    /// Whether the steps are in the same part.
    pub(crate) fn same_part(&self, a: usize, b: usize) -> bool {
        self.part[a] == self.part[b]
    }

    /// The host register that has a register, if one has.
    pub(crate) fn host(&self, held: &Held, register: usize) -> Option<u8> {
        if (held.own | held.plan) >> register & 1 == 0 {
            return None;
        }
        self.homes[usize::from(held.part)].host(register)
    }

    /// Those registers of the plan whose homes the part gives to `registers`.
    fn in_the_way(&self, part: u16, registers: Set) -> Set {
        let homes = &self.homes[usize::from(part)];
        let taken = |of: Set| {
            let hosts = members(registers & of).filter_map(|at| homes.host(at));
            hosts.fold(0u32, |all, host| all | 1 << host)
        };
        let [plan, taken_x, taken_v] = [
            u64::from(taken(!0) != 0),
            u64::from(taken(!VECTORS)),
            u64::from(taken(VECTORS)),
        ];
        if plan == 0 {
            return 0;
        }
        let all = &self.homes[usize::from(PLAN)];
        let is_taken = |&at: &usize| {
            let taken = if at < 32 { taken_x } else { taken_v };
            all.host(at).is_some_and(|host| taken >> host & 1 != 0)
        };
        let out = members(all.plan & !homes.plan).filter(is_taken);
        out.fold(0, |all, at| all | 1 << at)
    }

    /// Where the registers are to be before a step that reads `uses` and writes `defs`, if they are `now`
    /// where the step before it has left them: what it reads is at home, and the homes of what it only writes
    /// are free. The second is what may come home by being written.
    pub(crate) fn before(&self, now: &Held, step: usize, uses: Mask, defs: Mask) -> (Held, Set) {
        let part = self.part[step];
        let homes = &self.homes[usize::from(part)];
        let out = (set(uses) | set(defs)) & homes.own & !now.own;
        if out == 0 {
            return (*now, 0);
        }
        // Vector registers don't come home by being written.
        let come = out & (set(uses) | VECTORS);
        let gains = out & !come;
        debug_assert!(now.own == 0 || now.part == part, "from another part");
        let out = self.in_the_way(part, come | gains);
        let to = Held {
            part,
            plan: now.plan & !out,
            own: now.own | come,
            changed: now.changed & now.own,
        };
        (to, gains)
    }

    /// Those of `registers` that a step's part has a home for which nothing is in.
    pub(crate) fn free_homes(&self, now: &Held, step: usize, registers: Mask) -> Set {
        let part = self.part[step];
        let own = set(registers) & !VECTORS & self.homes[usize::from(part)].own & !now.own;
        let taken = |&at: &usize| self.in_the_way(part, 1 << at) & now.plan == 0;
        members(own).filter(taken).fold(0, |all, at| all | 1 << at)
    }

    /// The home that a step's part has for a register.
    pub(crate) fn own_host(&self, step: usize, register: usize) -> Option<u8> {
        self.homes[usize::from(self.part[step])].host(register)
    }

    /// `register` came to its home in the step's part by being written.
    pub(crate) fn came_home(&self, held: &mut Held, step: usize, register: usize) {
        held.part = self.part[step];
        held.own |= 1 << register;
        held.changed |= 1 << register;
    }

    /// What is to be done between two places.
    pub(crate) fn way(&self, from: &Held, to: &Held) -> Way {
        let mut same = from.plan & to.plan;
        let both = from.own & to.own;
        if from.part == to.part {
            same |= both;
        } else {
            let [a, b] = [from, to].map(|held| &self.homes[usize::from(held.part)]);
            let stay = members(both).filter(|&at| a.of[at] == b.of[at]);
            same |= stay.fold(0, |all, at| all | 1 << at);
        }
        let stores = from.stale() & !(same & to.stale());
        Way {
            stores,
            loads: (to.plan | to.own) & !same,
            between: Held {
                plan: from.plan & same,
                own: from.own & same,
                ..*from
            },
        }
    }

    /// The number by which a row says where the registers are.
    pub(crate) fn id(&mut self, held: &Held) -> MapId {
        let of = |held: &Held| (held.plan, held.own, held.part);
        // Most differ from others in one register of the unit's own, or in one of the plan's.
        let hash = (held.own ^ held.plan.rotate_left(17)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let place = (hash >> 40) as usize % IDS;
        let (known, id) = self.ids[place];
        if of(&known) == of(held) {
            return id;
        }
        let id = if held.own == 0 && held.plan == self.plan().plan {
            MapId::PLAN
        } else {
            self.name(self.map(held))
        };
        self.ids[place] = (*held, id);
        id
    }

    /// The same as rows have it.
    pub(crate) fn map(&self, held: &Held) -> RegisterMap {
        let homes = &self.homes[usize::from(held.part)];
        let mut map = RegisterMap {
            x: [Home::Slot; 32],
            v: [Home::Slot; 32],
        };
        for at in members(held.own | held.plan) {
            let home = match at.checked_sub(32) {
                None => &mut map.x[at],
                Some(at) => &mut map.v[at],
            };
            *home = Home::Reg(homes.of[at]);
        }
        map
    }

    /// The number of a map that rows are to name.
    pub(crate) fn name(&mut self, map: RegisterMap) -> MapId {
        self.named.push(map);
        MapId(self.named.len() as u16)
    }

    /// All but the plan's, as a unit has them.
    pub(crate) fn finish(self, out: &mut Vec<RegisterMap>) {
        out.extend(self.named);
    }
}

/// The whole region, or a loop.
struct Part {
    start: usize,
    end: usize,
    /// The one around it, which comes before it.
    parent: usize,
    /// How often each register is read or written, in the order of [`Set`].
    uses: [u32; 64],
    /// How often it is loaded or stored, if it has a home in the part that the plan doesn't give it.
    moves: [u32; 64],
    /// How often control comes from the part around it or goes there.
    ways: u32,
    /// How often control comes from the plan or goes there, those inside it included.
    plan: u32,
    /// The number of its homes.
    homes: u16,
}

impl Part {
    fn new(start: usize, end: usize, parent: usize) -> Part {
        Part {
            start,
            end,
            parent,
            uses: [0; 64],
            moves: [0; 64],
            ways: 0,
            plan: 0,
            homes: PLAN,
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
    /// How often it leaves the region at its end.
    leaves: u32,
    /// Its innermost part.
    part: usize,
    /// Those written in it.
    defs: Set,
    /// Those read before they are written, up to the first border.
    reads: Set,
    /// Those read or written behind the last border, and of these the ones written.
    has: Set,
    writes: Set,
    /// If there is a border in it, those written before the first one.
    border: Option<Set>,
    /// Of what comes in: those that are read before they are written or a border comes, on one of the ways
    /// on from here, and those that are written before they are read.
    wanted: Set,
    replaced: Set,
    /// The block that most often leads here, and how often.
    main: u16,
    most: u32,
    /// Those that all ways here bring, and of these the ones that may have changed.
    comes: Set,
    changed: Set,
}

impl Block {
    /// Those in hand at its end.
    const fn has(&self) -> Set {
        self.has | if self.border.is_some() { 0 } else { self.comes }
    }

    /// Of these, the ones that may have changed.
    const fn changes(&self) -> Set {
        self.writes
            | if self.border.is_some() {
                0
            } else {
                self.changed
            }
    }
}

/// In [`Block::main`]: what comes from outside of the region.
const NOBODY: u16 = u16::MAX;

struct Blocks {
    /// By their addresses.
    all: Vec<Block>,
    ways: Vec<u16>,
    /// How often each way is taken.
    shares: Vec<u32>,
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
    let mut maps = Maps::new(plan, steps);
    let branches_back = |(at, step): (usize, &Step)| step.to().is_some_and(|to| to <= at);
    if steps.len() < SMALL && !steps.iter().enumerate().any(branches_back) {
        return maps;
    }
    let (mut blocks, first) = blocks(region, entry);
    let (order, back) = order(&blocks, first);
    let mut parts = parts(&blocks.all, &back, steps.len());
    frequencies(&mut blocks, &order, first, &mut parts);
    scan(&mut blocks, &mut parts, steps);
    flow(&mut blocks, &order, &parts, &back);
    count(steps, &blocks, &mut parts, &mut maps.part);
    for at in 0..parts.len() {
        let around = parts[parts[at].parent].homes;
        parts[at].homes = own(&parts[at], around, &mut maps.homes);
    }
    for part in &mut maps.part {
        *part = parts[usize::from(*part)].homes;
    }
    fix(&mut maps, steps, &blocks);
    maps
}

/// Whether the registers are where the plan has them when this has been done, or as it is.
pub(crate) fn is_border(step: &Step) -> bool {
    match step.kind {
        Kind::Call | Kind::Ret => true,
        Kind::JumpReg => step.switch.is_none(),
        _ => is_system(&step.inst),
    }
}

/// Whether a host may go on in another unit from here, without a look at this one's rows.
pub(crate) fn is_system(inst: &Inst) -> bool {
    matches!(inst, Inst::Exc { op: ExcOp::Svc, .. } | Inst::Eret { .. })
}

/// Goes through each block once, and counts what doesn't depend on the ways to it.
fn scan(blocks: &mut Blocks, parts: &mut [Part], steps: &[Step]) {
    for block in &mut blocks.all {
        let part = &mut parts[block.part];
        let often = block.often;
        let (mut has, mut changed) = (0, 0);
        for step in &steps[block.start..block.end] {
            let (uses, defs) = (set(step.uses), set(step.defs));
            for at in members(uses | defs) {
                part.uses[at] += often * ((uses >> at & 1) + (defs >> at & 1)) as u32;
            }
            let reads = (uses | defs & VECTORS) & !has;
            if block.border.is_some() {
                add(&mut part.moves, reads, often);
            } else {
                block.reads |= reads;
            }
            has |= uses | defs;
            changed |= defs;
            block.defs |= defs;
            if is_border(step) {
                add(&mut part.moves, changed, often);
                block.border = block.border.or(Some(changed));
                (has, changed) = (0, 0);
            }
        }
        (block.has, block.writes) = (has, changed);
    }
}

fn add(to: &mut [u32; 64], registers: Set, often: u32) {
    for at in members(registers) {
        to[at] += often;
    }
}

/// What the ways to a block bring.
#[derive(Clone, Copy, Default)]
struct Ways {
    /// What is in hand on the one that is taken most.
    main: Set,
    /// What is in hand on one of them, and of that what may have changed.
    some: Set,
    changed: Set,
    /// If a loop begins there, where it ends and what is written in it.
    end: usize,
    writes: Set,
}

/// Finds what is in hand where each block begins. `back` are the ways back, from one block to another. What
/// they lead through is gone through twice, and what isn't settled by then costs a move too many.
fn flow(blocks: &mut Blocks, order: &[usize], parts: &[Part], back: &[(usize, usize)]) {
    let mut into = alloc::vec![Ways::default(); blocks.all.len()];
    // From the first place in the order that a way leads back to, to the last that one comes from.
    let place = |block: usize| order.iter().position(|&at| at == block);
    let first = back.iter().filter_map(|&(_, to)| place(to)).min();
    let last = back.iter().filter_map(|&(from, _)| place(from)).max();
    let loops = first.zip(last).map(|(first, last)| first..last + 1);
    let mut backwards = |all: &[usize]| {
        for &at in all.iter().rev() {
            let (mut wanted, mut replaced) = (0, 0);
            for &to in blocks.to(at) {
                wanted |= blocks.all[usize::from(to)].wanted;
                replaced |= blocks.all[usize::from(to)].replaced;
            }
            let block = &mut blocks.all[at];
            // Behind a border nothing is in hand, so nothing goes through.
            let (through, writes) = match block.border {
                Some(writes) => (0, writes),
                None => (!block.has, block.writes),
            };
            block.wanted = block.reads | wanted & through;
            block.replaced = writes & !block.reads | replaced & through;
        }
    };
    backwards(order);
    if let Some(loops) = loops.clone() {
        backwards(&order[loops]);
    }
    let mut next = parts.iter().skip(1).peekable();
    for (at, block) in blocks.all.iter().enumerate() {
        if let Some(part) = next.next_if(|part| part.start == block.start) {
            let inside = blocks.all[at..].iter().take_while(|b| b.start < part.end);
            into[at].end = part.end;
            into[at].writes = inside.fold(0, |all, block| all | block.defs);
        }
    }
    let mut forwards = |all: &[usize]| {
        for &at in all {
            let from = into[at];
            let block = &mut blocks.all[at];
            // One that is written next would be stored for nothing on the ways that have it, so it is worth a
            // load on those that don't.
            block.comes = from.some & block.wanted | from.main & block.replaced;
            block.changed = from.changed & block.comes;
            let (has, changed, start) = (block.has(), block.changes(), block.start);
            for &to in blocks.to(at) {
                let to = usize::from(to);
                let ways = &mut into[to];
                ways.some |= has;
                if usize::from(blocks.all[to].main) == at {
                    ways.main = has;
                }
                // What a loop doesn't write is stored on the way in, not at each border in it.
                let is_way_in = ways.end != 0 && !(blocks.all[to].start..ways.end).contains(&start);
                ways.changed |= if is_way_in {
                    changed & ways.writes
                } else {
                    changed
                };
            }
        }
    };
    forwards(order);
    if let Some(loops) = loops {
        forwards(&order[loops.start..]);
    }
}

/// Says for each step that needs it where the registers are.
fn fix(maps: &mut Maps, steps: &[Step], blocks: &Blocks) {
    if maps.homes.len() == 1 {
        return;
    }
    let mut before = PLAN;
    for block in &blocks.all {
        let part = maps.part[block.start];
        if steps[block.start].leader || part != before {
            let homes = &maps.homes[usize::from(part)];
            let own = block.comes & homes.own;
            let held = Held {
                part,
                plan: homes.plan,
                own,
                changed: block.changed & own,
            };
            // Looking for one that is the same would take longer than they save.
            maps.states.push(held);
            maps.fixed[block.start] = maps.states.len() as u16 - 1;
        }
        before = part;
    }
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
                leaves: 0,
                part: 0,
                defs: 0,
                reads: 0,
                has: 0,
                writes: 0,
                border: None,
                wanted: 0,
                replaced: 0,
                main: NOBODY,
                most: 0,
                comes: 0,
                changed: 0,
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
        shares: alloc::vec![0; all_ways.len()],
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
    let (mut part, mut next) = (0, 1);
    for block in &mut blocks.all {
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
        block.part = part;
    }
    for &at in order.iter().rev() {
        let Block { out, dies, .. } = blocks.all[at];
        let dies_on = |&to: &u16| blocks.all[usize::from(to)].dies;
        blocks.all[at].dies = dies || out == 0 && blocks.to(at).iter().all(dies_on);
    }
    let mut done = alloc::vec![false; blocks.all.len()];
    (blocks.all[first].often, blocks.all[first].most) = (ONCE, ONCE);
    parts[0].plan = ONCE;
    for &at in order {
        done[at] = true;
        let Block { start, out, .. } = blocks.all[at];
        let mut part = blocks.all[at].part;
        if part != 0 && parts[part].start == start {
            blocks.all[at].often *= TURNS;
        }
        let often = blocks.all[at].often.clamp(1, MOST);
        blocks.all[at].often = often;
        parts[part].plan += out * often;
        let to = blocks.to(at).iter().map(|&to| usize::from(to));
        let lives = to.filter(|&to| !blocks.all[to].dies).count() as u32;
        let ways = (out + lives).max(1);
        blocks.all[at].leaves = out * (often / ways);
        for way in 0..blocks.to(at).len() {
            let to = usize::from(blocks.to(at)[way]);
            // Each time round takes one of the ways, but a way out only the last.
            let mut share = if blocks.all[to].dies { 0 } else { often / ways };
            part = blocks.all[at].part;
            while !parts[part].has(blocks.all[to].start) {
                share = (often / TURNS).min(share);
                parts[part].ways += share;
                part = parts[part].parent;
            }
            let number = blocks.all[at].to.start as usize + way;
            blocks.shares[number] = share;
            // Of two that are as good, the way back in a loop, which comes later.
            if share >= blocks.all[to].most {
                (blocks.all[to].main, blocks.all[to].most) = (at as u16, share);
            }
            let mut into = blocks.all[to].part;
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

/// Counts what depends on the ways to each block, adds to each part what the ones inside it have, and notes
/// the innermost of each step in `of`.
fn count(steps: &[Step], blocks: &Blocks, parts: &mut [Part], of: &mut [u16]) {
    for block in &blocks.all {
        let part = &mut parts[block.part];
        of[block.start..block.end].fill(block.part as u16);
        add(&mut part.moves, block.reads & !block.comes, block.often);
        if let Some(writes) = block.border {
            add(&mut part.moves, block.changed & !writes, block.often);
        }
        let (has, changed) = (block.has(), block.changes());
        add(&mut part.moves, changed, block.leaves);
        for way in block.to.clone() {
            let to = &blocks.all[usize::from(blocks.ways[way as usize])];
            let moves = to.comes & !has | changed & !to.changed;
            add(&mut part.moves, moves, blocks.shares[way as usize]);
        }
        if calls(&steps[block.end - 1]) {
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
        for (all, moves) in around.moves.iter_mut().zip(part.moves) {
            *all += moves;
        }
        around.plan += part.plan;
    }
}

/// The number of the homes for a part, from those around it.
fn own(part: &Part, around: u16, homes: &mut Vec<Homes>) -> u16 {
    let mut own = homes[usize::from(around)].clone();
    let plan = &homes[usize::from(PLAN)];
    let mut any = false;
    for class in [!VECTORS, VECTORS] {
        any |= exchange(part, &mut own, plan, class);
    }
    if !any {
        return around;
    }
    homes.push(own);
    homes.len() as u16 - 1
}

/// Gives host registers to those of a class that gain most. False: to none.
fn exchange(part: &Part, own: &mut Homes, plan: &Homes, class: Set) -> bool {
    let gain = |at: usize| part.uses[at].saturating_sub(part.moves[at]);
    // What one that has a home loses without it: its uses, and the moves out and in at each border, or at
    // the ways in and out of the part.
    let loss = |at: usize, in_plan: bool| {
        if in_plan {
            part.uses[at]
                .saturating_add(part.ways)
                .saturating_add(part.plan)
        } else {
            gain(at).saturating_add(part.ways)
        }
    };
    let held = |own: &Homes| (own.own | own.plan) & class;
    let mut new: Vec<(u32, usize)> = members(!held(own) & class)
        .map(|at| match plan.host(at) {
            Some(_) => (part.uses[at], at),
            None => (gain(at), at),
        })
        .filter(|&(gain, _)| gain != 0)
        .collect();
    if new.is_empty() {
        return false;
    }
    new.sort_unstable_by_key(|&(gain, at)| (Reverse(gain), at));
    // By host registers, who is in them and what that one loses.
    let mut hosts = [None; 32];
    for at in members(held(own)) {
        if let Some(host) = own.host(at) {
            hosts[usize::from(host)] = Some((loss(at, own.plan >> at & 1 != 0), at));
        }
    }
    let free = |hosts: &[Option<(u32, usize)>; 32]| {
        let mut free = OWN.into_iter().filter(|_| class != VECTORS);
        free.find(|&host| hosts[usize::from(host)].is_none())
    };
    let mut any = false;
    let mut full = false;
    for (gains, new) in new {
        // One that the plan has at home goes there or nowhere.
        let only = plan.host(new);
        let host = match only {
            Some(host) => host,
            None if full => continue,
            None => {
                let least = || {
                    let all = (0..).zip(&hosts);
                    let taken = all.filter_map(|(host, has)| Some((has.as_ref()?.0, host)));
                    taken.min().map(|(_, host)| host)
                };
                let Some(host) = free(&hosts).or_else(least) else {
                    break;
                };
                host
            }
        };
        if let Some((loss, old)) = hosts[usize::from(host)] {
            if gains <= loss {
                // Those that come later gain less.
                full |= only.is_none();
                continue;
            }
            own.of[old] = plan.of[old];
            own.own &= !(1 << old);
            own.plan &= !(1 << old);
        }
        own.of[new] = host;
        if only.is_some() {
            own.plan |= 1 << new;
        } else {
            own.own |= 1 << new;
        }
        hosts[usize::from(host)] = Some((loss(new, only.is_some()), new));
        any = true;
    }
    any
}

#[cfg(test)]
mod tests {
    use runtime::NoPeek;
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
        region(code, 0, 100, Ctx(0), &unit::Words::NONE, &mut NoPeek)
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
        let there = maps.fixed(1).unwrap();
        for used in [4, 5, 6] {
            assert!(maps.host(&there, used).is_some(), "x{used}");
        }
        assert_eq!(
            there.changed,
            1 << 4,
            "x4 alone is written, and is not stored each time round"
        );
    }

    #[test]
    fn what_a_loop_with_a_call_only_reads_is_stored_before_it() {
        /// `mov x5, x0`, `bl` far away, and `add x4, x4, x5`.
        const CODE: [u32; 7] = [
            0xaa00_03e5,
            0x8b05_0084,
            0x9400_1000,
            0x8b05_0084,
            cbnz(-3),
            ADD,
            RET,
        ];
        let plan = Plan::new(Features::default()).map;
        let maps = choose(&reach(&CODE), 0, &plan);
        let there = maps.fixed(1).unwrap();
        assert_eq!(there.own >> 4 & 0b11, 0b11, "both are in hand");
        assert_eq!(there.changed >> 4 & 0b11, 0b01);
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
        let runs = [(0, 1), (1, TURNS), (2, TURNS * TURNS), (4, TURNS), (5, 1)];
        assert_eq!(often(&code), runs.map(|(at, runs)| (at, runs * ONCE)));
        let (_, parts) = parted(&code);
        // Into it and out of it.
        let ways: Vec<_> = parts
            .iter()
            .map(|p| (p.ways / ONCE, p.plan / ONCE))
            .collect();
        assert_eq!(ways, [(0, 2), (2, 0), (2 * TURNS, 0)]);
    }

    #[test]
    fn what_ends_in_a_panic_hardly_ever_runs() {
        const BRK: u32 = 0xd420_0020;
        let code = [cbnz(3), ADD, RET, ADD, BRK];
        assert_eq!(often(&code), [(0, ONCE), (1, ONCE), (3, 1)]);
        assert_eq!(often(&[cbnz(3), ADD, RET, ADD, RET])[2], (3, ONCE / 2));
    }
}
