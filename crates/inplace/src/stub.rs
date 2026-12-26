//! A few words that do one instruction in another place, and the way out of the middle of them.

use a64::{Mask, Reg, SysReg, V};

use crate::asm;

/// As many words as a stub may have. Few stubs are made twice, so what counts is how long it takes to make one.
const WORDS: usize = 24;

/// The save area, one for each vCPU, at an address `ADRP` reaches from its stubs: offsets into it.
pub mod save {
    /// Its size and alignment: a page, so that `ADRP` alone gives the address.
    pub const BYTES: usize = 4096;
    /// General registers that a stub has borrowed, but for the first, which is in TPIDR_EL0.
    pub const GENERAL: usize = 0;
    /// The guest's TPIDR_EL0, with [`Thread::Memory`](crate::Thread::Memory).
    pub const THREAD: usize = 32;
    /// Vector registers that a stub has borrowed.
    pub const VECTOR: usize = 64;
}

/// Where the state is while the CPU is before a word of a stub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// Nothing of the guest's has changed but what the stub has borrowed.
    Before,
    /// The same, and this register holds the guest's NZCV.
    BeforeFlags(Reg),
    /// A store-exclusive has written this register: 0 where it has stored, which is all that counts;
    /// otherwise as `Before`.
    Tried(Reg),
    /// Something has changed: the rest has to be done. It can't fault.
    After,
    /// All is done, and this word asks the host whether an interrupt goes in.
    Asks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fixup {
    None,
    /// `ADRP` of the save area.
    Save,
    /// The branch back.
    Back,
}

#[derive(Clone, Copy, Debug)]
struct Word {
    word: u32,
    at: At,
    fixup: Fixup,
    away: Away,
}

/// How many of the borrowed registers are away from their places: general ones in the lower half, vectors above.
#[derive(Clone, Copy, Debug)]
struct Away(u8);

impl Away {
    fn new(general: u8, vector: u8) -> Away {
        Away(general | vector << 4)
    }

    fn general(self) -> usize {
        usize::from(self.0 & 15)
    }

    fn vector(self) -> usize {
        usize::from(self.0 >> 4)
    }
}

const _: () = assert!(size_of::<Word>() == 8);

const EMPTY: Word = Word {
    word: asm::NOP,
    at: At::Before,
    fixup: Fixup::None,
    away: Away(0),
};

/// Most general registers that a stub borrows. With an even number `STP` and `LDP` do.
const GENERAL: usize = 4;
/// Most vector registers.
const VECTOR: usize = 4;

/// Words that do one instruction, without an address in them but by [`Stub::word`].
#[derive(Clone, Debug)]
pub struct Stub {
    words: [Word; WORDS],
    len: usize,
    general: [Reg; GENERAL],
    generals: usize,
    vector: [V; VECTOR],
    vectors: usize,
}

/// Where a stub and what it reaches are.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    /// The address of its first word.
    pub at: u64,
    /// Where it goes at its end: behind the instruction.
    pub back: u64,
    /// The address of the save area, a multiple of [`save::BYTES`].
    pub save: u64,
}

/// The way from the middle of a stub to a state the guest may see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Way {
    /// To the state before the instruction, once the borrowed registers are back. The PC is the
    /// instruction's.
    Back(Restore),
    /// To the state behind it: the words from here to one that [`Stub::goes_back`] must be done, with
    /// nothing in between. They can't fault, and end soon.
    Finish,
    /// The instruction is done, and has let interrupts in while one waits. The PC is the next instruction's.
    Asks,
}

/// Which registers are elsewhere, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restore {
    general: [Reg; GENERAL],
    generals: usize,
    vector: [V; VECTOR],
    vectors: usize,
    flags: Option<Reg>,
}

impl Restore {
    /// The register whose value is in TPIDR_EL0.
    #[must_use]
    pub fn first(&self) -> Option<Reg> {
        self.general().first().copied()
    }

    /// The registers in the save area from [`save::GENERAL`] on, 8 bytes each.
    #[must_use]
    pub fn others(&self) -> &[Reg] {
        self.general().get(1..).unwrap_or_default()
    }

