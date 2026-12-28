//! A few words that do one instruction in another place, or a loop of them, and the way out of the middle.

use a64::{Mask, Reg, SysReg, V};

use crate::asm;

/// As many words as the stub of one instruction may have. Few stubs are made twice, so what counts is how long it takes
/// to make one.
pub(crate) const WORDS: usize = 24;

/// The save area, one for each vCPU, at an address `ADRP` reaches from its stubs: offsets into it.
pub mod save {
    /// Its size and alignment: a page, so that `ADRP` alone gives the address.
    pub const BYTES: usize = 4096;
    /// General registers that a stub has borrowed, but for the first, which is in TPIDR_EL0.
    pub const GENERAL: usize = 0;
    /// The guest's TPIDR_EL0, with [`Thread::Memory`](crate::Thread::Memory).
    pub const THREAD: usize = 32;
    /// Where [`call`](crate::call) goes.
    pub const CALL: usize = 40;
    /// Vector registers that a stub has borrowed.
    pub const VECTOR: usize = 64;
}

/// Where the state is while the CPU is before a word of a stub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// The word's instruction has changed nothing of the guest's but what the stub has borrowed.
    Before,
    /// The same, and this register holds the guest's NZCV.
    BeforeFlags(Reg),
    /// A store-exclusive has written this register: 0 where it has stored, which is all that counts;
    /// otherwise as `Before`.
    Tried(Reg),
    /// Something has changed: the rest of the instruction has to be done. It can't fault.
    After,
    /// As `Before`, and this word asks the host whether an interrupt goes in.
    Asks,
    /// As `Before`, and this word loads through the [other view](crate::OTHER).
    Through,
    /// The same, and bit [`OTHER`](crate::OTHER) of this register is inverted.
    Turned(Reg),
    /// The word's instruction is done, but for this register, which has the bit inverted still.
    Behind(Reg),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fixup {
    None,
    /// `ADRP` of the save area.
    Save,
    /// The branch back.
    Back,
    /// `ADRP` of what is so far from the guest's instruction: the distance in bytes is above the register.
    Page,
}

#[derive(Clone, Copy, Debug)]
struct Word {
    word: u32,
    at: PackedAt,
    more: More,
    /// The guest's instruction that it is a part of, in words from the one that the stub is for: 0 up to the end of
    /// a stub's only one, and 1 behind that.
    of: i16,
}

const EMPTY: Word = Word {
    word: asm::NOP,
    at: PackedAt(0),
    more: More(0),
    of: 0,
};

const _: () = assert!(size_of::<Word>() == 8);

/// [`At`]: which one in the upper bits, and its register.
#[derive(Clone, Copy, Debug)]
struct PackedAt(u8);

impl PackedAt {
    fn new(at: At) -> PackedAt {
        PackedAt(match at {
            At::Before => 0,
            At::BeforeFlags(register) => 1 << 5 | register.0,
            At::Tried(register) => 2 << 5 | register.0,
            At::After => 3 << 5,
            At::Asks => 4 << 5,
            At::Through => 5 << 5,
            At::Turned(register) => 6 << 5 | register.0,
            At::Behind(register) => 7 << 5 | register.0,
        })
    }

    fn at(self) -> At {
        let register = Reg(self.0 & 31);
        match self.0 >> 5 {
            0 => At::Before,
            1 => At::BeforeFlags(register),
            2 => At::Tried(register),
            3 => At::After,
            4 => At::Asks,
            5 => At::Through,
            6 => At::Turned(register),
            _ => At::Behind(register),
        }
    }
}

/// How many of the borrowed registers are away from their places, general ones in bits 0 to 2 and vectors in 3 to 5, and
/// the word's [`Fixup`].
#[derive(Clone, Copy, Debug)]
struct More(u8);

impl More {
    fn new(general: u8, vector: u8, fixup: Fixup) -> More {
        More(general | vector << 3 | (fixup as u8) << 6)
    }

    fn general(self) -> usize {
        usize::from(self.0 & 7)
    }

    fn vector(self) -> usize {
        usize::from(self.0 >> 3 & 7)
    }

