//! The AES engine of QEMU's `vmapple` board, as macOS uses it: what its registers say, which commands it takes, and what they do.
//!
//! macOS gives the engine thousands of small commands while it starts, with 40 accesses each. An access that leaves the virtual machine
//! takes longer than all the rest, so the monitor answers the engine itself. [`Engine`] is pure logic: it takes the accesses, and says what
//! is to be done about each. [`cipher`] does the one thing that takes time.
//!
//! It knows only the forms that macOS uses, all in cipher block chaining: AES-256 by a key that the machine has and ARM code can only name, and AES-128 by
//! a key that comes with the command. Whatever else
//! it is asked, [`Engine`] first tells what QEMU's own engine has to be told so that it is where this one is ([`Handed`]), and from then on
//! every access is QEMU's. So nothing is done differently from QEMU, only sooner.
//!
//! What the registers do was learnt from outside: by an ARM program that uses QEMU's engine (`engine` in `bare`'s cases), and from what
//! macOS writes.
#![no_std]
#[cfg(test)]
extern crate std;

pub mod cipher;
#[cfg(test)]
mod tests;

use cipher::{BLOCK, Schedule};

/// Where registers are, from the engine's address on.
mod at {
    pub(super) const CONTROL: u32 = 0x08;
    pub(super) const VERSION: u32 = 0x0c;
    pub(super) const STATUS: u32 = 0x18;
    pub(super) const MASK: u32 = 0x1c;
    pub(super) const LEVEL: u32 = 0x20;
    pub(super) const STATE: u32 = 0x24;
    pub(super) const FLAG: u32 = 0x30;
    pub(super) const QUEUE: u32 = 0x200;
}
/// Bytes of its registers.
pub const LEN: u64 = 0x4000;

const VERSION: u32 = 0x3f80;
/// Nothing is left in the queue.
const IDLE: u32 = 2;
/// In the status: a command that asked for an interrupt is done.
const DONE: u32 = 0x20;
const BEGIN: u32 = 1;
const END: u32 = 2;

/// Words of the queue. A key: the bits below say which, and which way.
const KEY: u32 = 0x1081_0000;
/// A key of 128 bits that is in the four words behind.
const GIVEN: u32 = 0x1001_0000;
const NAME: u32 = 24;
const NAMES: u32 = 7 << NAME;
const ENCRYPTS: u32 = 1 << 20;
const CHAIN: u32 = 0x2000_0000;
const DATA: u32 = 0x5000_0000;
const STORE: u32 = 0x6000_0000;
const FLAG: u32 = 0x8000_0000;
const INTERRUPTS: u32 = 1 << 27;

/// The longest data that is done here, as others wait for it.
const MOST: u32 = 16 << 10;
/// Words of the longest command.
const WORDS: usize = 5;
/// Keys that a machine can have.
pub const KEYS: usize = 4;

/// A key of the machine's, both ways.
pub struct Key {
    name: u32,
    encrypts: Schedule,
    decrypts: Schedule,
}

impl Key {
    pub fn new(name: u32, key: &[u8; 32]) -> Key {
        Key {
            name,
            encrypts: Schedule::to_encrypt(key),
            decrypts: Schedule::to_encrypt(key).turned(),
        }
    }
}

/// What a command does to memory, at ARM-physical addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    /// Data goes from one place to another, by this key: its place among the machine's, or [`KEYS`] for the one that came with a command.
    Cipher {
        key: usize,
        encrypts: bool,
        chain: [u8; BLOCK],
        from: u64,
        to: u64,
        len: u32,
    },
    /// These bytes are written.
    Store { chain: [u8; BLOCK], to: u64 },
}

/// What an access was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Done {
    /// A read of this, or a write with nothing left to do.
    Here(u32),
    /// The interrupt's line is this now.
    Line(bool),
    /// It is QEMU's: do the writes of [`Engine::hand_over`] if there are any, and then this one.
    Passed,
}

pub struct Engine {
    keys: [Option<Key>; KEYS],
    /// QEMU has the engine.
    passes: bool,
    status: u32,
    mask: u32,
    /// The word of the last flag, and that of the key, with its place in `keys`.
    flag: u32,
    key: Option<(u32, usize)>,
    /// The last key that came with a command, its words and what it makes of data that goes the way its command said.
    given: Option<([u32; 4], Schedule)>,
    /// What each part of the data begins with, until the next is given.
    chain: Option<[u32; 4]>,
    job: Option<Job>,
    /// A command of which not all words have come.
    words: [u32; WORDS],
    held: usize,
    refused: Option<(u32, Why)>,
}