    /// The registers in the save area from [`save::VECTOR`] on, 16 bytes each.
    #[must_use]
    pub fn vectors(&self) -> &[V] {
        self.vector.get(..self.vectors).unwrap_or_default()
    }

    /// The register that holds the guest's NZCV, as `MRS` gives it: to be read first.
    #[must_use]
    pub fn flags(&self) -> Option<Reg> {
        self.flags
    }

    fn general(&self) -> &[Reg] {
        self.general.get(..self.generals).unwrap_or_default()
    }
}

impl Stub {
    /// How many words it has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Never: a stub has at least the branch at its end.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Its word number `index` for this place. `None`: the place is too far from what it reaches, or
    /// there is no such word.
    #[must_use]
    pub fn word(&self, index: usize, place: &Place) -> Option<u32> {
        let word = self.words.get(..self.len)?.get(index)?;
        let at = place.at.wrapping_add(4 * index as u64);
        match word.fixup {
            Fixup::None => Some(word.word),
            Fixup::Save => asm::adrp(Reg(word.word as u8), at, place.save),
            Fixup::Back => asm::branch(place.back.wrapping_sub(at) as i64),
        }
    }

    /// Whether the word `index` is a branch back to the guest's code. Whoever finishes a stub apart from
    /// it ([`Way::Finish`]) puts a trap there.
    #[must_use]
    pub fn goes_back(&self, index: usize) -> bool {
        let words = self.words.get(..self.len).unwrap_or_default();
        words
            .get(index)
            .is_some_and(|word| word.fixup == Fixup::Back)
    }

    /// How to leave it when the CPU has stopped before the word `index`. `register` gives a general
    /// register's value there.
    ///
    /// `None`: there is no such word.
    #[must_use]
    pub fn leave(&self, index: usize, register: impl FnOnce(Reg) -> u64) -> Option<Way> {
        let word = self.words.get(..self.len)?.get(index)?;
        let flags = match word.at {
            At::After => return Some(Way::Finish),
            At::Asks => return Some(Way::Asks),
            At::Tried(status) if register(status) as u32 == 0 => return Some(Way::Finish),
            At::Before | At::Tried(_) => None,
            At::BeforeFlags(at) => Some(at),
        };
        Some(Way::Back(Restore {
            general: self.general,
            generals: word.away.general(),
            vector: self.vector,
            vectors: word.away.vector(),
            flags,
        }))
    }

    /// Whether nothing of the guest's has changed before the word `index`, whatever is in the
    /// registers. For the tests: only such a word may touch the guest's memory.
    #[cfg(test)]
    pub(crate) fn untouched(&self, index: usize) -> bool {
        matches!(self.words[index].at, At::Before | At::BeforeFlags(_))
    }
}

/// Puts a stub together.
pub(crate) struct Builder {
    stub: Stub,
    /// How many borrowed registers are away now.
    general: u8,
    vector: u8,
}

/// Registers in the order they are borrowed.
const LENT: [u8; 18] = [16, 17, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0];

impl Builder {
    /// Begins a stub that borrows registers which `taken` does not name, and saves them.
    pub(crate) fn new(taken: Mask, generals: usize, vectors: usize) -> Builder {
        assert!(
            generals <= GENERAL && vectors <= VECTOR && (vectors == 0 || generals > 0),
            "a stub borrows more than there is room for"
        );
        let mut general = [Reg::ZR; GENERAL];
        let free = LENT.iter().filter(|&&n| taken.x >> n & 1 == 0);
        for (to, &n) in general.iter_mut().zip(free) {
            *to = Reg(n);
        }
        let mut vector = [V(0); VECTOR];
        let free = (0..32).rev().filter(|&n| taken.v >> n & 1 == 0);
        for (to, n) in vector.iter_mut().zip(free) {
            *to = V(n);
        }
        let mut builder = Builder {
            stub: Stub {
                words: [EMPTY; WORDS],
                len: 0,
                general,
                generals,
                vector,
                vectors,
            },
            general: 0,
            vector: 0,
        };
        builder.save();
        builder
    }