    fn fixup(self) -> Fixup {
        match self.0 >> 6 {
            0 => Fixup::None,
            1 => Fixup::Save,
            2 => Fixup::Back,
            _ => Fixup::Page,
        }
    }
}

/// Most general registers that a stub borrows. With an even number `STP` and `LDP` do.
const GENERAL: usize = 4;
/// Most vector registers.
const VECTOR: usize = 4;

/// Words that do one instruction, or a loop, without an address in them but by [`Stub::word`].
#[derive(Clone, Debug)]
pub struct Stub<const N: usize = WORDS> {
    words: [Word; N],
    len: usize,
    general: [Reg; GENERAL],
    generals: usize,
    vector: [V; VECTOR],
    vectors: usize,
    /// The words between the saving of what is borrowed and its restoring. None: they can't stand in another stub.
    body: Option<(u8, u8)>,
    is_loop: bool,
}

/// Where a stub and what it reaches are.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    /// The address of its first word.
    pub at: u64,
    /// That of the instruction that it is for, or of the first one of the loop.
    pub of: u64,
    /// The address of the save area, a multiple of [`save::BYTES`].
    pub save: u64,
}

/// The way from the middle of a stub to a state the guest may see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Way {
    /// To the state before an instruction, once the borrowed registers are back. It is so many words from the
    /// one that the stub is for: 0 is that one itself, not begun, and 1 the next one.
    Back(Restore, i64),
    /// The words from here to one that is an [end](Stub::ends) must be done, with nothing in between. They can't
    /// fault, and end soon. Before that word [`Stub::leave`] knows the way.
    Finish,
    /// The instruction is done, and has let interrupts in while one waits. The PC is the next instruction's, and all
    /// registers are there.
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
    turned: Option<Reg>,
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

    /// The register that has bit [`OTHER`](crate::OTHER) inverted. It is none of the borrowed ones.
    #[must_use]
    pub fn turned(&self) -> Option<Reg> {
        self.turned
    }

    fn general(&self) -> &[Reg] {
        self.general.get(..self.generals).unwrap_or_default()
    }
}

impl<const N: usize> Stub<N> {
    fn words(&self) -> &[Word] {
        self.words.get(..self.len).unwrap_or_default()
    }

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

    /// Whether it borrows registers, which takes longer than most instructions.
    #[must_use]
    pub fn borrows(&self) -> bool {
        self.generals != 0
    }

    /// Whether it is for more than one instruction.
    #[must_use]
    pub fn is_loop(&self) -> bool {
        self.is_loop
    }

    pub(crate) fn borrowed(&self) -> (usize, usize) {
        (self.generals, self.vectors)
    }

    /// Its word number `index` for this place. `None`: the place is too far from what it reaches, or
    /// there is no such word.
    #[must_use]
    pub fn word(&self, index: usize, place: &Place) -> Option<u32> {
        let word = self.words().get(index)?;
        let at = place.at.wrapping_add(4 * index as u64);
        match word.more.fixup() {
            Fixup::None => Some(word.word),
            Fixup::Save => asm::adrp(Reg(word.word as u8), at, place.save),
            Fixup::Back => {
                let to = place.of.wrapping_add_signed(4 * i64::from(word.of));
                asm::branch(to.wrapping_sub(at) as i64)
            }
            Fixup::Page => {
                let off = i64::from(word.word as i32 >> 5);
                asm::adrp(
                    Reg(word.word as u8 & 31),
                    at,
                    place.of.wrapping_add_signed(off),
                )
            }
        }
    }

    /// Whether the word `index` is behind the instruction that the word `from` belongs to. Whoever finishes that
    /// instruction apart from the stub ([`Way::Finish`]) puts a trap there.
    #[must_use]
    pub fn ends(&self, from: usize, index: usize) -> bool {
        let of = |index: usize| self.words().get(index).map(|word| word.of);
        of(from) != of(index)
    }

    /// Whether the word `index` loads through the [other view](crate::OTHER): an address that it faults at is the guest's
    /// with that bit inverted.
    #[must_use]
    pub fn goes_through(&self, index: usize) -> bool {
        let word = self.words().get(index);
        word.is_some_and(|word| matches!(word.at.at(), At::Through | At::Turned(_)))
    }

