//! Which register of the host has which value where, and the code.
//!
//! A value stays in a register until the register is needed for one that is used sooner. Nothing is written to the vCPU but
//! then and at a way out. What an ARM register has is known at each instruction of the host, and its row says so.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::mem::offset_of;

use a64::{Fill, UnaryOp};
use state::{Cpu, Plan};
use unit::{Ctx, Exit, FlagsAt, Home, Made, MapId, RegisterMap, Reloc, Row};

use super::quick;
use super::trace::{Compare, Do, Flags, How, Op, Place, Sum, Two, V, Values};
use crate::asm::{Alu, Asm, Cc, Count, Gpr, Mem, Near, RAX, Shift, Width, Xmm};
use crate::emit::{NEVER, saved};
use crate::vector::Zeros;

/// Places of 8 bytes in the vCPU: of X0 to X30 and SP, and its scratch words.
const PLACES: usize = 40;
/// The first that a region takes for itself: the word before it is for the code of single instructions.
const SPARE: usize = 33;
/// ARM registers, and the values that NZCV comes from.
const TOLD: usize = 32 + RegisterMap::OPERANDS;
/// What `constants` has for all ARM addresses.
const ADDRESSES: Sum = Sum::address(i64::MIN);
/// A time after everything.
pub(super) const END: u32 = u32::MAX;

fn mem(place: usize) -> Mem {
    Mem::state(match place {
        0..31 => offset_of!(Cpu, x) + 8 * place,
        31 => offset_of!(Cpu, sp),
        _ => offset_of!(Cpu, scratch) + 8 * (place - 32),
    })
}

/// How far the second is from the first, if both are of one value.
fn near(from: Sum, to: Sum) -> Option<i32> {
    let by = short(to.add.wrapping_sub(from.add))?;
    (from.of.is_some() && from.of == to.of).then_some(by)
}

fn short(add: i64) -> Option<i32> {
    i32::try_from(add).ok()
}

/// A value's number as an operand of 32 or 64 bits.
pub(super) fn immediate(sum: Sum, wide: bool) -> Option<i32> {
    if sum.of.is_some() || sum.pc {
        None
    } else if wide {
        short(sum.add)
    } else {
        Some(sum.add as i32)
    }
}

fn sized(wide: bool) -> Width {
    if wide { Width::B64 } else { Width::B32 }
}

/// Where everything is at a point of the code.
#[derive(Clone, Debug)]
pub(super) struct Where {
    pub(super) arm: [Sum; 32],
    pub(super) flags: Flags,
    /// What each place has, if that is known.
    pub(super) places: [Option<Sum>; PLACES],
    pub(super) held: [Option<V>; 16],
    /// What EFLAGS says, if that is known.
    compared: Option<Flags>,
    /// Its Z says whether this value is 0, by 64 bits or 32.
    zero: Option<(V, bool)>,
}

impl Where {
    /// EFLAGS says something else now.
    pub(super) fn lose_compared(&mut self) {
        (self.compared, self.zero) = (None, None);
    }
}

/// A way out of the main one.
#[derive(Debug)]
pub(super) struct Side {
    pub(super) jumps: Vec<Near>,
    pub(super) at: Box<Where>,
    /// As in a [`State`](super::trace::State).
    pub(super) word: u32,
    pub(super) target: i64,
    /// Which way it leaves, and by which operation of that.
    pub(super) from: (usize, usize),
}

/// How everything is at a loop's head.
pub(super) struct Head {
    pub(super) now: Box<Where>,
    pub(super) homes: Box<Homes>,
    pub(super) word: u32,
    /// Where its code is.
    pub(super) start: u32,
}

/// Where the ARM registers and NZCV are, for a row.
pub(super) type Homes = [At; TOLD];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum At {
    Reg(u8),
    Place,
    Made(Made),
}

impl At {
    /// By the plan.
    fn of(home: Home) -> At {
        match home {
            Home::Reg(host) => At::Reg(host),
            _ => At::Place,
        }
    }
}

pub(super) struct Code<'a> {
    pub(super) asm: Asm,
    pub(super) plan: &'a Plan,
    pub(super) place: quick::Place<'a>,
    /// What is known of the vector registers.
    pub(super) zeros: Zeros,
    values: &'a mut Values,
    pub(super) now: Where,
    /// For each value: when it is used, and its number if it is one that is kept in a register.
    uses: Vec<Vec<u32>>,
    /// The same for sums that code needs in a register, and the first of them for all that are ARM addresses, as one is made of
    /// another.
    constants: Vec<(Sum, Vec<u32>)>,
    /// When each ARM register gets something else.
    sets: [Vec<u32>; 32],
    /// The sums that values are. Such a one is made again rather than put away, by one instruction as a rule.
    numbers: Vec<Option<Sum>>,
    /// The register where it is wanted in the end.
    wishes: Vec<Option<Gpr>>,
    /// The number of the way whose code comes.
    pub(super) way: usize,
    /// The time.
    pub(super) at: u32,
    pub(super) word: u32,
    turn: u32,
    /// The instruction whose results are where rows can name them.
    readied: Option<u32>,
    /// Where the instruction's first store is over, if there is more of it.
    committed: Option<u32>,
    /// `rax` has something that is still to be used.
    pub(super) busy: bool,
    /// The registers that NZCV's operands are in while it is made of them: they stay.
    kept: [Option<Gpr>; RegisterMap::OPERANDS],
    /// The register that a result comes to.
    coming: Option<Gpr>,
    /// The registers, a bit for each, that somebody counts on while a value goes from another one: the flags may have to be saved for that,
    /// and their operands come to registers.
    staying: u16,
    /// What the instruction does once the operation is over: the registers of ARM's that get the result, if it does no more than that,
    /// and the values that NZCV comes from then.
    ends: Vec<usize>,
    compares: Vec<V>,
    /// Instructions of the host, and what stores to the vCPU cost more.
    pub(super) count: usize,
    pub(super) store_costs: usize,
    /// A value had to go for another one.
    pub(super) is_full: bool,
    /// The scratch words from `SPARE` on that are to have something else already.
    pub(super) promised: [bool; PLACES - SPARE],
    /// What the rows say while registers go where they are wanted, all at once.
    moving: Option<Homes>,
    last: Option<(u32, u32, Homes, FlagsAt)>,
    pub(super) rows: Vec<Row>,
    pub(super) maps: Vec<RegisterMap>,
    /// For each of the maps the row that it was made for.
    makers: Vec<usize>,
    pub(super) sides: Vec<Side>,
    pub(super) exits: Vec<Exit>,
    pub(super) relocs: Vec<Reloc>,
    /// At this word something is nowhere: the region is thrown away.
    pub(super) failed: Option<u32>,
}