    /// Begins a stub that keeps the value of `register`, which it is to change, only for as long as it may
    /// have to go back: until [`Builder::keep`].
    pub(crate) fn holding(register: Reg) -> Builder {
        let mut builder = Builder::new(Mask::default(), 0, 0);
        builder.stub.general[0] = register;
        builder.stub.generals = 1;
        builder.push(At::Before, asm::msr(SysReg::TPIDR_EL0, register));
        builder.general = 1;
        builder
    }

    /// The registers have what they are to have.
    pub(crate) fn keep(&mut self) {
        (self.general, self.vector) = (0, 0);
    }

    /// A borrowed general register.
    pub(crate) fn x(&self, n: usize) -> Reg {
        assert!(n < self.stub.generals, "a register that is not borrowed");
        self.stub.general[n]
    }

    /// A borrowed vector register.
    pub(crate) fn v(&self, n: usize) -> V {
        assert!(n < self.stub.vectors, "a register that is not borrowed");
        self.stub.vector[n]
    }

    /// The number of the next word.
    pub(crate) fn here(&self) -> i32 {
        self.stub.len as i32
    }

    /// Whether the save area is used, so that the first register holds its address.
    fn in_memory(&self) -> bool {
        self.stub.generals > 1 || self.stub.vectors > 0
    }

    pub(crate) fn push(&mut self, at: At, word: u32) {
        self.put(at, word, Fixup::None);
    }

    /// `ADRP rd` of the save area.
    pub(crate) fn save_area(&mut self, at: At, rd: Reg) {
        self.put(at, rd.0.into(), Fixup::Save);
    }

    fn put(&mut self, at: At, word: u32, fixup: Fixup) {
        self.stub.words[self.stub.len] = Word {
            word,
            at,
            fixup,
            away: Away::new(self.general, self.vector),
        };
        self.stub.len += 1;
    }

    fn save(&mut self) {
        if self.stub.generals == 0 {
            return;
        }
        let first = self.x(0);
        self.push(At::Before, asm::msr(SysReg::TPIDR_EL0, first));
        self.general = 1;
        if self.in_memory() {
            self.save_area(At::Before, first);
        }
        self.each(false, At::Before);
    }

    /// Stores the borrowed registers but the first to the save area, or loads them.
    fn each(&mut self, load: bool, at: At) {
        let first = self.stub.general[0];
        let mut n = 1;
        while n < self.stub.generals {
            let offset = (save::GENERAL + 8 * (n - 1)) as u32;
            let pair = n + 1 < self.stub.generals;
            let word = if pair {
                asm::x_pair_at(load, self.x(n), self.x(n + 1), first, offset)
            } else {
                asm::x_at(load, self.x(n), first, offset)
            };
            self.push(at, word);
            n += 1 + usize::from(pair);
            self.general = n as u8;
        }
        for n in (0..self.stub.vectors).step_by(2) {
            // In pairs always: a register too many is stored and loaded, and stays what it was.
            let offset = (save::VECTOR + 16 * n) as u32;
            let (one, two) = (self.stub.vector[n], self.stub.vector[n + 1]);
            self.push(at, asm::q_pair_at(load, one, two, first, offset));
            self.vector = (n + 2).min(self.stub.vectors) as u8;
        }
    }

    /// Goes back, with no borrowed register away.
    pub(crate) fn back(&mut self) {
        assert!(self.general == 0 && self.vector == 0, "registers are away");
        self.put(At::After, 0, Fixup::Back);
    }

    /// Restores what was borrowed, with the address of the save area still in the first register.
    pub(crate) fn restore(&mut self, at: At) {
        self.each(true, at);
        self.push(at, asm::mrs(self.x(0), SysReg::TPIDR_EL0));
        self.keep();
    }

    /// Restores what was borrowed and goes back. From here on the instruction is done.
    pub(crate) fn finish(mut self) -> Stub {
        if self.stub.generals > 0 {
            if self.in_memory() {
                self.save_area(At::After, self.x(0));
            }
            self.restore(At::After);
        }
        self.back();
        self.stub
    }

    /// The stub, whose ways back are all there.
    pub(crate) fn done(self) -> Stub {
        self.stub
    }
}
