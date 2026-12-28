//! All rounds of a block of SHA-512 at once, in general registers: what [`rounds`](super::rounds) has found.
//!
//! A CPU rotates a general register without a copy, and a vector register so only with AVX-512, and with two of its
//! units. So the state is in general registers through all rounds, which takes a little over half the time of ARM's
//! instructions one by one. The words of later rounds are made in vector registers, two at a time.
//!
//! It is one instruction to everybody else. Nothing that the ARM side can see changes before the last access to its memory
//! and the last round, so an interrupt or a fault before that finds the state in front of all rounds, and they start again: a
//! block takes less than 0.2 us. Then every register that the rounds write gets what it has behind them, those too that
//! nobody reads any more.
//!
//! This is a hot path.

use core::mem::offset_of;

use a64::{Size, V};
use state::Cpu;

use crate::asm::{Alu, Cc, Gpr, Mem, RAX, RDX, Rm, Width, Xmm};
use crate::emit::Emitter;
use crate::memory::above;
use crate::vop::*;

use super::rounds::{Half, Rounds};

/// Where the state is, from A to H in the first round.
const STATE: [Gpr; 8] = [
    Gpr(8),
    Gpr(9),
    Gpr(10),
    Gpr(3),
    Gpr(6),
    Gpr(7),
    Gpr(12),
    Gpr(13),
];
/// Where B and C differ in the first round, and where the next constants are.
const DIFFER: Gpr = Gpr(14);
const NEXT: Gpr = Gpr(15);

/// The bytes of the constants of 16 rounds, and of all that are read here.
const TURN: i32 = 128;
const ALL: i32 = 4 * TURN;

/// The sum of the round's word with its constant, for the next 16 rounds.
fn sum(round: usize) -> Mem {
    above(Mem::state(offset_of!(Cpu, rounds)), 8 * (round as i32 % 16))
}

/// Where the constants end.
fn end() -> Mem {
    above(Mem::state(offset_of!(Cpu, rounds)), 8 * 16)
}

/// Where A or E of a round before the last four is, which is one of 72 to 75.
fn earlier(e: bool, round: i32) -> Mem {
    let word = 2 * (round - 72) + i32::from(e);
    above(Mem::state(offset_of!(Cpu, scratch)), 8 * word)
}