impl<'a> Code<'a> {
    #[inline(never)]
    pub(super) fn new(
        asm: Asm,
        place: quick::Place<'a>,
        values: &'a mut Values,
        arm: &[Sum; 32],
    ) -> Box<Code<'a>> {
        let plan = place.plan;
        let mut now = Where {
            arm: *arm,
            flags: Flags::Saved,
            places: [None; PLACES],
            held: [None; 16],
            compared: None,
            zero: None,
        };
        for (register, sum) in arm.iter().enumerate() {
            match plan.map.x[register] {
                Home::Reg(host) => now.held[usize::from(host)] = sum.of,
                _ => now.places[register] = Some(*sum),
            }
        }
        Box::new(Code {
            asm,
            plan,
            place,
            zeros: Zeros::default(),
            values,
            now,
            uses: Vec::new(),
            sets: [const { Vec::new() }; 32],
            constants: Vec::from([(ADDRESSES, Vec::new())]),
            numbers: Vec::new(),
            wishes: Vec::new(),
            way: 0,
            at: 0,
            word: 0,
            turn: 0,
            readied: None,
            committed: None,
            busy: false,
            kept: [None; RegisterMap::OPERANDS],
            coming: None,
            staying: 0,
            ends: Vec::new(),
            compares: Vec::new(),
            count: 0,
            store_costs: 1,
            is_full: false,
            promised: [false; PLACES - SPARE],
            moving: None,
            last: None,
            rows: Vec::new(),
            maps: Vec::new(),
            makers: Vec::new(),
            sides: Vec::new(),
            exits: Vec::new(),
            relocs: Vec::new(),
            failed: None,
        })
    }

    pub(super) fn fail_if(&mut self, wrong: bool) {
        if wrong {
            self.failed.get_or_insert(self.word);
        }
    }

    // ------------------------------------------------------------------ what is needed of a value

    pub(super) fn used(&mut self, value: V, at: u32) {
        let index = value.0 as usize;
        if self.uses.len() <= index {
            self.uses.resize(self.values.count(), Vec::new());
        }
        self.uses[index].push(at);
    }

    pub(super) fn forget_uses(&mut self) {
        self.uses.iter_mut().for_each(Vec::clear);
        self.sets.iter_mut().for_each(Vec::clear);
        self.constants.iter_mut().for_each(|one| one.1.clear());
    }

    /// The times at which code uses a sum.
    fn times(&self, sum: Sum) -> &[u32] {
        let found = self.constants.iter().find(|known| known.0 == sum);
        found.map_or(&[], |found| &found.1)
    }

    /// How often this turn uses it from now on, up to a time.
    fn times_until(&self, sum: Sum, until: u32) -> usize {
        let times = self.times(sum).iter();
        let after = times.filter(|&&at| at > self.at && at <= until && at != END);
        after.count()
    }

    /// Notes that code uses a sum at a time.
    pub(super) fn used_number(&mut self, sum: Sum, at: u32) {
        if sum.pc {
            self.constants[0].1.push(at);
        }
        let found = self.constants.iter().position(|known| known.0 == sum);
        let index = found.unwrap_or(self.constants.len());
        if index == self.constants.len() {
            self.constants.push((sum, Vec::new()));
        }
        self.constants[index].1.push(at);
    }

    /// Notes the times at which operations use values, from `start` on, and gives the time behind them.
    pub(super) fn number(&mut self, ops: &[Op], start: u32) -> u32 {
        let mut at = start;
        for op in ops {
            (self.place.breathe)();
            at += 2;
            for value in operands(&op.what) {
                self.used(value, at);
            }
            for number in numbers(&op.what) {
                self.used_number(number, at);
            }
            if let Do::Set { register, .. } = op.what {
                self.sets[usize::from(register)].push(at);
            }
        }
        at + 2
    }

    /// The next time that the code uses it.
    fn later(&self, value: V) -> Option<u32> {
        let uses = match self.number_of(value) {
            // As long as it is the only one, every other is made of it.
            Some(number) if number.pc && !self.has_address(Some(value)) => self.times(ADDRESSES),
            // The next turn needs this one no more than any other.
            Some(number) if number.pc => {
                let times = self.times(number).iter().copied();
                return times.filter(|&at| at >= self.at && at != END).min();
            }
            Some(number) => self.times(number),
            None => self.uses.get(value.0 as usize)?,
        };
        uses.iter().copied().filter(|&at| at >= self.at).min()
    }

    /// Whether a register has an ARM address, not counting this value.
    fn has_address(&self, but: Option<V>) -> bool {
        self.now.held.iter().any(|&held| {
            let number = held.and_then(|value| self.number_of(value));
            held != but && number.is_some_and(|number| number.pc)
        })
    }

    fn told(&self, value: V) -> impl Iterator<Item = usize> + use<> {
        let arm = self.now.arm.map(|sum| sum.of == Some(value));
        (0..32).filter(move |&register| arm[register])
    }

    fn in_flags(&self, value: V) -> bool {
        self.now.flags.sums().any(|sum| sum.of == Some(value))
    }

    fn alive(&self, value: V) -> bool {
        self.later(value).is_some() || self.told(value).next().is_some() || self.in_flags(value)
    }

    pub(super) fn number_of(&self, value: V) -> Option<Sum> {
        self.numbers.get(value.0 as usize).copied().flatten()
    }

    pub(super) fn register_of(&self, value: V) -> Option<Gpr> {
        let host = self.now.held.iter().position(|held| *held == Some(value))?;
        Some(Gpr(host as u8))
    }

    fn free(&mut self) {
        for host in 0..16 {
            if let Some(value) = self.now.held[host]
                && self.number_of(value).is_none()
                && !self.alive(value)
            {
                self.now.held[host] = None;
            }
        }
    }

    // ------------------------------------------------------------------ rows

    fn home(&mut self, sum: Sum, place: Option<usize>) -> At {
        let there = place.and_then(|place| self.now.places[place]);
        if there == Some(sum) {
            return At::Place;
        }
        let Some(value) = sum.of else {
            return match (sum.pc, short(sum.add)) {
                (true, Some(add)) => At::Made(Made::Pc(add)),
                (false, _) => At::Made(Made::Value(sum.add)),
                (true, None) => {
                    self.fail_if(true);
                    At::Place
                }
            };
        };
        // Both fit in 32 bits, and what is between them has to.
        if let Some(Gpr(host)) = self.register_of(value) {
            return match sum.add as i32 {
                0 => At::Reg(host),
                add => At::Made(Made::Sum { reg: host, add }),
            };
        }
        if let Some(by) = there.and_then(|there| near(there, sum)) {
            return At::Made(Made::Added(by));
        }
        if place.is_none() {
            let mut registers = (0..).zip(&self.now.arm);
            let near = registers.find_map(|(arm, there)| Some((arm, near(*there, sum)?)));
            if let Some((arm, add)) = near {
                return At::Made(Made::Register { arm, add });
            }
        }
        for (word, there) in (0..).zip(&self.now.places[32..]) {
            if let Some(add) = there.and_then(|there| near(there, sum)) {
                return At::Made(Made::Kept { word, add });
            }
        }
        self.fail_if(true);
        At::Place
    }

    pub(super) fn homes(&mut self) -> Homes {
        let mut homes = [At::Place; TOLD];
        for register in 0..32 {
            homes[register] = self.home(self.now.arm[register], Some(register));
        }
        for (at, sum) in (32..).zip(self.now.flags.sums()) {
            homes[at] = self.home(sum, None);
        }
        if let Flags::Known(nzcv) = self.now.flags {
            homes[32] = At::Made(Made::Value(saved(nzcv).into()));
        }
        homes
    }

    /// Sees to it that the instruction of the host that comes now has a row that is true for it.
    #[inline(never)]
    fn row(&mut self) {
        /// A map that a row has already is looked for among so many of the last ones.
        const NEAR: usize = 64;
        let homes = match self.moving {
            Some(homes) => homes,
            None => self.homes(),
        };
        let host = self.asm.position();
        let flags = match self.now.flags {
            Flags::Saved => FlagsAt::Saved,
            Flags::Of(compare) => FlagsAt::Of {
                how: compare.how.of_rows(),
                wide: compare.wide,
            },
            Flags::Chain(chain) => chain.at(),
            Flags::Known(_) => FlagsAt::Word,
        };
        let same = (self.word, self.turn, homes, flags);
        if self.last == Some(same)
            && let Some(row) = self.rows.last_mut()
        {
            if let Some(at) = self.committed
                && row.commit == NEVER
            {
                row.commit = (at - row.host).min(u32::from(NEVER) - 1) as u16;
            }
            return;
        }
        self.last = Some(same);
        if self.rows.pop_if(|row| row.host == host).is_some() {
            // Every map is one that a row names.
            if self.makers.last() == Some(&self.rows.len()) {
                self.maps.pop();
                self.makers.pop();
            }
        }
        let map = map_of(&homes, flags == FlagsAt::Saved, self.plan);
        let map = {
            let last = self.maps.len();
            let known = self.maps[last.saturating_sub(NEAR)..].iter().rev();
            let known = known.zip(1..).find(|(known, _)| **known == map);
            let index = known.map_or(last, |(_, back)| last - back);
            // There are no more numbers.
            self.fail_if(index >= usize::from(u16::MAX));
            if index == last && self.failed.is_none() {
                self.maps.push(map);
                self.makers.push(self.rows.len());
            }
            MapId((index as u16).wrapping_add(1))
        };
        self.rows.push(Row {
            host,
            word: self.word,
            len: 1,
            flags,
            map,
            commit: if self.committed.is_some() { 0 } else { NEVER },
            enter: false,
        });
    }

    /// The assembler, for one instruction of the host. All of them go through here.
    pub(super) fn one(&mut self) -> &mut Asm {
        self.row();
        self.count += 1;
        &mut self.asm
    }

    /// The instruction has stored, and there is more of it.
    fn commit(&mut self) {
        self.committed = Some(self.asm.position());
    }

    /// Starts a row, and gives where.
    pub(super) fn start_row(&mut self) -> u32 {
        self.last = None;
        self.row();
        self.asm.position()
    }

    /// What was made since the row that starts at `start` has changed the ARM CPU's state at a place.
    pub(super) fn commit_at(&mut self, start: u32, changed: u32) {
        self.committed = Some(changed);
        if let Some(row) = self.rows.last_mut() {
            row.commit = (changed - start).min(u32::from(NEVER) - 1) as u16;
        }
    }

    /// Bytes that do nothing, up to a multiple of 16.
    pub(super) fn align(&mut self) -> u32 {
        self.last = None;
        self.row();
        let here = self.asm.position() as usize;
        self.asm.pad(here.next_multiple_of(16) - here);
        self.asm.position()
    }

    fn turn(&mut self, word: u32, turn: u32) {
        (self.word, self.turn, self.committed) = (word, turn, None);
    }

    // ------------------------------------------------------------------ registers and places

    /// Makes room for `value`: in the register where it is wanted, in a free one, or in the one that is needed last. What is
    /// in `keep` stays.
    pub(super) fn take(&mut self, value: V, keep: &[Gpr]) -> Gpr {
        self.free();
        let (kept, coming, staying) = (self.kept, self.coming, self.staying);
        let may = |host: usize| {
            let register = Gpr(host as u8);
            !matches!(host, 0 | 4 | 5)
                && !keep.contains(&register)
                && !kept.contains(&Some(register))
                && coming != Some(register)
                && staying >> host & 1 == 0
        };
        let free = |held: &[Option<V>; 16], host: usize| may(host) && held[host].is_none();
        let wish = self.wishes.get(value.0 as usize).copied().flatten();
        let wish = wish.map(|Gpr(host)| usize::from(host));
        let found = wish
            .filter(|&host| free(&self.now.held, host))
            .or_else(|| (1..16).find(|&host| free(&self.now.held, host)));
        let host = found.unwrap_or_else(|| {
            let last = (1..16)
                .filter(|&host| may(host))
                .max_by_key(|&host| self.distance(host));
            self.is_full = true;
            let Some(host) = last else {
                // Nothing is put away for it: that would ask for a register again.
                self.fail_if(true);
                return 1;
            };
            // Putting something away may need `rax`.
            let keeps = Xmm(self.plan.vector_scratch()[1]);
            let busy = core::mem::take(&mut self.busy);
            if busy {
                self.one().low_from(keeps, RAX);
            }
            self.drop_beside(host, keep);
            if busy {
                self.one().low_half(RAX, keeps);
            }
            self.busy = busy;
            host
        });
        self.now.held[host] = Some(value);
        Gpr(host as u8)
    }

    pub(super) fn free_register(&mut self, keep: &[Gpr]) -> Option<Gpr> {
        self.free();
        let mut all = (1..16).filter(|host| !matches!(host, 4 | 5)).map(Gpr);
        all.find(|host| !keep.contains(host) && self.now.held[usize::from(host.0)].is_none())
    }

    /// How well a register can do without its value. A load costs next to nothing beside a store, as an atomic instruction
    /// waits for all stores in front of it.
    fn distance(&self, host: usize) -> (u32, u32, bool) {
        /// So many operations ahead, times two, are worth a load.
        const FAR: u32 = 24;
        let Some(value) = self.now.held[host] else {
            return (9, 0, false);
        };
        let number = self.number_of(value).is_some();
        let is_elsewhere = self.is_elsewhere(value);
        match self.later(value) {
            None if is_elsewhere => (8, 0, number),
            Some(at) if is_elsewhere && at - self.at > FAR => (7, at, number),
            None if self.in_flags(value) => (5, 0, false),
            None => (6, self.told_until(value), false),
            Some(at) => (1, at, is_elsewhere),
        }
    }

    /// When the last ARM register that has a value gets another.
    fn told_until(&self, value: V) -> u32 {
        let next = |register: usize| {
            let sets = self.sets[register].iter().copied();
            sets.filter(|&at| at >= self.at).min().unwrap_or(END)
        };
        self.told(value).map(next).max().unwrap_or(0)
    }

    /// The same, and what is in `keep` stays there.
    pub(super) fn drop_beside(&mut self, host: usize, keep: &[Gpr]) {
        let before = self.staying;
        self.staying |= keep.iter().fold(0, |all, host| all | 1 << host.0);
        self.drop(host);
        self.staying = before;
    }

    /// Takes a value out of its register, and puts it where it is still needed.
    pub(super) fn drop(&mut self, host: usize) {
        let Some(value) = self.now.held[host] else {
            return;
        };
        let from = Gpr(host as u8);
        if self.number_of(value).is_none() {
            let has = |there: &Option<Sum>| there.is_some_and(|sum| sum.of == Some(value));
            // One word is enough for all that only rows need.
            let told = self.told(value);
            let missing: Vec<usize> = told
                .filter(|&register| !self.is_by_places(self.now.arm[register], Some(register)))
                .collect();
            let of_flags = self.in_flags(value) && !self.now.places[32..].iter().any(has);
            let word = if of_flags || missing.len() > 1 {
                self.empty()
            } else {
                None
            };
            if let Some(place) = word {
                self.keep_in(place, from);
                self.now.places[place] = Some(Sum::of(value));
            } else {
                if of_flags {
                    // Making NZCV takes five instructions.
                    self.save_flags();
                }
                for register in missing {
                    self.vacate(register);
                    self.keep_in(register, from);
                    self.now.places[register] = Some(Sum::of(value));
                }
            }
            if self.later(value).is_some() && !self.now.places.iter().any(has) {
                let place = self.spare();
                self.keep_in(place, from);
                self.now.places[place] = Some(Sum::of(value));
            }
        }
        self.now.held[host] = None;
    }

    /// Stores to a place.
    fn keep_in(&mut self, place: usize, from: Gpr) {
        self.count += self.store_costs;
        self.one().store(Width::B64, mem(place), from);
    }

    /// A place = a value that is in `from`, and its number.
    fn put_from(&mut self, place: usize, from: Gpr, sum: Sum) {
        let from = if sum.add == 0 {
            from
        } else {
            self.one()
                .lea(Width::B64, RAX, Mem::at(from, sum.add as i32));
            RAX
        };
        self.keep_in(place, from);
        self.now.places[place] = Some(sum);
    }

    /// What is in no other place than this one, and still needed, goes elsewhere. The ARM register whose place it is gets
    /// what it has now, so that needs nothing. Uses `rax`.
    fn vacate(&mut self, place: usize) {
        let Some(sum) = self.now.places[place] else {
            return;
        };
        let Some(value) = sum.of else {
            return;
        };
        let there = |sum: &Option<Sum>| sum.is_some_and(|sum| sum.of == Some(value));
        let others = self.now.places.iter().enumerate();
        let elsewhere = others
            .filter(|&(other, sum)| other != place && there(sum))
            .count()
            > 0;
        let relied = if place < 32 {
            self.needed(value) && !elsewhere
        } else {
            self.relies(value)
        };
        if !relied || self.register_of(value).is_some() {
            return;
        }
        let spare = self.spare();
        self.one().mov(Width::B64, RAX, mem(place));
        self.keep_in(spare, RAX);
        self.now.places[spare] = Some(sum);
    }

    fn empty(&self) -> Option<usize> {
        let relied = |place: usize| {
            let value = self.now.places[place].and_then(|sum| sum.of);
            value.is_some_and(|value| self.register_of(value).is_none() && self.relies(value))
        };
        (SPARE..PLACES).find(|&place| !self.promised[place - SPARE] && !relied(place))
    }

    /// Takes what is needed out of these scratch words, a bit for each, to registers, and has nothing else come there. Gives what
    /// `promised` was before.
    pub(super) fn clear_words(&mut self, words: u8) -> [bool; PLACES - SPARE] {
        let before = self.promised;
        let all = (SPARE..PLACES).filter(|place| words >> (place - 32) & 1 != 0);
        for place in all.clone() {
            self.promised[place - SPARE] = true;
        }
        for place in all {
            let value = self.now.places[place].and_then(|there| there.of);
            if let Some(value) = value.filter(|&value| self.relies(value)) {
                // If no register is free, another value goes to its place.
                self.hold(value, &[]);
            }
            self.now.places[place] = None;
        }
        before
    }

    /// Whether something is said to be in one of these scratch words, a bit for each.
    pub(super) fn waits_in(&self, words: u8) -> bool {
        let mut all = (0..).zip(&self.now.places[32..]);
        all.any(|(word, there)| words >> word & 1 != 0 && there.is_some())
    }

    /// Whether code or a row may take a value from a scratch word.
    fn relies(&self, value: V) -> bool {
        self.needed(value)
            || self.told(value).any(|register| {
                let there = self.now.places[register];
                there.is_none_or(|there| near(there, self.now.arm[register]).is_none())
            })
    }

    /// Whether a row can say by the vCPU's places what a sum is: its own if it is an ARM register's, or a scratch word.
    fn is_by_places(&self, sum: Sum, place: Option<usize>) -> bool {
        let own = place.and_then(|place| self.now.places[place]);
        let words = self.now.places[32..].iter().copied().flatten();
        words.chain(own).any(|there| near(there, sum).is_some())
    }

    /// Whether code uses a value, or a row can say nothing else of NZCV.
    fn needed(&self, value: V) -> bool {
        self.later(value).is_some() || self.in_flags(value)
    }

    /// One of the vCPU's scratch words that nobody needs.
    fn spare(&mut self) -> usize {
        self.empty().unwrap_or_else(|| {
            self.fail_if(true);
            SPARE
        })
    }

    /// `to` = a value that is in no register, from the vCPU.
    fn fetch(&mut self, to: Gpr, sum: Sum) {
        let places = self.now.places;
        let exactly = places.iter().position(|there| *there == Some(sum));
        let Some(place) = exactly.or_else(|| {
            let same = |there: &Option<Sum>| there.is_some_and(|there| there.of == sum.of);
            places.iter().position(same)
        }) else {
            self.fail_if(true);
            return;
        };
        let by = sum
            .add
            .wrapping_sub(places[place].map_or(0, |there| there.add));
        self.one().mov(Width::B64, to, mem(place));
        if by != 0 {
            self.fail_if(short(by).is_none());
            self.one().lea(Width::B64, to, Mem::at(to, by as i32));
        }
    }

    /// Has a value in a register, never `rax`.
    pub(super) fn hold(&mut self, value: V, keep: &[Gpr]) -> Gpr {
        if let Some(host) = self.register_of(value) {
            return host;
        }
        let mut all = keep.to_vec();
        let number = self.number_of(value);
        all.extend(
            number
                .and_then(|number| number.of)
                .map(|of| self.hold(of, keep)),
        );
        let to = self.take(value, &all);
        // It isn't there yet, and the rows say so.
        self.now.held[usize::from(to.0)] = None;
        match number {
            Some(sum) => self.bring(to, sum, &all),
            None => self.fetch(to, Sum::of(value)),
        }
        self.now.held[usize::from(to.0)] = Some(value);
        to
    }

    /// `to` = a number, by one near it if a register has such a one and that is shorter. Leaves EFLAGS alone.
    fn make_number(&mut self, to: Gpr, number: Sum) {
        if !number.pc && (u32::try_from(number.add).is_ok() || short(number.add).is_some()) {
            self.one().mov_imm(to, number.add.cast_unsigned());
            return;
        }
        let near = (0..16).find_map(|host| {
            let other = self.number_of(self.now.held[host]?)?;
            if other.of.is_some() {
                return None;
            }
            let by = short(number.add.wrapping_sub(other.add))?;
            (other.pc == number.pc && Gpr(host as u8) != to).then_some((Gpr(host as u8), by))
        });
        if let Some((other, by)) = near {
            self.one().lea(Width::B64, to, Mem::at(other, by));
        } else if number.pc {
            let at = self.one().mov_imm64(to, 0);
            self.relocs.push(Reloc::GuestPc {
                at,
                add: number.add,
            });
        } else {
            self.one().mov_imm(to, number.add.cast_unsigned());
        }
    }

    /// The register that has this number.
    fn exactly(&self, number: Sum) -> Option<Gpr> {
        let index = self
            .numbers
            .iter()
            .position(|known| *known == Some(number))?;
        self.register_of(V(index as u32))
    }

    /// Whether a sum gets a register that is better used for it than for what it has: code needs it more than once until then.
    fn finds_register(&mut self, sum: Sum, keep: &[Gpr]) -> bool {
        // Whoever has these set counts on every register.
        if self.busy || self.coming.is_some() || self.kept != [None; RegisterMap::OPERANDS] {
            return false;
        }
        if self.times_until(sum, END) == 0 {
            return false;
        }
        if self.free_register(keep).is_some() {
            return true;
        }
        let mut best = None;
        for host in (1..16).filter(|host| !matches!(host, 4 | 5)) {
            let Some(value) = self.now.held[host] else {
                continue;
            };
            if keep.contains(&Gpr(host as u8)) || sum.of == Some(value) {
                continue;
            }
            let later = self.later(value);
            // It costs an instruction to put it away, and one to have it again.
            let costs = usize::from(!self.is_elsewhere(value)) + usize::from(later.is_some());
            if self.times_until(sum, later.unwrap_or(END)) >= costs.max(1) {
                best = best.max(Some((later.unwrap_or(END), host)));
            }
        }
        if let Some((_, host)) = best {
            self.drop_beside(host, keep);
        }
        best.is_some()
    }

    /// Whether a value may go from its register with nothing done for it.
    fn is_elsewhere(&self, value: V) -> bool {
        if self.number_of(value).is_some() {
            return true;
        }
        let has = |there: &Option<Sum>| there.is_some_and(|there| there.of == Some(value));
        let places = &self.now.places;
        let mut told = self.told(value);
        told.all(|register| self.is_by_places(self.now.arm[register], Some(register)))
            && (!self.in_flags(value) || places[32..].iter().any(has))
            && (self.later(value).is_none() || places.iter().any(has))
    }

    /// A sum that is kept in a register, as it may come up again.
    fn number_in(&mut self, number: Sum, keep: &[Gpr]) -> Gpr {
        let known = self.numbers.iter().position(|known| *known == Some(number));
        let value = match known {
            Some(index) => V(index as u32),
            None => {
                let value = self.values.new_one(false);
                self.numbers.resize(self.values.count(), None);
                self.numbers[value.0 as usize] = Some(number);
                value
            }
        };
        self.hold(value, keep)
    }

    /// A sum in a register: in `rax` if it is not one by itself.
    fn whole(&mut self, sum: Sum, keep: &[Gpr]) -> Gpr {
        match sum.of {
            Some(value) => {
                if sum.add == 0 {
                    return self.hold(value, keep);
                }
                if self.exactly(sum).is_some() || self.finds_register(sum, keep) {
                    return self.number_in(sum, keep);
                }
                let host = self.hold(value, keep);
                self.one()
                    .lea(Width::B64, RAX, Mem::at(host, sum.add as i32));
                self.busy = true;
                RAX
            }
            None if sum.pc => {
                if self.exactly(sum).is_some()
                    || !self.has_address(None)
                    || self.finds_register(sum, keep)
                {
                    return self.number_in(sum, keep);
                }
                self.make_number(RAX, sum);
                self.busy = true;
                RAX
            }
            None => {
                if u32::try_from(sum.add).is_err() && short(sum.add).is_none() {
                    return self.number_in(sum, keep);
                }
                self.one().mov_imm(RAX, sum.add.cast_unsigned());
                self.busy = true;
                RAX
            }
        }
    }

    /// The same, never in `rax`.
    pub(super) fn whole_kept(&mut self, sum: Sum, keep: &[Gpr]) -> Gpr {
        match sum.of {
            Some(value) if sum.add == 0 => self.hold(value, keep),
            _ => self.number_in(sum, keep),
        }
    }

    /// `to` = a sum. Leaves EFLAGS alone.
    fn bring(&mut self, to: Gpr, sum: Sum, keep: &[Gpr]) {
        match sum.of {
            None => self.make_number(to, sum),
            Some(value) => {
                let from = self.hold(value, keep);
                if sum.add != 0 {
                    self.one()
                        .lea(Width::B64, to, Mem::at(from, sum.add as i32));
                } else if from != to {
                    self.one().mov(Width::B64, to, from);
                }
            }
        }
    }

    fn place(&mut self, place: Place, keep: &[Gpr]) -> (Mem, [Gpr; 2]) {
        let (base, disp) = match place.base.of {
            Some(value) => (self.hold(value, keep), place.base.add as i32),
            None => (self.number_in(place.base, keep), 0),
        };
        match place.index {
            None => (Mem::at(base, disp), [base, base]),
            Some((index, scale)) => {
                let mut all = keep.to_vec();
                all.push(base);
                let index = self.hold(index, &all);
                (Mem::indexed(base, index, scale, disp), [base, index])
            }
        }
    }

    /// Whether nobody needs a value behind the operation, and no code comes before the registers of ARM's that have it get another.
    fn dies(&self, value: V, ends: &[usize]) -> bool {
        self.later(value).is_none()
            && self.number_of(value).is_none()
            && !self.in_flags(value)
            && self.told(value).all(|register| ends.contains(&register))
            && self
                .compares
                .iter()
                .all(|&value| self.register_of(value).is_some())
    }

    /// The register for what one instruction of the host makes of these: where it is wanted, or that of one which nobody needs
    /// any more. The rows still say what is there before.
    fn onto(&mut self, out: V, from: &[Sum]) -> Gpr {
        let wish = self.wishes.get(out.0 as usize).copied().flatten();
        let hosts = from.iter().filter_map(|sum| {
            let value = sum.of.filter(|&value| self.dies(value, &self.ends))?;
            self.register_of(value)
        });
        let hosts: Vec<Gpr> = hosts.collect();
        let is_free = |Gpr(host): Gpr| self.now.held[usize::from(host)].is_none();
        // One that nobody has any more once the instruction is over does as well.
        let ends = |&Gpr(host): &Gpr| {
            let value = self.now.held[usize::from(host)];
            value.is_some_and(|value| self.dies(value, &self.ends))
        };
        if let Some(host) = wish.filter(|host| is_free(*host) || ends(host)) {
            return host;
        }
        if let Some(&host) = hosts.first() {
            return host;
        }
        let over = (1..16).map(Gpr).find(ends);
        match over.filter(|_| self.free_register(&[]).is_none()) {
            Some(host) => host,
            None => self.fresh(out, &[]),
        }
    }

    /// The register for what an operation gives: that of an operand which nobody needs any more, if `from` has one.
    fn give(&mut self, out: V, from: Option<(V, Gpr)>, keep: &[Gpr], ends: &[usize]) -> Gpr {
        if let Some((value, host)) = from
            && self.dies(value, ends)
        {
            self.now.held[usize::from(host.0)] = Some(out);
            return host;
        }
        self.take(out, keep)
    }

    // ------------------------------------------------------------------ operations

    /// The code of a way's operations. `start` is what [`Code::number`] was given, and `last` what the changing values become at
    /// the way's end: one that the last branch compares may have that already.
    #[inline(never)]
    pub(super) fn emit(&mut self, ops: &[Op], start: u32, last: &mut [(V, Sum)]) {
        let mut at = start;
        self.readied = None;
        for (index, op) in ops.iter().enumerate() {
            (self.place.breathe)();
            at += 2;
            self.at = at;
            if index == 0 || op.turn != ops[index - 1].turn {
                self.turn(op.word, op.turn);
            }
            self.busy = false;
            self.free();
            if let (Do::If { flags, cc, then }, true) = (&op.what, index + 1 == ops.len())
                && then.turns.is_empty()
            {
                let flags = self.step(*flags, *cc, last);
                let cc = self.compare(flags, *cc);
                self.leave_if(cc, (then.word, then.target), index);
            } else {
                self.operation(op, index, &ops[index + 1..]);
            }
        }
        self.at = at + 2;
    }

    /// Adds to a changing value in its register what it changes by, if the way's last comparison is of that sum, or is what the
    /// subtraction does by itself. Gives the comparison with the new value.
    fn step(&mut self, flags: Flags, cc: Cc, last: &mut [(V, Sum)]) -> Flags {
        let Flags::Of(compare) = flags else {
            return flags;
        };
        let Compare { how, wide, a, b } = compare;
        let own = |sum: Sum| {
            let value = sum.of?;
            let mut all = last.iter().filter(|one| one.1.of == Some(value));
            let by = all.next()?.1.add;
            let is_one = by != 0
                && all.all(|one| one.1.add == by)
                && last.iter().any(|one| one.0 == value)
                && self.number_of(value).is_none();
            Some((value, by, self.register_of(value).filter(|_| is_one)?))
        };
        let equal = matches!(cc, Cc::E | Cc::Ne);
        let apart = Sum {
            add: b.add.wrapping_sub(a.add),
            ..b
        };
        let subtracts =
            |by: i64| how == How::Sub && wide && (a.add == 0 || equal) && apart == Sum::number(-by);
        let is_sum = |sum: Sum, by: i64| sum.add == by && self.exactly(sum).is_none();
        let found = [a, b].into_iter().find_map(|sum| {
            let (value, by, host) = own(sum)?;
            (is_sum(sum, by) || sum == a && subtracts(by)).then_some((value, by, host))
        });
        let Some((value, by, host)) = found.filter(|_| self.now.compared != Some(flags)) else {
            return flags;
        };
        let (Some(by), Some(less)) = (short(by), short(by.wrapping_neg())) else {
            return flags;
        };
        if a.of == Some(value) && subtracts(by.into()) {
            self.one().alu_imm(Width::B64, Alu::Sub, host, less);
            let a = Sum::of(value);
            self.now.lose_compared();
            self.now.compared = Some(Flags::Of(Compare {
                a,
                b: apart,
                ..compare
            }));
        } else {
            self.one().lea(Width::B64, host, Mem::at(host, by));
        }
        // From here on it is the new one and a number.
        let new = self.values.new_one(false);
        self.used(new, END);
        let mut fits = true;
        let mut to = |sum: Sum| {
            if sum.of != Some(value) {
                return sum;
            }
            let sum = Sum {
                of: Some(new),
                ..sum
            };
            let sum = sum.plus(less.into());
            fits &= sum.is_some();
            sum.unwrap_or(Sum::ZERO)
        };
        self.now.arm = self.now.arm.map(&mut to);
        self.now.places = self.now.places.map(|there| there.map(&mut to));
        self.now.flags = self.now.flags.with_sums(&mut to);
        self.now.compared = self.now.compared.map(|flags| flags.with_sums(&mut to));
        for one in last {
            one.1 = to(one.1);
        }
        let flags = flags.with_sums(&mut to);
        self.now.held[usize::from(host.0)] = Some(new);
        self.fail_if(!fits);
        flags
    }

    fn operation(&mut self, op: &Op, index: usize, rest: &[Op]) {
        self.ends.clear();
        self.compares.clear();
        if let [out] = super::results(&op.what)[..] {
            (self.ends, self.compares) = ends(rest, op.turn, out);
            for next in rest.iter().take_while(|next| next.turn == op.turn) {
                if let Do::Flags(_) = next.what {
                    let of = operands(&next.what);
                    self.compares
                        .extend(of.into_iter().filter(|&value| value != out));
                }
            }
        }
        match op.what {
            Do::Set { register, to } => {
                self.ready(op, rest);
                self.now.arm[usize::from(register)] = to;
            }
            Do::Flags(flags) => {
                self.ready(op, rest);
                self.now.flags = flags;
            }
            Do::Two {
                op: two,
                wide,
                a,
                b,
                out,
            } => {
                let ends = self.ends.clone();
                self.two(two, wide, a, b, out, &ends);
            }
            Do::Low { a, out } => {
                let from = self.whole(a, &[]);
                self.at += 1;
                let to = self.onto(out, &[a]);
                self.one().mov(Width::B32, to, from);
                self.there(out, to);
            }
            Do::Sign { from, wide, a, out } => {
                let host = self.whole(a, &[]);
                self.at += 1;
                let to = self.onto(out, &[a]);
                self.one().sign_extend(sized(wide), from, to, host);
                self.there(out, to);
            }
            Do::Unary {
                op: unary,
                wide,
                a,
                out,
            } => {
                if unary == UnaryOp::Clz {
                    let from = self.whole(a, &[]);
                    self.at += 1;
                    let to = self.onto(out, &[a]);
                    self.now.lose_compared();
                    self.one().count(sized(wide), Count::LeadingZeros, to, from);
                    self.there(out, to);
                } else {
                    let ends = self.ends.clone();
                    let to = self.begun(out, a, sized(wide), &[], &ends);
                    self.one().bswap(sized(wide), to);
                    self.there(out, to);
                }
            }
            Do::Load {
                at,
                width,
                fill,
                out,
            } => {
                let (from, _) = self.place(at, &[]);
                let index = at.index.map_or(Sum::ZERO, |(index, _)| Sum::of(index));
                self.at += 1;
                let to = self.onto(out, &[at.base, index]);
                match fill {
                    Fill::Zero => self.one().zero_extend(width, to, from),
                    Fill::Sign32 => self.one().sign_extend(Width::B32, width, to, from),
                    Fill::Sign64 => self.one().sign_extend(Width::B64, width, to, from),
                }
                self.there(out, to);
            }
            Do::LoadTwo { at, out } => {
                let (from, _) = self.place(at, &[]);
                self.at += 1;
                let both = self.vector();
                self.one().vector_load_all(both, from);
                let first = self.fresh(out[0], &[]);
                self.one().low_half(first, both);
                self.there(out[0], first);
                let second = self.fresh(out[1], &[first]);
                self.one().high_half(second, both);
                self.there(out[1], second);
            }
            Do::Store { at, width, value } => self.store(at, width, value, rest, op.turn),
            Do::StoreTwo { at, values } => {
                let (to, keep) = self.place(at, &[]);
                let both = self.vector();
                let low = self.whole(values[0], &keep);
                self.one().low_from(both, low);
                if values[1] != Sum::ZERO {
                    let high = self.whole(values[1], &keep);
                    self.one().insert_high(both, high);
                }
                self.one().vector_store_all(to, both);
                self.commit();
            }
            Do::FetchAdd {
                at,
                wide,
                value,
                out,
            } => {
                let (at, keep) = self.place(
                    Place {
                        base: at,
                        index: None,
                    },
                    &[],
                );
                let mut all = keep.to_vec();
                if let Some(value) = value.of {
                    all.push(self.hold(value, &all));
                }
                self.at += 1;
                let to = self.fresh(out, &all);
                self.bring(to, value, &all);
                self.now.lose_compared();
                self.one().lock_xadd(sized(wide), at, to);
                self.commit();
                self.there(out, to);
            }
            Do::Exchange {
                at,
                wide,
                old,
                new,
                out,
            } => {
                let place = Place {
                    base: at,
                    index: None,
                };
                let (at, keep) = self.place(place, &[]);
                let new = self.whole_kept(new, &keep);
                let keep = [keep[0], new];
                self.bring(RAX, old, &keep);
                self.now.lose_compared();
                self.one().lock_cmpxchg(sized(wide), at, new);
                self.commit();
                self.busy = true;
                self.at += 1;
                let to = self.fresh(out, &[]);
                self.one().mov(sized(wide), to, RAX);
                self.there(out, to);
            }
            Do::Select {
                cc,
                flags,
                wide,
                a,
                b,
                out,
            } => self.select(cc, flags, wide, [a, b], out),
            Do::Same { at, value } => {
                let place = Place {
                    base: at,
                    index: None,
                };
                let (at, keep) = self.place(place, &[]);
                self.now.lose_compared();
                if let Some(value) = immediate(value, true) {
                    self.one().alu_imm(Width::B64, Alu::Cmp, at, value);
                } else {
                    let value = self.whole(value, &keep);
                    self.one().alu_to(Width::B64, Alu::Cmp, at, value);
                }
                self.leave_if(Cc::Ne, (op.word, self.place.byte(op.word)), index);
            }
            Do::Aligned { at, bytes } => {
                let rest = i64::from(bytes) - 1;
                // A number that is a multiple itself changes nothing.
                let far = if at.add & rest == 0 { 0 } else { at.add };
                let at = self.whole(Sum { add: far, ..at }, &[]);
                self.now.lose_compared();
                self.one().test_imm(Width::B8, at, rest as i32);
                self.leave_if(Cc::Ne, (op.word, self.place.byte(op.word)), index);
            }
            Do::Plain(pointer) => {
                let from = self.whole(pointer, &[]);
                self.now.lose_compared();
                self.one().mov(Width::B64, RAX, from);
                if self.place.ctx.has(Ctx::EL1) {
                    // The kernel's own have all these bits set: from -1 and 0 to 0 and 1.
                    self.one().shift(Width::B64, Shift::Sar, RAX, 47);
                    self.one().alu_imm(Width::B32, Alu::Add, RAX, 1);
                    self.one().alu_imm(Width::B32, Alu::Cmp, RAX, 1);
                    self.leave_if(Cc::A, (op.word, self.place.byte(op.word)), index);
                } else {
                    self.one().shift(Width::B64, Shift::Shr, RAX, 47);
                    self.leave_if(Cc::Ne, (op.word, self.place.byte(op.word)), index);
                }
            }
            Do::If {
                flags,
                cc,
                ref then,
            } => {
                let cc = self.compare(flags, cc);
                self.leave_if(cc, (then.word, then.target), index);
            }
            Do::Tests {
                ref chain,
                cond,
                ref then,
            } => self.leave_on(chain, cond, (then.word, then.target), index),
            Do::Quick(ref quick) => self.quick(quick, op, rest, index),
            Do::Is { value, to, .. } => {
                let value = self.whole_kept(value, &[]);
                let to = self.whole(Sum::address(to), &[value]);
                self.now.lose_compared();
                self.one().alu(Width::B64, Alu::Cmp, value, to);
                self.leave_if(Cc::Ne, (op.word, self.place.byte(op.word)), index);
            }
        }
    }

    fn vector(&self) -> Xmm {
        Xmm(self.plan.vector_scratch()[0])
    }

    /// Room for a value that isn't there yet: the rows don't say that it is.
    pub(super) fn fresh(&mut self, out: V, keep: &[Gpr]) -> Gpr {
        let to = self.take(out, keep);
        self.now.held[usize::from(to.0)] = None;
        to
    }

    pub(super) fn there(&mut self, out: V, at: Gpr) {
        self.now.held[usize::from(at.0)] = Some(out);
    }

    /// All registers and flags of an instruction change at once, so no code comes between them. A row can say of a register
    /// only what is in its own place or in one of the host's, and of the flags only the latter: so that is seen to before the
    /// first of them.
    fn ready(&mut self, op: &Op, rest: &[Op]) {
        if self.readied == Some(op.turn) {
            return;
        }
        self.readied = Some(op.turn);
        let mut keep = Vec::new();
        for op in core::iter::once(op).chain(rest.iter().take_while(|next| next.turn == op.turn)) {
            let sums: Vec<Sum> = match op.what {
                Do::Set { register, to } => {
                    if self.is_by_places(to, Some(usize::from(register))) {
                        continue;
                    }
                    Vec::from([to])
                }
                Do::Flags(flags) => flags.sums().collect(),
                _ => continue,
            };
            for value in sums.into_iter().filter_map(|sum| sum.of) {
                keep.push(self.hold(value, &keep));
            }
        }
    }

    fn two(&mut self, op: Two, wide: bool, a: Sum, b: Sum, out: V, ends: &[usize]) {
        let width = sized(wide);
        // What comes to the second one's place needs no copy of the first.
        let turns = matches!(op, Two::And | Two::Or | Two::Xor | Two::Mul);
        let dies = |sum: Sum| {
            let value = sum.of.filter(|_| sum.add == 0);
            value.is_some_and(|value| self.dies(value, ends))
        };
        let (a, b) = if turns && dies(b) && !dies(a) {
            (b, a)
        } else {
            (a, b)
        };
        match op {
            Two::Shl | Two::Shr | Two::Sar | Two::Ror => {
                let Some(by) = immediate(b, true) else {
                    let (from, by) = self.both(a, b);
                    self.at += 1;
                    let to = self.onto(out, &[a, b]);
                    self.one().shift_by(width, shift(op), to, from, by);
                    self.there(out, to);
                    return;
                };
                let by = by as u8 & if wide { 63 } else { 31 };
                if op == Two::Shl && by <= 3 && wide {
                    let from = self.whole(a, &[]);
                    self.at += 1;
                    let to = self.onto(out, &[a]);
                    self.one().lea_scaled(width, to, from, by);
                    self.there(out, to);
                } else if op == Two::Ror {
                    let from = self.whole(a, &[]);
                    self.at += 1;
                    let to = self.onto(out, &[a]);
                    self.one().rorx(width, to, from, by);
                    self.there(out, to);
                } else {
                    let to = self.begun(out, a, width, &[], ends);
                    self.now.lose_compared();
                    self.one().shift(width, shift(op), to, by);
                    self.there(out, to);
                }
            }
            Two::Add => {
                if let Some(add) = immediate(b, wide) {
                    let first = self.whole(a, &[]);
                    self.at += 1;
                    let to = self.onto(out, &[a]);
                    self.one().lea(width, to, Mem::at(first, add));
                    self.there(out, to);
                    return;
                }
                let (first, second) = self.both(a, b);
                self.at += 1;
                let to = self.onto(out, &[a, b]);
                // One byte less, if nobody needs what EFLAGS says.
                let other = [(first, second), (second, first)];
                let other = other.into_iter().find(|one| one.0 == to);
                match other.filter(|_| self.now.compared.is_none()) {
                    Some((_, other)) => {
                        self.now.lose_compared();
                        self.one().alu(width, Alu::Add, to, other);
                    }
                    None => {
                        let sum = Mem::indexed(first, second, 0, 0);
                        self.one().lea(width, to, sum);
                    }
                }
                self.there(out, to);
            }
            Two::Mul => {
                let second = self.second(a, b);
                let to = self.begun(out, a, width, &[second], ends);
                self.now.lose_compared();
                self.one().imul(width, to, second);
                self.there(out, to);
            }
            Two::AndNot => {
                let (first, second) = self.both(a, b);
                self.at += 1;
                let to = self.onto(out, &[a, b]);
                self.now.lose_compared();
                self.one().andn(width, to, second, first);
                self.there(out, to);
            }
            Two::And | Two::Or | Two::Xor | Two::Sub => self.logic(op, width, a, b, out, ends),
        }
    }

    /// The register for what an operation gives, with its first operand in it.
    fn begun(&mut self, out: V, a: Sum, width: Width, keep: &[Gpr], ends: &[usize]) -> Gpr {
        let is_large = u32::try_from(a.add).is_err() && short(a.add).is_none();
        if Some(a.add) == a.of.map(|_| 0)
            || a.of.is_none() && (a.pc || is_large)
            || self.exactly(a).is_some()
        {
            let first = self.whole(a, keep);
            self.at += 1;
            let owner = a.of.filter(|_| a.add == 0).map(|value| (value, first));
            return self.over(out, owner, first, width, keep, ends);
        }
        // It is made there.
        let mut all = keep.to_vec();
        let from = a.of.map(|value| self.hold(value, keep));
        all.extend(from);
        self.at += 1;
        // Nobody may need the operand any more from here on, but it is still in its register.
        let to = self.fresh(out, &all);
        match from {
            Some(from) => {
                let sum = Mem::at(from, a.add as i32);
                self.one().lea(Width::B64, to, sum);
            }
            None => self.make_number(to, a),
        }
        to
    }

    /// The second of two operands in a register, before [`Code::begun`] sees to the first.
    fn second(&mut self, a: Sum, b: Sum) -> Gpr {
        let keep: Vec<Gpr> =
            a.of.and_then(|value| self.register_of(value))
                .into_iter()
                .collect();
        if a.of.is_none() && (a.pc || u32::try_from(a.add).is_err() && short(a.add).is_none()) {
            return self.whole_kept(b, &keep);
        }
        self.whole(b, &keep)
    }

    /// Two operands in registers. Only one of them can be in `rax`.
    fn both(&mut self, a: Sum, b: Sum) -> (Gpr, Gpr) {
        let by_itself = match a.of {
            Some(_) => a.add == 0,
            None => !a.pc && u32::try_from(a.add).is_err() && short(a.add).is_none(),
        };
        if by_itself {
            let first = self.whole(a, &[]);
            return (first, self.whole(b, &[first]));
        }
        let second = self.whole_kept(b, &[]);
        (self.whole(a, &[second]), second)
    }

    fn logic(&mut self, op: Two, width: Width, a: Sum, b: Sum, out: V, ends: &[usize]) {
        let wide = width == Width::B64;
        let number = immediate(b, wide);
        let field = match number {
            Some(0xff) => Some(Width::B8),
            Some(0xffff) => Some(Width::B16),
            _ if b == Sum::number(0xffff_ffff) => Some(Width::B32),
            _ => None,
        };
        if let (Two::And, Some(field)) = (op, field) {
            let first = self.whole(a, &[]);
            self.at += 1;
            let to = self.onto(out, &[a]);
            self.one().zero_extend(field, to, first);
            self.there(out, to);
            return;
        }
        if op == Two::Xor && number == Some(-1) {
            let to = self.begun(out, a, width, &[], ends);
            self.one().not(width, to);
            self.there(out, to);
            return;
        }
        let alu = match op {
            Two::And => Alu::And,
            Two::Or => Alu::Or,
            Two::Xor => Alu::Xor,
            _ => Alu::Sub,
        };
        if let Some(number) = number {
            let to = self.begun(out, a, width, &[], ends);
            self.now.lose_compared();
            self.one().alu_imm(width, alu, to, number);
            self.there(out, to);
            self.now.zero = Some((out, wide));
            return;
        }
        let second = self.second(a, b);
        let to = self.begun(out, a, width, &[second], ends);
        self.now.lose_compared();
        self.one().alu(width, alu, to, second);
        self.there(out, to);
        self.now.zero = Some((out, wide));
    }

    /// The register for what comes, with `from` in it: that of the operand itself, if this is its last use, and nobody but the
    /// registers that the instruction changes has its value.
    pub(super) fn over(
        &mut self,
        out: V,
        owner: Option<(V, Gpr)>,
        from: Gpr,
        width: Width,
        keep: &[Gpr],
        ends: &[usize],
    ) -> Gpr {
        let mut all = keep.to_vec();
        all.push(from);
        let to = self.give(out, owner, &all, ends);
        if to == from {
            // The rows still say what it was.
            self.now.held[usize::from(to.0)] = owner.map(|owner| owner.0);
            return to;
        }
        self.now.held[usize::from(to.0)] = None;
        self.one().mov(width, to, from);
        to
    }

    fn store(&mut self, at: Place, width: Width, value: Sum, rest: &[Op], turn: u32) {
        let (to, keep) = self.place(at, &[]);
        let number = match width {
            Width::B64 => immediate(value, true),
            _ => immediate(value, false),
        };
        // Both halves of a pair are at hand before the first is stored, so that nothing moves in between.
        let next = match rest.first() {
            Some(Op {
                turn: next,
                what: Do::Store { at, value, .. },
                ..
            }) if *next == turn => Some((*at, *value)),
            _ => None,
        };
        let mut kept = keep.to_vec();
        if let Some((at, value)) = next {
            let (_, more) = self.place(at, &kept);
            kept.extend(more);
            if let Some(value) = value.of {
                kept.push(self.hold(value, &kept));
            }
        }
        if let Some(number) = number {
            self.one().store_imm(width, to, number);
        } else {
            let value = self.whole(value, &kept);
            self.one().store(width, to, value);
        }
        self.commit();
    }

    fn select(&mut self, cc: Cc, flags: Flags, wide: bool, [a, b]: [Sum; 2], out: V) {
        let width = sized(wide);
        let (a, b, turned) = if a.of.is_none() {
            (b, a, true)
        } else {
            (a, b, false)
        };
        // All that has to be in registers comes there before the comparison, as making room may need EFLAGS.
        let mut keep = Vec::new();
        for value in [a, b]
            .into_iter()
            .chain(flags.sums())
            .filter_map(|sum| sum.of)
        {
            keep.push(self.hold(value, &keep));
        }
        let to = self.fresh(out, &keep);
        self.coming = Some(to);
        let cc = self.compare(flags, cc);
        let cc = if turned { cc.not() } else { cc };
        let now = self.now.compared;
        if a == Sum::number(1) && b == Sum::ZERO || a == Sum::ZERO && b == Sum::number(1) {
            self.one().mov_imm(to, 0);
            self.one()
                .set(if a == Sum::ZERO { cc.not() } else { cc }, to);
        } else {
            if wide || b.of.is_none() || b.add != 0 {
                self.bring(to, b, &keep);
            }
            if !wide && let Some(value) = b.of {
                // Only its low half is the result's.
                let from = if b.add == 0 {
                    self.hold(value, &keep)
                } else {
                    to
                };
                self.one().mov(Width::B32, to, from);
            }
            let on = self.whole(a, &keep);
            self.one().cmov(width, cc, to, on);
        }
        self.coming = None;
        // Nothing has taken the register meanwhile, or changed EFLAGS.
        self.fail_if(self.now.held[usize::from(to.0)].is_some() || self.now.compared != now);
        self.there(out, to);
    }

    /// Has EFLAGS say what `flags` does, and gives the condition for `cc`.
    pub(super) fn compare(&mut self, flags: Flags, cc: Cc) -> Cc {
        if self.now.compared == Some(flags) {
            return cc;
        }
        let Flags::Of(compare) = flags else {
            self.one()
                .mov(Width::B32, RAX, Mem::state(offset_of!(Cpu, flags)));
            self.one().ax_to_flags();
            self.now.lose_compared();
            self.now.compared = Some(Flags::Saved);
            return cc;
        };
        let Compare { how, wide, a, b } = compare;
        let width = sized(wide);
        let equal = matches!(cc, Cc::E | Cc::Ne);
        let (a, b) = if how == How::Sub && equal && a.of.is_none() {
            (b, a)
        } else {
            (a, b)
        };
        if self.now.compared == Some(Flags::Of(Compare { a, b, ..compare })) {
            return cc;
        }
        // Whether V + 5 is 7 is whether V is 2.
        let apart = Sum {
            add: b.add.wrapping_sub(a.add),
            ..b
        };
        let (a, b) = match a.of {
            Some(value) if how == How::Sub && equal && immediate(apart, wide).is_some() => {
                (Sum::of(value), apart)
            }
            _ => (a, b),
        };
        if self.now.compared == Some(Flags::Of(Compare { a, b, ..compare })) {
            return cc;
        }
        let is_zero = (how, b) == (How::Sub, Sum::ZERO) || how == How::And && a == b;
        if is_zero
            && equal
            && self
                .now
                .zero
                .is_some_and(|(of, by)| (Sum::of(of), by) == (a, wide))
        {
            return cc;
        }
        let number = immediate(b, wide);
        if let Some(number) = number {
            let first = self.whole(a, &[]);
            match how {
                How::Bit => self.one().bit(width, first, number as u8),
                How::Sub if number == 0 => self.one().test(width, first, first),
                How::Sub => self.one().alu_imm(width, Alu::Cmp, first, number),
                How::And if (0..0x80).contains(&number) => {
                    self.one().test_imm(Width::B8, first, number);
                }
                How::And => self.one().test_imm(width, first, number),
                How::Add => {
                    self.one().mov(width, RAX, first);
                    self.one().alu_imm(width, Alu::Add, RAX, number);
                }
            }
        } else if how == How::And && a == b {
            let first = self.whole(a, &[]);
            self.one().test(width, first, first);
        } else {
            let (first, second) = self.both(a, b);
            match how {
                How::And => self.one().test(width, first, second),
                How::Add if second == RAX => self.one().alu(width, Alu::Add, RAX, first),
                How::Add => {
                    self.one().mov(width, RAX, first);
                    self.one().alu(width, Alu::Add, RAX, second);
                }
                How::Sub | How::Bit => self.one().alu(width, Alu::Cmp, first, second),
            }
        }
        // The other way round it says something else but whether they are equal.
        self.now.lose_compared();
        self.now.compared = Some(Flags::Of(Compare { a, b, ..compare }));
        cc
    }

    pub(super) fn save_flags(&mut self) {
        let place = Mem::state(offset_of!(Cpu, flags));
        match self.now.flags {
            Flags::Saved => return,
            Flags::Known(nzcv) => {
                let word = saved(nzcv).cast_signed();
                self.one().store_imm(Width::B32, place, word);
                self.now.flags = Flags::Saved;
                return;
            }
            Flags::Of(_) | Flags::Chain(_) => {}
        }
        // One of them may come to a register for this, and another value goes from that.
        let mut all = [None; RegisterMap::OPERANDS];
        for (value, sum) in all.iter_mut().zip(self.now.flags.sums()) {
            *value = sum.of;
        }
        self.kept = all.map(|value| self.register_of(value?));
        for (index, value) in all.into_iter().enumerate() {
            self.kept[index] = value.map(|value| self.hold(value, &[]));
        }
        match self.now.flags {
            Flags::Of(compare) => self.word_of(compare),
            Flags::Chain(chain) => self.word_of_chain(&chain),
            _ => {}
        }
        self.kept = [None; RegisterMap::OPERANDS];
        self.one().store(Width::B32, place, RAX);
        self.now.flags = Flags::Saved;
    }

    /// `rax` = the saved form of what a comparison makes.
    pub(super) fn word_of(&mut self, compare: Compare) {
        self.compare(Flags::Of(compare), Cc::B);
        match compare.how {
            How::Sub | How::Bit => {}
            How::Add => self.one().invert_carry(),
            How::And => self.one().set_carry(),
        }
        self.now.lose_compared();
        self.one().flags_to_ax();
    }

    // ------------------------------------------------------------------ ways out

    fn leave_if(&mut self, cc: Cc, to: (u32, i64), op: usize) {
        let jump = self.one().jump_if(cc);
        self.leave_by(Vec::from([jump]), to, op);
    }

    pub(super) fn leave_by(&mut self, jumps: Vec<Near>, (word, target): (u32, i64), op: usize) {
        self.sides.push(Side {
            jumps,
            at: Box::new(self.now.clone()),
            word,
            target,
            from: (self.way, op),
        });
    }

    /// Starts the code of a side.
    #[inline(never)]
    pub(super) fn begin(&mut self, side: &Side) {
        let here = self.asm.position();
        for &jump in &side.jumps {
            self.asm.aim(jump, here);
        }
        self.now.clone_from(&side.at);
        (self.word, self.committed, self.last) = (side.word, None, None);
        self.busy = false;
        self.zeros = Zeros::default();
    }

    /// Everything goes where the plan has it, and the vCPU to `target`, as at the start of `word`.
    #[inline(never)]
    pub(super) fn leave(&mut self, word: u32, target: i64) {
        self.at = END;
        (self.word, self.committed, self.last) = (word, None, None);
        self.save_flags();
        for register in 0..32 {
            if !matches!(self.plan.map.x[register], Home::Reg(_)) {
                self.put(register, self.now.arm[register]);
            }
        }
        let mut wants = [None; 16];
        for register in 0..32 {
            if let Home::Reg(host) = self.plan.map.x[register] {
                wants[usize::from(host)] = Some(self.now.arm[register]);
            }
        }
        let mut to = self.homes();
        for register in 0..32 {
            to[register] = At::of(self.plan.map.x[register]);
        }
        self.moves(wants, &to);
        self.row();
        let exit = self.asm.exit();
        self.exits.push(Exit {
            host: exit.end() - 5,
            target,
            stays: false,
        });
        self.moving = None;
    }

    /// The place of an ARM register gets what that has.
    fn put(&mut self, register: usize, sum: Sum) {
        let there = self.now.places[register];
        if there == Some(sum) {
            return;
        }
        if there.is_none_or(|there| near(there, sum).is_none()) {
            self.vacate(register);
        }
        let place = mem(register);
        match (sum.of, there) {
            (None, _) => {
                if let Some(number) = immediate(sum, true) {
                    self.count += self.store_costs;
                    self.one().store_imm(Width::B64, place, number);
                } else {
                    self.make_number(RAX, sum);
                    self.one().store(Width::B64, place, RAX);
                }
            }
            (Some(value), _) => match (self.register_of(value), there) {
                (Some(from), _) => return self.put_from(register, from, sum),
                (None, Some(there)) if near(there, sum).is_some() => {
                    self.now.lose_compared();
                    let by = near(there, sum).unwrap_or_default();
                    self.one().alu_imm(Width::B64, Alu::Add, place, by);
                }
                _ => {
                    self.fetch(RAX, sum);
                    self.one().store(Width::B64, place, RAX);
                }
            },
        }
        self.now.places[register] = Some(sum);
    }

    /// Whether a row that names no register can say so of an ARM register, or of an operand of NZCV's.
    fn is_at(&self, at: At, sum: Sum, which: usize) -> bool {
        let is =
            |there: Option<Sum>, add: i32| there.is_some_and(|there| near(there, sum) == Some(add));
        let own = self.now.places[which.min(PLACES - 1)].filter(|_| which < 32);
        match at {
            At::Place => own == Some(sum),
            At::Made(Made::Added(add)) => is(own, add),
            At::Made(Made::Kept { word, add }) => is(self.now.places[32 + usize::from(word)], add),
            At::Made(Made::Register { arm, add }) => is(Some(self.now.arm[usize::from(arm)]), add),
            At::Made(Made::Value(add)) => sum == Sum::number(add),
            At::Made(Made::Pc(add)) => sum == Sum::address(add.into()),
            At::Made(Made::Sum { .. }) | At::Reg(_) => false,
        }
    }

    /// Each register of the host gets what it is to have, all at once. `to` is where everything is then.
    #[inline(never)]
    fn moves(&mut self, mut wants: [Option<Sum>; 16], to: &Homes) {
        // What isn't there yet is made of what is.
        for want in &mut wants {
            if let Some(value) = want.and_then(|want| want.of)
                && self.register_of(value).is_none()
                && let Some(sum) = self.number_of(value).filter(|sum| sum.of.is_some())
            {
                *want = Some(sum);
            }
        }
        let mut homes = self.homes();
        // What is right already without a register, though one has it as well.
        let sums = self.now.arm.into_iter().chain(self.now.flags.sums());
        for (which, sum) in sums.enumerate() {
            if self.is_at(to[which], sum, which) {
                homes[which] = to[which];
            }
        }
        // Where a value is that was in a register.
        let mut from: [usize; 16] = core::array::from_fn(|host| host);
        let source = |held: &[Option<V>; 16], sum: Sum| {
            let value = sum.of?;
            held.iter().position(|held| *held == Some(value))
        };
        let held = self.now.held;
        for (host, want) in wants.iter_mut().enumerate() {
            if let Some(sum) = *want
                && sum.add == 0
                && source(&held, sum) == Some(host)
            {
                *want = None;
                arrive(&mut homes, to, host);
            }
        }
        loop {
            // One whose register nobody waits for.
            let pending = |wants: &[Option<Sum>; 16], from: &[usize; 16], host: usize| {
                wants.iter().enumerate().any(|(other, sum)| {
                    let source = sum.and_then(|sum| source(&held, sum));
                    other != host && source.is_some_and(|source| from[source] == host)
                })
            };
            let next = (0..16).find(|&host| wants[host].is_some() && !pending(&wants, &from, host));
            let Some(host) = next else {
                let Some(host) = (0..16).find(|&host| wants[host].is_some()) else {
                    break;
                };
                // A circle, as with one register that goes round.
                self.moving = Some(homes);
                self.one().mov(Width::B64, RAX, Gpr(host as u8));
                for source in &mut from {
                    if *source == host {
                        *source = 0;
                    }
                }
                for home in &mut homes {
                    *home = match *home {
                        At::Reg(reg) if usize::from(reg) == host => At::Reg(0),
                        At::Made(Made::Sum { reg, add }) if usize::from(reg) == host => {
                            At::Made(Made::Sum { reg: 0, add })
                        }

                        home => home,
                    };
                }
                continue;
            };
            let Some(sum) = wants[host].take() else {
                continue;
            };
            let target = Gpr(host as u8);
            self.moving = Some(homes);
            match (sum.of, source(&held, sum).map(|source| from[source])) {
                (None, _) => {
                    // No other number is where the values say, as registers change here.
                    self.now.held = [None; 16];
                    self.make_number(target, sum);
                }
                (Some(value), None) => match self.number_of(value) {
                    Some(number) => {
                        self.now.held = [None; 16];
                        self.make_number(target, number);
                    }
                    None => self.fetch(target, sum),
                },
                (_, Some(source)) => {
                    let source = Gpr(source as u8);
                    if sum.add != 0 {
                        self.one()
                            .lea(Width::B64, target, Mem::at(source, sum.add as i32));
                    } else if source != target {
                        self.one().mov(Width::B64, target, source);
                    }
                }
            }
            arrive(&mut homes, to, host);
        }
        self.moving = Some(homes);
        let of = if self.now.flags == Flags::Saved {
            32
        } else {
            TOLD
        };
        self.fail_if(homes[..of] != to[..of]);
        self.now.held = held;
    }

    /// Notes where a value is wanted once it is made.
    pub(super) fn wish(&mut self, value: V, host: Gpr) {
        let index = value.0 as usize;
        if self.wishes.len() <= index {
            self.wishes.resize(self.values.count().max(index + 1), None);
        }
        self.wishes[index] = Some(host);
    }

    /// Makes everything as it is to be at the loop's head: `new` has the values that differ from turn to turn, what each is
    /// now, and whether code uses it or nothing but registers of the ARM CPU have it. With `keeps`, registers of the host have those
    /// too, as many as find a free one, and otherwise as few values as can be.
    #[inline(never)]
    pub(super) fn head(
        &mut self,
        new: &[(V, Sum, bool)],
        arm: &[Sum; 32],
        flags: Flags,
        word: u32,
        keeps: bool,
    ) {
        (self.word, self.committed, self.last, self.busy) = (word, None, None, false);
        self.zeros = Zeros::default();
        if flags == Flags::Saved {
            self.save_flags();
        }
        let (used, told): (Vec<_>, Vec<_>) = new.iter().partition(|one| one.2);
        for (value, first, used) in used.into_iter().chain(told) {
            let theirs = (0..32).filter(|&register| arm[register].of == Some(value));
            if used || keeps && self.finds_idle(new) {
                let keep: Vec<Gpr> = first.of.map(|of| self.hold(of, &[])).into_iter().collect();
                let to = self.fresh(value, &keep);
                self.bring(to, first, &keep);
                self.there(value, to);
                for register in theirs {
                    self.now.arm[register] = arm[register];
                }
            } else {
                for register in theirs {
                    self.put(register, self.now.arm[register]);
                    // The loop may need what the place has now, and that is another value then.
                    self.at += 1;
                    self.vacate(register);
                    self.at -= 1;
                    self.now.arm[register] = arm[register];
                    self.now.places[register] = Some(arm[register]);
                }
            }
            // It is needed all the time, so nothing else takes its place.
            self.used(value, self.at + 1);
        }
        (self.now.arm, self.now.flags) = (*arm, flags);
        self.now.lose_compared();
        self.at += 2;
        self.free();
        if !keeps {
            self.settle(new);
        }
        for host in 0..16 {
            let value = self.now.held[host].filter(|&value| self.number_of(value).is_some());
            if value.is_some_and(|value| self.later(value).is_none()) {
                self.now.held[host] = None;
            }
        }
        // The next turn finds the same again in each place that has something, so only those do that somebody needs.
        let (mut all, now) = ([None; PLACES], self.now.places);
        for register in 0..32 {
            let sum = arm[register];
            let its =
                |there: &Sum| near(*there, sum).is_some() || sum.of.is_none() && *there == sum;
            all[register] = now[register].filter(its);
        }
        for place in 0..PLACES {
            let Some((there, value)) = now[place].and_then(|there| Some((there, there.of?))) else {
                continue;
            };
            let has = |there: &Option<Sum>| there.is_some_and(|there| there.of == Some(value));
            let for_code = self.later(value).is_some() && !all.iter().any(has);
            let for_rows = place >= 32
                && !all[32..].iter().any(has)
                && (self.in_flags(value)
                    || self.told(value).any(|register| all[register].is_none()));
            if self.register_of(value).is_none() && (for_code || for_rows) {
                all[place] = Some(there);
            }
        }
        self.now.places = all;
    }

    /// Whether there is a register for one more value over the whole loop, perhaps one of which only rows need what it has, that is
    /// the same in all turns.
    fn finds_idle(&mut self, new: &[(V, Sum, bool)]) -> bool {
        if self.free_register(&[]).is_some() {
            return true;
        }
        let idle = (1..16).find(|&host| {
            self.now.held[host].is_some_and(|value| {
                let is_new = new
                    .iter()
                    .any(|one| one.0 == value || one.1.of == Some(value));
                !is_new && !self.in_flags(value) && self.later(value).is_none_or(|at| at == END)
            })
        });
        if let Some(host) = idle {
            self.drop(host);
        }
        idle.is_some()
    }

    /// What stays the same in the loop goes to a place in front of it, so that its register is free for a load, and what only rows
    /// need has no register.
    fn settle(&mut self, new: &[(V, Sum, bool)]) {
        for host in 0..16 {
            let Some(value) = self.now.held[host] else {
                continue;
            };
            let is_new = new.iter().any(|one| one.0 == value);
            if is_new || self.number_of(value).is_some() || self.in_flags(value) {
                continue;
            }
            if !self.is_elsewhere(value) {
                let place = self.told(value).next().unwrap_or_else(|| self.spare());
                self.vacate(place);
                self.keep_in(place, Gpr(host as u8));
                self.now.places[place] = Some(Sum::of(value));
            }
            if self.is_elsewhere(value) && self.later(value).is_none_or(|at| at == END) {
                self.now.held[host] = None;
            }
        }
    }

    /// Goes back to the loop's head, with those of `new` for the values that change. All of them are used at [`END`].
    #[inline(never)]
    pub(super) fn back(&mut self, head: &Head, new: &[(V, Sum)]) {
        let Head {
            now: ref head,
            ref homes,
            word,
            start: to,
        } = *head;
        self.at = END;
        (self.word, self.committed, self.last) = (word, None, None);
        if head.flags == Flags::Saved {
            self.save_flags();
        }
        let then = |sum: Sum| match sum
            .of
            .and_then(|value| new.iter().find(|new| new.0 == value))
        {
            None => Some(sum),
            Some((_, now)) => now.plus(sum.add),
        };
        self.promised = core::array::from_fn(|word| head.places[SPARE + word].is_some());
        for place in 0..PLACES {
            let Some(there) = head.places[place] else {
                continue;
            };
            let Some(want) = then(there) else {
                self.fail_if(true);
                return;
            };
            // The ARM register whose place it is may have nothing but that.
            if place < 32
                && self.now.arm[place] != want
                && let Some(value) = self.now.arm[place].of
            {
                self.hold(value, &[]);
            }
            self.put(place, want);
        }
        let mut wants = [None; 16];
        for (want, value) in wants.iter_mut().zip(head.held) {
            if let Some(value) = value {
                *want = then(Sum::of(value));
                self.fail_if(want.is_none());
            }
        }
        let there = |now: &Where, place: usize| {
            head.places[place].is_none_or(|there| now.places[place] == then(there))
        };
        self.fail_if(!(0..PLACES).all(|place| there(&self.now, place)));
        let before = self.asm.position();
        self.moves(wants, homes);
        // If the way's last branch is right here, it goes back by itself.
        let is_last = |side: &mut Side| match side.jumps[..] {
            [jump] => jump.end() == before && self.asm.position() == before,
            _ => false,
        };
        if let Some(mut side) = self.sides.pop_if(is_last) {
            let back = side.jumps[0];
            self.asm.turn(back);
            self.asm.aim(back, to);
            // This is the start of the way out.
            self.now.clone_from(&side.at);
            (self.moving, self.last, self.word) = (None, None, side.word);
            side.jumps = Vec::from([self.one().jump()]);
            self.sides.push(side);
        } else {
            let jump = self.one().jump();
            self.asm.aim(jump, to);
        }
        self.moving = None;
        self.promised = [false; PLACES - SPARE];
    }
}

