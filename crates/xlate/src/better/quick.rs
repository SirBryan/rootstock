//! An instruction by the quick version's own code.
//!
//! Most have no form of their own here: vector instructions, floating point, atomics, division. To this module each of them is one
//! operation, whatever it does. Its general registers are values like all others, and its code is what a quick unit has for it, with
//! these values' registers of the host in place of the plan's. Vector registers stay where the plan has them.

use alloc::boxed::Box;
use alloc::vec::Vec;

use a64::{Addr, Flow, Inst, PstateField, Reg, Wb, decode};
use state::Plan;
use unit::{Ctx, Home};

use super::code::{Code, Side};
use super::trace::{Do, Flags, Op, Sum, Trace, Unknown, V};
use crate::asm::{self, Asm, Gpr, RAX, RBP, RCX, RDX, RSP, Width};
use crate::can_be_together;
use crate::emit::{Alone, Made};
use crate::memory::is_stack;
use crate::region::{begins_pair, is_users};
use crate::vector::{Zeros, rounds};

/// General registers of an instruction, and what they have.
type Takes = Vec<(u8, Sum)>;

#[derive(Clone, Debug)]
pub(super) struct Quick {
    /// One, or some that are done together and have no general registers.
    some: Vec<Inst>,
    /// The general registers that it reads and those that it writes, as `some` names them.
    pub(super) takes: Takes,
    pub(super) gives: Vec<(u8, V)>,
    reads_flags: bool,
    sets_flags: bool,
    /// The flags that are read behind it.
    live: u8,
    /// The registers that it needs for itself, beside `rax`.
    scratch: Vec<Gpr>,
    /// The scratch words of the vCPU that its code writes: [`Asm::scratch_words`].
    words: u8,
}

/// Where the code is to run.
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    pub(super) plan: &'a Plan,
    pub(super) ctx: Ctx,
    /// [`super::Improve::pages`].
    pub(super) pages: &'a [i64],
    /// [`super::Improve::breathe`].
    pub(super) breathe: &'a dyn Fn(),
}

impl Place<'_> {
    pub(super) const WORDS: u32 = 4096;

    /// How far a word is from the first one, in bytes.
    pub(super) fn byte(&self, word: u32) -> i64 {
        let (page, word) = (word / Place::WORDS, word % Place::WORDS);
        self.pages.get(page as usize).copied().unwrap_or_default() + i64::from(word) * 4
    }

    /// The word that is so far from the first one. `None`: it is of no page here.
    pub(super) fn word(&self, byte: i64) -> Option<u32> {
        let within = byte.rem_euclid(i64::from(Place::WORDS) * 4);
        let page = self.pages.iter().position(|&page| page == byte - within)?;
        Some(page as u32 * Place::WORDS + within as u32 / 4)
    }
}

/// The registers that code has written which has its operands in `homes`.
fn others_written(asm: &Asm, homes: &[(u8, Gpr)]) -> impl Iterator<Item = Gpr> {
    let is_other = |host: &Gpr| *host != RAX && homes.iter().all(|home| home.1 != *host);
    (0..16)
        .map(Gpr)
        .filter(move |host| is_other(host) && asm.has_written(*host))
}

/// The code for the first of some instructions, and maybe more of them, whose general registers are in these of the host's.
fn emit(
    place: Place<'_>,
    asm: Asm,
    zeros: Zeros,
    word: u32,
    (some, live): (&[Inst], u8),
    homes: &[(u8, Gpr)],
) -> (Asm, Option<Made>) {
    let mut plan = place.plan.clone();
    plan.map.x = [Home::Slot; 32];
    for &(register, host) in homes {
        plan.map.x[usize::from(register)] = Home::Reg(host.0);
    }
    let alone = Alone {
        plan: &plan,
        ctx: place.ctx,
        word,
        some,
        live,
    };
    alone.emit(asm, zeros, crate::emit)
}

fn members(set: u32) -> impl Iterator<Item = u8> {
    (0..32).filter(move |register| set >> register & 1 != 0)
}