/// Why a command is QEMU's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// It begins with a word that is unknown here.
    Word,
    /// It names a key that isn't the machine's.
    Name,
    /// There was no key or no beginning before the data, or no beginning to store.
    Early,
    /// The data is empty, longer than is done here, or of no whole blocks.
    Length(u32),
    /// The data goes to where it partly is.
    Over,
    /// Not all of it is in the RAM.
    Place,
}

/// An engine that stands still, for a machine that is saved, with no job left. The keys are the machine's, and not in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// It is QEMU's, and all else here is 0.
    pub passes: bool,
    pub status: u32,
    pub mask: u32,
    pub flag: u32,
    /// The word of the queue that chose the key.
    pub key: Option<u32>,
    /// The key itself, if it came with that word, and else zeros.
    pub given: [u32; 4],
    pub chain: Option<[u32; 4]>,
    /// The first words of a command, and how many.
    pub words: [u32; WORDS],
    pub held: usize,
}

/// Writes to QEMU's engine that bring it to where this one was, and the interrupt's line, which this one has let go, with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handed {
    writes: [(u32, u32); 20],
    len: usize,
}

impl Handed {
    fn put(&mut self, at: u32, value: u32) {
        self.writes[self.len] = (at, value);
        self.len += 1;
    }
    /// Offsets of registers and what goes there, in this order.
    pub fn writes(&self) -> &[(u32, u32)] {
        &self.writes[..self.len]
    }
}

impl Engine {
    /// As QEMU's is after a reset. With no key it is QEMU's from the start.
    pub fn new(keys: [Option<Key>; KEYS]) -> Engine {
        Engine {
            passes: keys.iter().all(Option::is_none),
            keys,
            status: 0,
            mask: 0,
            flag: 0,
            key: None,
            given: None,
            chain: None,
            job: None,
            words: [0; WORDS],
            held: 0,
            refused: None,
        }
    }

    /// `None`: there is a job, which has to be done first.
    pub fn state(&self) -> Option<State> {
        let mut words = self.words;
        words[self.held..].fill(0);
        match (&self.job, self.passes) {
            (Some(_), _) => None,
            (None, true) => Some(State {
                passes: true,
                ..State::default()
            }),
            (None, false) => Some(State {
                passes: false,
                status: self.status,
                mask: self.mask,
                flag: self.flag,
                key: self.key.map(|(word, _)| word),
                given: match (&self.given, self.key) {
                    (Some((words, _)), Some((_, KEYS))) => *words,
                    _ => [0; 4],
                },
                chain: self.chain,
                words,
                held: self.held,
            }),
        }
    }

    /// Goes on from there, as a new engine. `false`: no engine with these keys can have come there, and this one hasn't changed.
    pub fn set_state(&mut self, state: &State) -> bool {
        if state.passes {
            let is_all = *state
                == State {
                    passes: true,
                    ..State::default()
                };
            self.passes |= is_all;
            return is_all;
        }
        let rest = state.words.get(state.held..);
        let held = rest.is_some_and(|rest| rest.iter().all(|&word| word == 0))
            && (state.held == 0 || state.held < length(state.words[0]));
        let is_named = |word: u32| length(word) == 1 && word >> 28 == KEY >> 28;
        let key = match state.key {
            Some(word) if is_given(word) => Some((word, KEYS)),
            _ if state.given != [0; 4] => return false,
            None => None,
            Some(word) => match self.named(word).filter(|_| is_named(word)) {
                Some(place) => Some((word, place)),
                None => return false,
            },
        };
        let flag = state.flag == 0 || length(state.flag) == 1 && state.flag >> 28 == FLAG >> 28;
        if self.passes || !held || !flag || state.status & !DONE != 0 {
            return false;
        }
        *self = Engine {
            keys: core::mem::take(&mut self.keys),
            passes: false,
            status: state.status,
            mask: state.mask,
            flag: state.flag,
            key,
            given: key
                .filter(|&(_, place)| place == KEYS)
                .map(|(word, _)| (state.given, given(word, state.given))),
            chain: state.chain,
            job: None,
            words: state.words,
            held: state.held,
            refused: None,
        };
        true
    }