/// A row's map.
fn map_of(homes: &Homes, saved: bool, plan: &Plan) -> RegisterMap {
    let mut map = RegisterMap {
        x: [Home::Slot; 32],
        v: plan.map.v,
        made: Vec::new(),
    };
    for (which, (to, at)) in (0..).zip(map.x.iter_mut().zip(homes)) {
        *to = match *at {
            At::Reg(host) => Home::Reg(host),
            At::Place => Home::Slot,
            At::Made(made) => {
                map.made.push((which, made));
                Home::Made
            }
        };
    }
    for (which, at) in (32..).zip(&homes[32..]).filter(|_| !saved) {
        map.made.push(match *at {
            At::Reg(reg) => (which, Made::Sum { reg, add: 0 }),
            At::Made(made) => (which, made),
            At::Place => continue,
        });
    }
    map
}

/// The register `host` has what it gets, and so whatever is told by it is there.
fn arrive(homes: &mut Homes, to: &Homes, host: usize) {
    for (home, &to) in homes.iter_mut().zip(to) {
        if let At::Reg(reg) | At::Made(Made::Sum { reg, .. }) = to
            && usize::from(reg) == host
        {
            *home = to;
        }
    }
}

fn shift(op: Two) -> Shift {
    match op {
        Two::Shl => Shift::Shl,
        Two::Shr => Shift::Shr,
        Two::Sar => Shift::Sar,
        _ => Shift::Ror,
    }
}