/// Whether an instruction does nothing that a region must not have in it. The others are found by their code.
fn may(inst: &Inst) -> bool {
    match *inst {
        // Another field may give SP another meaning, or open the pages of programs.
        Inst::MsrImm { field, .. } => {
            matches!(field, PstateField::DaifSet | PstateField::DaifClr)
        }
        Inst::Msr { .. } | Inst::Exc { .. } | Inst::Eret { .. } | Inst::Hint { .. } => false,
        // Whatever comes between it and its store has to say so, and the quick version does.
        _ => !is_users(inst) && !begins_pair(inst),
    }
}

/// An address in a register that has the first of these numbers, or in both.
const BASE: Reg = Reg(0);
const INDEX: Reg = Reg(1);

pub(super) const NZCV: u8 = 15;

impl Trace<'_> {
    /// Any instruction but a branch.
    pub(super) fn quick(&mut self, inst: Inst) -> Result<(), Unknown> {
        if !may(&inst) || self.is_in_rounds() {
            return Err(Unknown);
        }
        let (inst, takes, back) = self.with_place(inst);
        let base = crate::base(&inst).filter(|_| takes.is_none());
        if base.is_some_and(|base| self.has_tag(self.read(base))) {
            return Err(Unknown);
        }
        let (uses, defs) = (inst.uses(), inst.defs());
        let takes = takes.unwrap_or_else(|| {
            let read = |register| (register, self.arm[usize::from(register)]);
            members(uses.x).map(read).collect()
        });
        let homes: Vec<(u8, Gpr)> = members(uses.x | defs.x).zip((8..).map(Gpr)).collect();
        let mut some = self.together(inst);
        let (sets_flags, live, made, scratch, words) = loop {
            let sets_flags = some.iter().any(|inst| inst.defs().nzcv != 0);
            let behind = self.word + some.len() as u32;
            let (live, relied_on) = if sets_flags {
                self.live_behind(behind)
            } else {
                (NZCV, 0)
            };
            let trial = self.trial.take();
            let scratch = self.place.plan.vector_scratch();
            let trial = trial
                .unwrap_or_else(|| Asm::new(scratch, Vec::new(), &mut asm::Buffers::default()));
            let some_of = (&some[..], live);
            let (trial, made) = emit(self.place, trial, self.zeros, self.word, some_of, &homes);
            let made = made.ok_or(Unknown)?;
            let scratch: Vec<Gpr> = others_written(&trial, &homes).collect();
            let words = trial.scratch_words();
            self.trial = Some(trial);
            let is_all = some.len() == made.count;
            some.truncate(made.count);
            // What it was not done with may read the flags.
            if is_all || !sets_flags {
                // The way may end before it comes to them.
                self.looked_at.extend(behind..behind + relied_on);
                break (sets_flags, live, made, scratch, words);
            }
        };
        if scratch.contains(&RSP) || scratch.contains(&RBP) {
            return Err(Unknown);
        }
        self.zeros = made.zeros;
        self.done = some.len() - 1;
        let gives: Vec<(u8, V)> = members(defs.x)
            .map(|register| (register, self.values.new_one(false)))
            .collect();
        let mut results: Vec<(Reg, Sum)> = gives
            .iter()
            .map(|&(register, value)| (Reg(register), Sum::of(value)))
            .collect();
        results.extend(back);
        self.op(Do::Quick(Box::new(Quick {
            some,
            takes,
            gives,
            reads_flags: uses.nzcv != 0,
            sets_flags,
            live,
            scratch,
            words,
        })));
        if sets_flags {
            self.flags = Flags::Saved;
            self.op(Do::Flags(Flags::Saved));
        }
        self.set(&results);
        Ok(())
    }

    /// Whether this is the first SHA512H of rounds that the quick version does together, which nothing here comes near.
    fn is_in_rounds(&self) -> bool {
        let is_one = self.words.get(self.word as usize);
        is_one.is_some_and(|&word| rounds::is_sha512h(word))
            && rounds::rounds(self.words, 0, self.word)
                .is_some_and(|all| can_be_together(self.place.plan, self.place.ctx, &all))
    }

    /// An instruction and those behind it that its code may do as well, which is much quicker for the hashes, and for a comparison
    /// whose flags only choose a number.
    fn together(&self, inst: Inst) -> Vec<Inst> {
        const MOST: u32 = 8;
        let mut some = Vec::from([inst]);
        let most = match inst {
            Inst::Crypto2 { .. } | Inst::Crypto3 { .. } | Inst::Crypto4 { .. } => MOST,
            Inst::Fcmp { .. } | Inst::FcmpZero { .. } => 2,
            _ => 1,
        };
        let next = (self.word + 1..self.word + most).map_while(|word| {
            // The next page is another one.
            (word % Place::WORDS != 0).then_some(())?;
            let word = (word != self.head()).then(|| self.words.get(word as usize))??;
            let inst = decode(*word);
            let (uses, defs) = (inst.uses(), inst.defs());
            let alone = match inst {
                Inst::Fcsel { .. } => most == 2,
                _ => most == MOST && defs.v != 0 && uses.nzcv | defs.nzcv == 0,
            };
            (alone && uses.x | defs.x == 0).then_some(inst)
        });
        some.extend(next);
        some
    }

    /// The flags that are read from `word` on before they are written, and how many words say so. Where that is not known up to the next
    /// branch: all.
    fn live_behind(&self, word: u32) -> (u8, u32) {
        let (mut live, mut unknown, mut count) = (0, NZCV, 0);
        // The next page is another one.
        let left = word.next_multiple_of(Place::WORDS) - word;
        let words = self.words.iter().skip(word as usize);
        for word in words.take(left as usize) {
            let inst = decode(*word);
            if unknown == 0 || !may(&inst) || inst.flow() != Flow::Next {
                break;
            }
            live |= inst.uses().nzcv & unknown;
            unknown &= !inst.defs().nzcv;
            count += 1;
        }
        (live | unknown, count)
    }

    /// A load or store with its address as this module knows it, the registers that has, and what is written back. Others stay as
    /// they are.
    fn with_place(&mut self, inst: Inst) -> (Inst, Option<Takes>, Option<(Reg, Sum)>) {
        let addr = match inst {
            Inst::VLoad { addr, .. } | Inst::VStore { addr, .. } => addr,
            Inst::VLoadPair { rn, wb, off, .. } | Inst::VStorePair { rn, wb, off, .. } => {
                Addr::Imm { rn, wb, off }
            }
            Inst::VLoadLit { size, vt, off } => {
                let there = Sum::address(self.place.byte(self.word) + i64::from(off));
                let addr = Addr::Imm {
                    rn: BASE,
                    wb: Wb::No,
                    off: 0,
                };
                let load = Inst::VLoad { size, vt, addr };
                return (load, Some(Vec::from([(BASE.0, there)])), None);
            }
            _ => return (inst, None, None),
        };
        let (Addr::Imm { rn, .. } | Addr::Reg { rn, .. }) = addr;
        let (at, back) = self.place(addr);
        // Whether it is the stack says how a pair is accessed.
        let base = if is_stack(rn) { rn } else { BASE };
        let near = at.base.of.is_some() && at.base.add.abs() < 1 << 30;
        let (takes, addr) = match at.index {
            Some((index, shift)) => (
                Vec::from([(base.0, at.base), (INDEX.0, Sum::of(index))]),
                Addr::Reg {
                    rn: base,
                    rm: INDEX,
                    ext: a64::Extend::Uxtx,
                    shift,
                },
            ),
            None => {
                let far = if near { at.base.add } else { 0 };
                let sum = Sum {
                    add: at.base.add - far,
                    ..at.base
                };
                let addr = Addr::Imm {
                    rn: base,
                    wb: Wb::No,
                    off: far as i32,
                };
                (Vec::from([(base.0, sum)]), addr)
            }
        };
        let to = addr;
        let mut inst = inst;
        match &mut inst {
            Inst::VLoad { addr, .. } | Inst::VStore { addr, .. } => *addr = to,
            Inst::VLoadPair { rn, wb, off, .. } | Inst::VStorePair { rn, wb, off, .. } => {
                if let Addr::Imm {
                    rn: base, off: far, ..
                } = to
                {
                    (*rn, *wb, *off) = (base, Wb::No, far);
                }
            }
            _ => {}
        }
        (inst, Some(takes), back)
    }
}