impl Emitter<'_> {
    pub(crate) fn all_rounds(&mut self, all: &Rounds) {
        let mut registers = [DIFFER; 10];
        registers[..8].copy_from_slice(&STATE);
        registers[9] = NEXT;
        let homes = all.words.map(|v| self.vector_home(v));
        self.displace_with(&registers, &all.words);
        for _ in all.behind_first() {
            self.fuse();
        }
        let [t0, ..] = self.vector_scratch();
        // The words are worked on in their homes, which are free now. `can_be_together` has asked for them.
        let words = homes.map(|home| home.unwrap_or(t0));
        let mut state = STATE;

        let base = self.read(all.base, NEXT);
        self.asm.lea(Width::B64, NEXT, Mem::at(base, all.constants));
        self.asm.lea(Width::B64, RAX, Mem::at(NEXT, ALL));
        self.asm.store(Width::B64, end(), RAX);
        for (n, &sums) in all.sums.iter().enumerate() {
            let sums = self.vector_read(sums, t0);
            self.asm.vector_store_all(sum(2 * n), sums);
        }
        for (&half, register) in all.state.iter().zip(state) {
            self.half_to(register, half);
        }
        let [_, b, c, ..] = state;
        let mut differ = [DIFFER, RDX];
        self.asm.mov(Width::B64, DIFFER, b);
        self.asm.alu(Width::B64, Alu::Xor, DIFFER, c);

        let start = self.asm.position();
        for pair in 0..8 {
            for round in [2 * pair, 2 * pair + 1] {
                self.round_of_sha2(Width::B64, &mut state, &mut differ, sum(round));
            }
            self.next_words(words, pair);
            let constants = Mem::at(NEXT, 16 * pair as i32);
            self.asm.vector(VPADDQ, t0, words[pair], constants);
            self.asm.vector_store_all(sum(2 * pair), t0);
        }
        self.asm.alu_imm(Width::B64, Alu::Add, NEXT, TURN);
        self.asm.alu(Width::B64, Alu::Cmp, NEXT, end());
        let again = self.asm.jump_if(Cc::Ne);
        self.asm.aim(again, start);
        for round in 64..80 {
            self.round_of_sha2(Width::B64, &mut state, &mut differ, sum(round));
            if (72..76).contains(&round) {
                let [a, .., e, _, _, _] = state;
                for (is_e, register) in [(false, a), (true, e)] {
                    let to = earlier(is_e, round as i32);
                    self.asm.store(Width::B64, to, register);
                }
            }
        }

        // Nothing of the ARM side has changed so far.
        for &v in &all.words {
            self.vector_came_home(v);
        }
        for (v, &halves) in (0..).map(V).zip(&all.to) {
            if all.written >> v.0 & 1 != 0 && !all.words.contains(&v) {
                self.make(v, halves, words);
            }
        }
        let (sub, by) = (all.moved < 0, all.moved.abs());
        self.add_constant(Width::B64, sub, false, all.base, all.base, by);
        self.put_back();
    }

    /// `to` = a half of a vector register.
    fn half_to(&mut self, to: Gpr, half: u8) {
        let (v, high) = (V(half / 2), half % 2 != 0);
        match self.vector_home(v) {
            Some(home) if high => self.asm.high_half(to, home),
            Some(home) => self.asm.low_half(to, home),
            None => {
                let slot = above(Self::vector_slot(v), 8 * i32::from(high));
                self.asm.mov(Width::B64, to, slot);
            }
        }
    }

    /// The first two of the last 16 words give way to the next two.
    fn next_words(&mut self, words: [Xmm; 8], pair: usize) {
        let [t0, t1, _] = self.vector_scratch();
        let word = |n: usize| words[(pair + n) % 8];
        let to = word(0);
        self.asm.vector_imm(VPALIGNR, t0, word(1), to, 8);
        self.sigma(Size::D, [1, 8, 7]);
        self.asm.vector(VPADDQ, to, to, t1);
        self.asm.vector_imm(VPALIGNR, t0, word(5), word(4), 8);
        self.asm.vector(VPADDQ, to, to, t0);
        self.asm.vector_copy(t0, word(7));
        self.sigma(Size::D, [19, 61, 6]);
        self.asm.vector(VPADDQ, to, to, t1);
    }

    /// The register = what the last rounds have left. `words` has the last 16.
    fn make(&mut self, v: V, halves: [Half; 2], words: [Xmm; 8]) {
        let [t0, ..] = self.vector_scratch();
        let to = self.vector_dest(v, t0);
        if let [Half::Word(a), Half::Word(b)] = halves {
            let from = |n: u8| words[usize::from(n) % 16 / 2];
            // Each half is two of the instruction's four parts.
            let part = |n: u8| if n % 2 == 0 { 0b0100 } else { 0b1110 };
            let parts = part(a) | part(b) << 4;
            self.asm.vector_imm(VSHUFPS, to, from(a), from(b), parts);
        } else {
            let [low, high] = halves;
            let low = self.left_by_rounds(low);
            self.asm.low_from(to, low);
            let high = self.left_by_rounds(high);
            self.asm.insert_high(to, high);
        }
        self.vector_write(v, to);
    }

    /// Where a half is that is no word. Changes `rax`.
    fn left_by_rounds(&mut self, half: Half) -> Rm {
        let state = |e: bool, round: i32| match round {
            76.. => Rm::Reg(STATE[usize::from(e) * 4 + (79 - round) as usize]),
            _ => Rm::Mem(earlier(e, round)),
        };
        match half {
            Half::Sum(n) => Rm::Mem(sum(n.into())),
            Half::A(n) => state(false, n.into()),
            Half::E(n) => state(true, n.into()),
            // What went to E without D, which was A four rounds before.
            Half::First(n) => {
                let round = i32::from(n);
                self.asm.mov(Width::B64, RAX, state(true, round));
                let d = state(false, round - 4);
                self.asm.alu(Width::B64, Alu::Sub, RAX, d);
                Rm::Reg(RAX)
            }
            Half::Word(_)
            | Half::Old(_)
            | Half::Olds(..)
            | Half::Begun(_)
            | Half::Constant(_)
            | Half::Fed(_) => {
                debug_assert!(
                    false,
                    "no rounds are found that leave {half:?} beside another"
                );
                Rm::Reg(RAX)
            }
        }
    }
}