/// The registers of ARM's that change with an operation's result `out`, all at once, and the values that others of them get, which have
/// to be in registers for that. Nothing, if the instruction does more than that.
pub(super) fn ends(rest: &[Op], turn: u32, out: V) -> (Vec<usize>, Vec<V>) {
    let (mut all, mut values) = (Vec::new(), Vec::new());
    for op in rest.iter().take_while(|op| op.turn == turn) {
        match op.what {
            Do::Set { register, to } => {
                all.push(usize::from(register));
                values.extend(to.of.filter(|&value| value != out));
            }
            Do::Flags(_) => {}
            _ => return (Vec::new(), Vec::new()),
        }
    }
    (all, values)
}

/// The values that an operation's code reads.
pub(super) fn operands(what: &Do) -> Vec<V> {
    sums(what).iter().filter_map(|sum| sum.of).collect()
}

/// The sums that it needs in a register, and that are none by themselves.
pub(super) fn numbers(what: &Do) -> Vec<Sum> {
    if matches!(what, Do::Set { .. } | Do::Flags(_)) {
        return Vec::new();
    }
    let mut all = sums(what);
    if let Do::Is { to, .. } = what {
        all.push(Sum::address(*to));
    }
    let is_large = |sum: &Sum| u32::try_from(sum.add).is_err() && short(sum.add).is_none();
    // What an address adds, or the first operand of two, costs nothing.
    let whole: &[Sum] = match what {
        Do::Store { value, .. } | Do::Same { value, .. } | Do::Is { value, .. } => &[*value],
        Do::StoreTwo { values, .. } => values,
        Do::Exchange { old, new, .. } => &[*old, *new],
        Do::Select { a, .. } => &[*a],
        _ => &[],
    };
    let more = whole.iter().filter(|sum| sum.of.is_some() && sum.add != 0);
    let more: Vec<Sum> = more.copied().collect();
    all.retain(|sum| sum.of.is_none() && (sum.pc || is_large(sum)));
    all.extend(more);
    all
}