impl Code<'_> {
    /// `rest` is what comes behind it.
    pub(super) fn quick(&mut self, quick: &Quick, op: &Op, rest: &[Op], index: usize) {
        // Few registers and words are left beside such long code. The operands of the flags needn't have some of them.
        if quick.reads_flags || quick.words != 0 {
            self.save_flags();
        }
        // Vector instructions without one of x86's keep parts of their work there.
        let promised = self.clear_words(quick.words);
        // No other instruction's results go there, so that whatever is written there is the code's own.
        let mut keep = Vec::from([RCX, RDX]);
        keep.extend(&quick.scratch);
        for &host in &quick.scratch {
            self.clear(host, &keep);
        }
        let mut from = Vec::new();
        for &(register, sum) in &quick.takes {
            let host = self.whole_kept(sum, &keep);
            keep.push(host);
            from.push((register, sum, host));
        }
        self.at += 1;
        let give = |register: u8| quick.gives.iter().find(|give| give.0 == register);
        let mut homes = Vec::new();
        for (register, sum, host) in from {
            let host = match give(register) {
                None => host,
                Some(&(_, out)) => {
                    let is_kept = ![RCX, RDX].contains(&host) && !quick.scratch.contains(&host);
                    let owner = sum.of.filter(|_| sum.add == 0 && is_kept);
                    let (ends, others) = super::code::ends(rest, op.turn, out);
                    let ends = if others.is_empty() { ends } else { Vec::new() };
                    let owner = owner.map(|value| (value, host));
                    let to = self.over(out, owner, host, Width::B64, &keep, &ends);
                    keep.push(to);
                    to
                }
            };
            homes.push((register, host));
        }
        for &(register, out) in &quick.gives {
            if homes.iter().all(|home| home.0 != register) {
                let to = self.fresh(out, &keep);
                keep.push(to);
                homes.push((register, to));
            }
        }
        let start = self.start_row();
        let mut before = Box::new(self.now.clone());
        before.lose_compared();
        let mut buffers = asm::Buffers::default();
        let empty = Asm::new(self.plan.vector_scratch(), Vec::new(), &mut buffers);
        let asm = core::mem::replace(&mut self.asm, empty);
        let some = (&quick.some[..], quick.live);
        let (asm, made) = emit(self.place, asm, self.zeros, self.word, some, &homes);
        self.asm = asm;
        let Some(made) = made else {
            self.fail_if(true);
            return;
        };
        self.zeros = made.zeros;
        self.fail_if(made.count != quick.some.len());
        if made.loses_flags {
            self.now.lose_compared();
        }
        let more = others_written(&self.asm, &homes).any(|host| !quick.scratch.contains(&host));
        let mut scratch = quick
            .scratch
            .iter()
            .map(|host| before.held[usize::from(host.0)]);
        let is_lost = self.waits_in(self.asm.scratch_words()) || scratch.any(|held| held.is_some());
        debug_assert!(
            !is_lost || self.failed.is_some(),
            "a value is where the code of {:?} works",
            quick.some
        );
        self.fail_if(more || is_lost);
        self.promised = promised;
        if let Some(changed) = made.changed {
            self.commit_at(start, changed);
        }
        if !made.out.is_empty() {
            self.sides.push(Side {
                jumps: made.out,
                at: before,
                word: self.word,
                target: self.place.byte(self.word),
                from: (self.way, index),
            });
        }
        self.relocs.extend(made.relocs);
        if quick.sets_flags {
            self.now.flags = Flags::Saved;
        }
        for &(register, out) in &quick.gives {
            if let Some(home) = homes.iter().find(|home| home.0 == register) {
                self.there(out, home.1);
            }
        }
    }

    /// Takes what is in a register elsewhere.
    fn clear(&mut self, host: Gpr, keep: &[Gpr]) {
        let at = usize::from(host.0);
        let Some(value) = self.now.held[at] else {
            return;
        };
        let other = self.free_register(keep);
        if let (None, Some(to)) = (self.number_of(value), other) {
            self.one().mov(Width::B64, to, host);
            self.now.held[usize::from(to.0)] = Some(value);
            self.now.held[at] = None;
        } else {
            self.drop_beside(at, keep);
        }
    }
}