    /// Whether it is QEMU's. It is so for good.
    pub fn passes(&self) -> bool {
        self.passes
    }

    /// What a command has left to do. It comes before the next access, whoever has that.
    pub fn job(&mut self) -> Option<Job> {
        self.job.take()
    }

    pub fn has_job(&self) -> bool {
        self.job.is_some()
    }

    /// The schedule for a [`Job::Cipher`].
    pub fn schedule(&self, key: usize, encrypts: bool) -> Option<&Schedule> {
        if key == KEYS {
            return self.given.as_ref().map(|(_, schedule)| schedule);
        }
        let key = self.keys.get(key)?.as_ref()?;
        Some(if encrypts {
            &key.encrypts
        } else {
            &key.decrypts
        })
    }

    fn line(&self) -> bool {
        self.status & self.mask != 0
    }

    /// Reads `bytes` at a register.
    pub fn read(&mut self, register: u32, bytes: usize) -> Done {
        if self.passes || bytes != 4 {
            return Done::Passed;
        }
        Done::Here(match register {
            at::VERSION => VERSION,
            at::STATUS => self.status,
            at::MASK => self.mask,
            at::STATE => IDLE,
            at::FLAG => self.flag & 0xff,
            at::CONTROL | at::LEVEL => 0,
            _ => return Done::Passed,
        })
    }

    /// The first word of the command by which it became QEMU's, and what was wrong with it. `None`: it was something else.
    pub fn refused(&self) -> Option<(u32, Why)> {
        self.refused
    }

    /// Whether [`Engine::write`] of this leaves the interrupt's line as it is, and nothing to do: so for most.
    pub fn is_quick(&self, register: u32, value: u32) -> bool {
        let is_same = |status: u32, mask: u32| (status & mask != 0) == self.line();
        match register {
            at::CONTROL | at::LEVEL => true,
            at::STATUS => is_same(self.status & !value, self.mask),
            at::MASK => is_same(self.status, value),
            at::QUEUE => {
                let first = if self.held == 0 { value } else { self.words[0] };
                match length(first) {
                    0 => false,
                    len if self.held + 1 < len => true,
                    _ if first >> 28 == KEY >> 28 => is_given(first) || self.named(first).is_some(),
                    _ if first >> 28 == FLAG >> 28 => is_same(self.raised_by(first), self.mask),
                    _ => first == CHAIN,
                }
            }
            _ => false,
        }
    }

    /// Writes `bytes` to a register. `is_ram` says of a place and a length whether all of it is memory.
    pub fn write(
        &mut self,
        register: u32,
        bytes: usize,
        value: u32,
        is_ram: impl Fn(u64, u64) -> bool,
    ) -> Done {
        if self.passes || bytes != 4 {
            return Done::Passed;
        }
        let before = self.line();
        match register {
            // It takes commands before the one and after the other as well.
            at::CONTROL if value == BEGIN || value == END => {}
            at::STATUS => self.status &= !value,
            at::MASK => self.mask = value,
            at::LEVEL => {}
            at::QUEUE => {
                if let Err(why) = self.command(value, is_ram) {
                    // Of a command alone what it is: what follows may be a key.
                    let first = if self.held == 0 { value } else { self.words[0] };
                    self.refused = Some((first, why));
                    return Done::Passed;
                }
            }
            _ => return Done::Passed,
        }
        let line = self.line();
        if line == before {
            Done::Here(0)
        } else {
            Done::Line(line)
        }
    }

    /// The status behind a flag.
    fn raised_by(&self, flag: u32) -> u32 {
        self.status | if flag & INTERRUPTS != 0 { DONE } else { 0 }
    }

    /// Which key a command asks for.
    fn named(&self, command: u32) -> Option<usize> {
        let name = (command & NAMES) >> NAME;
        let is_it = |key: &Option<Key>| key.as_ref().is_some_and(|key| key.name == name);
        self.keys.iter().position(is_it)
    }