fn sums(what: &Do) -> Vec<Sum> {
    let mut all = Vec::new();
    let mut add = |sums: &[Sum]| all.extend_from_slice(sums);
    let place = |at: &Place| {
        [
            at.base,
            at.index.map_or(Sum::ZERO, |index| Sum::of(index.0)),
        ]
    };
    let of = |flags: &Flags| flags.sums().collect::<Vec<Sum>>();
    match what {
        Do::Set { to, .. } => add(&[*to]),
        Do::Flags(flags) => add(&of(flags)),
        Do::Two { a, b, .. } => add(&[*a, *b]),
        Do::Low { a, .. } | Do::Sign { a, .. } | Do::Unary { a, .. } => add(&[*a]),
        Do::Load { at, .. } | Do::LoadTwo { at, .. } => add(&place(at)),
        Do::Store { at, value, .. } => {
            add(&place(at));
            add(&[*value]);
        }
        Do::StoreTwo { at, values } => {
            add(&place(at));
            add(values);
        }
        Do::FetchAdd { at, value, .. } => add(&[*at, *value]),
        Do::Exchange { at, old, new, .. } => add(&[*at, *old, *new]),
        Do::Select { flags, a, b, .. } => {
            add(&of(flags));
            add(&[*a, *b]);
        }
        Do::Same { at, value } => add(&[*at, *value]),
        Do::Plain(at) | Do::Aligned { at, .. } => add(&[*at]),
        Do::If { flags, .. } => add(&of(flags)),
        Do::Tests { chain, .. } => add(&of(&Flags::Chain(*chain))),
        Do::Is { value, .. } => add(&[*value]),
        Do::Quick(quick) => quick.takes.iter().for_each(|take| add(&[take.1])),
    }
    all
}