    /// How to leave it when the CPU has stopped before the word `index`. `register` gives a general
    /// register's value there.
    ///
    /// `None`: there is no such word.
    #[must_use]
    pub fn leave(&self, index: usize, register: impl FnOnce(Reg) -> u64) -> Option<Way> {
        let word = self.words().get(index)?;
        let (flags, turned, of) = match word.at.at() {
            At::After => return Some(Way::Finish),
            At::Asks => return Some(Way::Asks),
            At::Tried(status) if register(status) as u32 == 0 => return Some(Way::Finish),
            At::Before | At::Tried(_) | At::Through => (None, None, word.of),
            At::BeforeFlags(at) => (Some(at), None, word.of),
            At::Turned(at) => (None, Some(at), word.of),
            At::Behind(at) => (None, Some(at), word.of + 1),
        };
        let restore = Restore {
            general: self.general,
            generals: word.more.general(),
            vector: self.vector,
            vectors: word.more.vector(),
            flags,
            turned,
        };
        Some(Way::Back(restore, of.into()))
    }

    /// The same one with room for more words, or `None` if they don't fit.
    #[must_use]
    pub fn widened<const M: usize>(&self) -> Option<Stub<M>> {
        let mut words = [EMPTY; M];
        words.get_mut(..self.len)?.copy_from_slice(self.words());
        Some(Stub {
            words,
            len: self.len,
            general: self.general,
            generals: self.generals,
            vector: self.vector,
            vectors: self.vectors,
            body: self.body,
            is_loop: self.is_loop,
        })
    }

    /// Whether nothing of the guest's has changed before the word `index`, whatever is in the
    /// registers. For the tests: only such a word may touch the guest's memory.
    #[cfg(test)]
    pub(crate) fn untouched(&self, index: usize) -> bool {
        let word = self.words[index];
        word.of == 0
            && !matches!(
                word.at.at(),
                At::Tried(_) | At::After | At::Asks | At::Behind(_)
            )
    }
}

/// Puts a stub together.
pub(crate) struct Builder<const N: usize = WORDS> {
    stub: Stub<N>,
    /// How many borrowed registers are away now.
    general: u8,
    vector: u8,
    /// The instruction that the next word is a part of.
    of: i16,
    /// It has too many words.
    is_full: bool,
}

/// Registers in the order they are borrowed.
const LENT: [u8; 18] = [16, 17, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0];

/// Whether so many registers can be borrowed from code that uses `taken`.
pub(crate) fn has_free(taken: Mask, generals: usize, vectors: usize) -> bool {
    let general = LENT.iter().filter(|&&n| taken.x >> n & 1 == 0).count();
    // Those are borrowed in pairs.
    general >= generals && taken.v.count_zeros() as usize >= vectors.next_multiple_of(2)
}