    /// The next word of the queue. The error: it is of a command that this doesn't know, and nothing has changed.
    fn command(&mut self, word: u32, is_ram: impl Fn(u64, u64) -> bool) -> Result<(), Why> {
        let mut words = self.words;
        words[self.held] = word;
        let [first, rest @ ..] = words;
        let len = length(first);
        if len == 0 {
            return Err(Why::Word);
        }
        if self.held + 1 < len {
            self.words = words;
            self.held += 1;
            return Ok(());
        }
        let place = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
        match first >> 28 {
            1 => {
                let key = if is_given(first) {
                    self.given = Some((rest, given(first, rest)));
                    KEYS
                } else {
                    self.named(first).ok_or(Why::Name)?
                };
                self.key = Some((first, key));
            }
            2 => self.chain = Some(rest),
            5 => {
                let len = first & 0xff_ffff;
                let [high, from, to, _] = rest;
                let (from, to) = (place(high >> 16, from), place(high & 0xffff, to));
                let apart = from.abs_diff(to) >= u64::from(len);
                let (Some((word, key)), Some(chain)) = (self.key, self.chain) else {
                    return Err(Why::Early);
                };
                if len == 0 || len > MOST || !(len as usize).is_multiple_of(BLOCK) {
                    return Err(Why::Length(len));
                }
                if !(apart || from == to) {
                    return Err(Why::Over);
                }
                if !is_ram(from, len.into()) || !is_ram(to, len.into()) {
                    return Err(Why::Place);
                }
                self.job = Some(Job::Cipher {
                    key,
                    encrypts: word & ENCRYPTS != 0,
                    chain: bytes(chain),
                    from,
                    to,
                    len,
                });
            }
            6 => {
                let to = place(first & 0xf, rest[0]);
                let chain = self.chain.ok_or(Why::Early)?;
                if !is_ram(to, BLOCK as u64) {
                    return Err(Why::Place);
                }
                self.job = Some(Job::Store {
                    chain: bytes(chain),
                    to,
                });
            }
            _ => {
                self.flag = first;
                self.status = self.raised_by(first);
            }
        }
        self.held = 0;
        Ok(())
    }

    /// Gives the engine to QEMU for good. The line has to be low from this side first.
    pub fn hand_over(&mut self) -> Handed {
        let mut handed = Handed::default();
        if self.passes {
            return handed;
        }
        self.passes = true;
        if let Some((word, key)) = self.key {
            handed.put(at::QUEUE, word);
            let given = self.given.as_ref().filter(|_| key == KEYS);
            for &word in given.iter().flat_map(|(words, _)| words) {
                handed.put(at::QUEUE, word);
            }
        }
        if let Some(chain) = self.chain {
            handed.put(at::QUEUE, CHAIN);
            for word in chain {
                handed.put(at::QUEUE, word);
            }
        }
        // One that raised its interrupt and was the last, and one that was the last. Both are only words to QEMU.
        if self.status != 0 {
            handed.put(at::QUEUE, FLAG | INTERRUPTS);
        }
        if self.flag != 0 {
            handed.put(at::QUEUE, FLAG | self.flag & 0xff);
        }
        handed.put(at::MASK, self.mask);
        for &word in &self.words[..self.held] {
            handed.put(at::QUEUE, word);
        }
        handed
    }
}

/// The words of a command that begins so. 0: of none that is known here.
fn length(first: u32) -> usize {
    match first {
        _ if first & !(NAMES | ENCRYPTS) == KEY => 1,
        _ if is_given(first) => 5,
        CHAIN => 5,
        _ if first & 0xff00_0000 == DATA => 4,
        _ if first & 0xffff_fff0 == STORE => 2,
        _ if first & !(INTERRUPTS | 0x1ff) == FLAG => 1,
        _ => 0,
    }
}

fn is_given(first: u32) -> bool {
    first & !ENCRYPTS == GIVEN
}

/// What a key that comes with its command makes of the data.
fn given(first: u32, key: [u32; 4]) -> Schedule {
    let schedule = Schedule::to_encrypt_short(&bytes(key));
    if first & ENCRYPTS != 0 {
        schedule
    } else {
        schedule.turned()
    }
}

fn bytes(words: [u32; 4]) -> [u8; BLOCK] {
    let mut all = [0; BLOCK];
    for (to, word) in all.as_chunks_mut().0.iter_mut().zip(words) {
        *to = word.to_le_bytes();
    }
    all
}