impl<const N: usize> Builder<N> {
    /// Begins a stub that borrows registers which `taken` does not name, and saves them.
    pub(crate) fn new(taken: Mask, generals: usize, vectors: usize) -> Builder<N> {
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
                words: [EMPTY; N],
                len: 0,
                general,
                generals,
                vector,
                vectors,
                body: None,
                is_loop: false,
            },
            general: 0,
            vector: 0,
            of: 0,
            is_full: false,
        };
        builder.save();
        builder.stub.body = Some((builder.stub.len as u8, 0));
        builder
    }

    /// Begins a stub that keeps the value of `register`, which it is to change, only for as long as it may
    /// have to go back: until [`Builder::keep`].
    pub(crate) fn holding(register: Reg) -> Builder<N> {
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

    /// `ADRP rd` of what is `off` bytes from the guest's instruction, less than 1 MiB.
    pub(crate) fn page_of(&mut self, at: At, rd: Reg, off: i32) {
        self.put(at, (off << 5) as u32 | u32::from(rd.0), Fixup::Page);
    }

    fn put(&mut self, at: At, word: u32, fixup: Fixup) {
        let Some(to) = self.stub.words.get_mut(self.stub.len) else {
            self.is_full = true;
            return;
        };
        *to = Word {
            word,
            at: PackedAt::new(at),
            more: More::new(self.general, self.vector, fixup),
            of: self.of,
        };
        self.stub.len += 1;
    }

    /// The next words are a part of this instruction, or behind the one before it.
    pub(crate) fn begin(&mut self, of: i16) {
        self.of = of;
    }

    /// Puts another word at `index`.
    pub(crate) fn replace(&mut self, index: usize, word: u32) {
        if let Some(to) = self.stub.words.get_mut(index) {
            to.word = word;
        }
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
        self.each(false);
    }

    /// Stores the borrowed registers but the first to the save area, or loads them.
    fn each(&mut self, load: bool) {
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
            self.push(At::Before, word);
            n += 1 + usize::from(pair);
            if !load {
                self.general = n as u8;
            }
        }
        for n in (0..self.stub.vectors).step_by(2) {
            // In pairs always: a register too many is stored and loaded, and stays what it was.
            let offset = (save::VECTOR + 16 * n) as u32;
            let (one, two) = (self.stub.vector[n], self.stub.vector[n + 1]);
            self.push(At::Before, asm::q_pair_at(load, one, two, first, offset));
            if !load {
                self.vector = (n + 2).min(self.stub.vectors) as u8;
            }
        }
    }

    /// Goes back behind the instruction, with no borrowed register away.
    pub(crate) fn back(&mut self) {
        assert!(self.general == 0 && self.vector == 0, "registers are away");
        let of = self.of;
        self.of = of.max(1);
        self.put(At::Before, 0, Fixup::Back);
        self.of = of;
    }

    /// Restores what was borrowed, with the address of the save area still in the first register. The instruction must
    /// be done: until the last of these words the state is the one behind it, with the registers away.
    pub(crate) fn restore(&mut self) {
        (self.general, self.vector) = (self.stub.generals as u8, self.stub.vectors as u8);
        self.each(true);
        self.push(At::Before, asm::mrs(self.x(0), SysReg::TPIDR_EL0));
        self.keep();
    }

    /// Restores what was borrowed and goes on in the guest's code at the instruction `of`.
    pub(crate) fn go(&mut self, of: i16) {
        self.of = of;
        if self.stub.generals > 0 {
            self.general = self.stub.generals as u8;
            self.vector = self.stub.vectors as u8;
            if self.in_memory() {
                self.save_area(At::Before, self.x(0));
            }
            self.restore();
        }
        self.put(At::Before, 0, Fixup::Back);
    }

    /// Restores what was borrowed and goes back. From here on the instruction is done.
    pub(crate) fn finish(mut self) -> Stub<N> {
        if let Some((_, to)) = &mut self.stub.body {
            *to = self.stub.len as u8;
        }
        self.go(1);
        assert!(!self.is_full, "a stub is too long");
        self.stub
    }

    /// The stub, whose ways back are all there.
    pub(crate) fn done(self) -> Stub<N> {
        assert!(!self.is_full, "a stub is too long");
        Stub {
            body: None,
            ..self.stub
        }
    }

    /// The stub of a loop, or `None` if it has too many words.
    pub(crate) fn into_loop(mut self) -> Option<Stub<N>> {
        self.stub.is_loop = true;
        (!self.is_full).then_some(self.stub)
    }

    /// Takes in the body of a stub for one instruction, which borrows a part of the same registers.
    /// False: it has none that can stand here.
    pub(crate) fn take_in(&mut self, one: &Stub, of: i16) -> bool {
        let Some((from, to)) = one.body else {
            return false;
        };
        let (from, to) = (usize::from(from), usize::from(to));
        debug_assert!(
            one.general[..one.generals] == self.stub.general[..one.generals]
                && one.vector[..one.vectors] == self.stub.vector[..one.vectors],
            "a stub has other registers than the loop it is in"
        );
        for (index, word) in one.words.iter().enumerate().take(to).skip(from) {
            if word.more.fixup() == Fixup::Back {
                self.of = of + 1;
                self.push(At::Before, asm::b((to - index) as i32));
            } else {
                self.of = of;
                self.put(word.at.at(), word.word, word.more.fixup());
            }
        }
        true
    }
}
