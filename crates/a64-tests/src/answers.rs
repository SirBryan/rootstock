//! What a chip answered to the cases, as a compact file.
//!
//! The file holds the changes each case made and none of its inputs, which [`Case::new`] makes
//! again. After the magic number and the version come the encodings, each with its name, how many
//! case numbers it has, a hash of its cases, and one answer for every number that has a case. All
//! numbers are little-endian.

use std::io::{self, Read};

use crate::case::{Case, Hash};
use crate::table::{Leaf, Table};
use crate::{Machine, Outcome, State, WINDOW_BYTES, Window};

/// The encodings that share a file of answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    /// Integers, branches and system instructions.
    Integer,
    /// Loads and stores, vector ones included.
    Memory,
    /// Scalar floating point.
    Float,
    /// Vectors, their scalar forms, and the cryptographic instructions.
    Vector,
}

impl Group {
    /// All of them.
    pub const ALL: [Group; 4] = [Group::Integer, Group::Memory, Group::Float, Group::Vector];

    /// The group an encoding is in.
    #[must_use]
    pub fn of(leaf: &Leaf) -> Group {
        match leaf.group.split_once('/') {
            Some(("ldst", _)) => Group::Memory,
            Some(("simd_dp", kind)) if kind.starts_with("float") => Group::Float,
            Some(("simd_dp", _)) => Group::Vector,
            _ => Group::Integer,
        }
    }

    /// The name of its file in `answers/`, without the ending.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Group::Integer => "integer",
            Group::Memory => "memory",
            Group::Float => "float",
            Group::Vector => "vector",
        }
    }
}

const MAGIC: &[u8; 8] = b"a64case1";

/// What a case's run changed, and how it ended.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Answer {
    /// How it ended.
    pub outcome: Outcome,
    /// The registers afterwards.
    pub state: State,
    /// The memory it changed: the offset in the window, then the bytes there now.
    pub stored: Vec<(u16, Vec<u8>)>,
}

/// The answers to one encoding's cases.
#[derive(Clone, Debug)]
pub struct Encoding {
    /// Its name in Arm's table.
    pub name: String,
    /// Its case numbers are those below this. Not all of them have a case.
    pub numbers: u32,
    /// A hash of its cases, which tells whether they are still made as they were.
    pub hash: u64,
    /// One for each case, in order.
    pub answers: Vec<Answer>,
}

/// The cases of an encoding among the first `numbers`, and a hash of them.
#[must_use]
pub fn cases(leaf: &Leaf, numbers: u32) -> (Vec<Case>, u64) {
    let cases: Vec<Case> = (0..numbers)
        .filter_map(|number| Case::new(leaf, number))
        .collect();
    let mut hash = Hash::default();
    cases.iter().for_each(|case| hash.add(case.hash()));
    (cases, hash.0)
}

/// The recording of a group: what an M3 answered.
#[must_use]
pub fn recording(group: Group) -> &'static [u8] {
    match group {
        Group::Integer => include_bytes!("../answers/integer.bin"),
        Group::Memory => include_bytes!("../answers/memory.bin"),
        Group::Float => include_bytes!("../answers/float.bin"),
        Group::Vector => include_bytes!("../answers/vector.bin"),
    }
}

/// Runs a case on a machine.
pub fn run(machine: &mut dyn Machine, case: &Case) -> Answer {
    let (mut state, mut memory) = (case.state, case.memory.clone());
    let mut window = Window {
        at: crate::WINDOW_AT,
        bytes: &mut memory,
    };
    let outcome = machine.run(&case.words, &mut state, &mut window);
    let mut stored: Vec<(u16, Vec<u8>)> = Vec::new();
    // Most cases store nothing, so whole blocks are compared first.
    for (block, (old, new)) in case.memory.chunks(64).zip(memory.chunks(64)).enumerate() {
        if old == new {
            continue;
        }
        for (i, (old, new)) in old.iter().zip(new).enumerate() {
            let at = (block * 64 + i) as u16;
            match stored.last_mut() {
                _ if old == new => {}
                Some((start, bytes)) if usize::from(*start) + bytes.len() == usize::from(at) => {
                    bytes.push(*new);
                }
                _ => stored.push((at, vec![*new])),
            }
        }
    }
    // A store that faults may have written the part of it that is inside: up to 64 bytes at an end
    // of the window.
    if matches!(outcome, Outcome::Fault { write: true, .. }) {
        stored.retain(|(at, _)| (64..WINDOW_BYTES - 64).contains(&usize::from(*at)));
    }
    Answer {
        outcome,
        state,
        stored,
    }
}

/// Makes a file of answers.
#[derive(Default, Debug)]
pub struct Writer {
    encodings: u32,
    body: Vec<u8>,
}

impl Writer {
    /// Adds an encoding's answers, one for each of its cases.
    pub fn add(&mut self, encoding: &Encoding, cases: &[Case]) {
        self.encodings += 1;
        let out = &mut self.body;
        out.push(encoding.name.len() as u8);
        out.extend(encoding.name.as_bytes());
        out.extend(encoding.numbers.to_le_bytes());
        out.extend(encoding.hash.to_le_bytes());
        for (answer, case) in encoding.answers.iter().zip(cases) {
            write_answer(out, answer, case);
        }
    }

    /// The file.
    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        [&MAGIC[..], &self.encodings.to_le_bytes(), &self.body].concat()
    }
}

/// Bits of an answer's first byte, above the outcome's three.
const PC: u8 = 1 << 3;
const NZCV: u8 = 1 << 4;
const FPSR: u8 = 1 << 5;
const FPCR: u8 = 1 << 6;
const STORED: u8 = 1 << 7;

/// What a run that went past the last word leaves in the PC.
fn past(case: &Case) -> u64 {
    case.state.pc + 4 * case.words.len() as u64
}

fn write_answer(out: &mut Vec<u8>, answer: &Answer, case: &Case) {
    let (before, after) = (&case.state, &answer.state);
    let flag = |yes: bool, bit| if yes { bit } else { 0 };
    let (kind, detail) = match answer.outcome {
        Outcome::Done => (0, 0),
        Outcome::Undefined => (1, 0),
        Outcome::Fault { va, write: false } => (2, va),
        Outcome::Fault { va, write: true } => (3, va),
        Outcome::Exception(syndrome) => (4, syndrome.into()),
        Outcome::Endless => (5, 0),
    };
    let usual = if kind == 0 { past(case) } else { before.pc };
    out.extend([kind
        | flag(after.pc != usual, PC)
        | flag(after.nzcv != before.nzcv, NZCV)
        | flag(after.fpsr != before.fpsr, FPSR)
        | flag(after.fpcr != before.fpcr, FPCR)
        | flag(!answer.stored.is_empty(), STORED)]);
    if kind > 1 {
        out.extend(detail.to_le_bytes());
    }
    if after.pc != usual {
        out.extend(after.pc.to_le_bytes());
    }
    for (new, old) in [
        (after.nzcv, before.nzcv),
        (after.fpsr, before.fpsr),
        (after.fpcr, before.fpcr),
    ] {
        if new != old {
            out.extend(new.to_le_bytes());
        }
    }
    let x = after
        .x
        .iter()
        .zip(&before.x)
        .chain([(&after.sp, &before.sp)]);
    let x = x.map(|(&new, &old)| (u128::from(new), u128::from(old)));
    let v = after.v.iter().zip(&before.v).map(|(&new, &old)| (new, old));
    let changed: Vec<(u8, u128)> = (0u8..)
        .zip(x.chain(v))
        .filter(|(_, (new, old))| new != old)
        .map(|(n, (new, _))| (n, new))
        .collect();
    out.extend([changed.len() as u8]);
    for (n, value) in changed {
        // The register, then its value without the zero bytes at its top.
        let bytes = value.to_le_bytes();
        let length = 16 - value.leading_zeros() as usize / 8;
        out.extend([n, length as u8]);
        out.extend(&bytes[..length]);
    }
    if !answer.stored.is_empty() {
        out.extend([answer.stored.len() as u8]);
        for (at, bytes) in &answer.stored {
            out.extend(at.to_le_bytes());
            out.extend((bytes.len() as u16).to_le_bytes());
            out.extend(bytes);
        }
    }
}

/// An encoding as the file has it, with the cases it answers.
#[derive(Debug)]
pub struct Recorded {
    /// The answers.
    pub encoding: Encoding,
    /// The cases, made again.
    pub cases: Vec<Case>,
}

/// Reads answers one encoding at a time.
#[derive(Debug)]
pub struct Reader<'t, R> {
    from: R,
    table: &'t Table,
    left: u32,
}

impl<'t, R: Read> Reader<'t, R> {
    /// Starts reading.
    ///
    /// # Errors
    /// Where the file is not one of answers.
    pub fn new(mut from: R, table: &'t Table) -> io::Result<Reader<'t, R>> {
        if &array::<8>(&mut from)? != MAGIC {
            return Err(io::Error::other(
                "not a file of answers, or of another version",
            ));
        }
        let left = u32::from_le_bytes(array(&mut from)?);
        Ok(Reader { from, table, left })
    }

    fn encoding(&mut self) -> io::Result<Recorded> {
        let mut name = vec![0; array::<1>(&mut self.from)?[0].into()];
        self.from.read_exact(&mut name)?;
        let name = String::from_utf8(name).map_err(io::Error::other)?;
        let numbers = u32::from_le_bytes(array(&mut self.from)?);
        let hash = u64::from_le_bytes(array(&mut self.from)?);
        let leaf = self.table.leaves.iter().find(|leaf| leaf.name == name);
        let leaf = leaf.ok_or_else(|| io::Error::other(format!("{name} is not in Arm's table")))?;
        let (cases, now) = cases(leaf, numbers);
        if now != hash {
            let text = format!("the cases of {name} changed since the recording: record again");
            return Err(io::Error::other(text));
        }
        let answers = cases
            .iter()
            .map(|case| read_answer(&mut self.from, case))
            .collect::<io::Result<_>>()?;
        Ok(Recorded {
            encoding: Encoding {
                name,
                numbers,
                hash,
                answers,
            },
            cases,
        })
    }
}

impl<R: Read> Iterator for Reader<'_, R> {
    type Item = io::Result<Recorded>;
    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        Some(self.encoding())
    }
}

fn array<const N: usize>(from: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    from.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_answer(from: &mut impl Read, case: &Case) -> io::Result<Answer> {
    let bad = || io::Error::other("an answer that makes no sense");
    let first = array::<1>(from)?[0];
    let kind = first & 7;
    let detail = if kind > 1 {
        u64::from_le_bytes(array(from)?)
    } else {
        0
    };
    let outcome = match kind {
        0 => Outcome::Done,
        1 => Outcome::Undefined,
        2 | 3 => Outcome::Fault {
            va: detail,
            write: kind == 3,
        },
        4 => Outcome::Exception(detail as u32),
        5 => Outcome::Endless,
        _ => return Err(bad()),
    };
    let mut state = case.state;
    if first & PC != 0 {
        state.pc = u64::from_le_bytes(array(from)?);
    } else if kind == 0 {
        state.pc = past(case);
    }
    for (bit, to) in [
        (NZCV, &mut state.nzcv),
        (FPSR, &mut state.fpsr),
        (FPCR, &mut state.fpcr),
    ] {
        if first & bit != 0 {
            *to = u32::from_le_bytes(array(from)?);
        }
    }
    for _ in 0..array::<1>(from)?[0] {
        let [n, length] = array(from)?;
        let mut bytes = [0; 16];
        from.read_exact(bytes.get_mut(..length.into()).ok_or_else(bad)?)?;
        let value = u128::from_le_bytes(bytes);
        match n {
            0..31 => state.x[usize::from(n)] = value as u64,
            31 => state.sp = value as u64,
            32..64 => state.v[usize::from(n) - 32] = value,
            _ => return Err(bad()),
        }
    }
    let mut stored = Vec::new();
    if first & STORED != 0 {
        for _ in 0..array::<1>(from)?[0] {
            let (at, length) = (
                u16::from_le_bytes(array(from)?),
                u16::from_le_bytes(array(from)?),
            );
            if usize::from(at) + usize::from(length) > WINDOW_BYTES {
                return Err(bad());
            }
            let mut bytes = vec![0; length.into()];
            from.read_exact(&mut bytes)?;
            stored.push((at, bytes));
        }
    }
    Ok(Answer {
        outcome,
        state,
        stored,
    })
}

#[cfg(test)]
mod tests {
    use a64::{Inst, Mask, decode};

    use super::*;

    /// Reads the whole recording, which also fails where cases are no longer made as they were.
    #[test]
    fn the_recordings_are_of_the_cases_and_change_what_the_decoder_says() {
        let table = Table::new();
        for group in Group::ALL {
            let mut count = 0;
            for recorded in Reader::new(recording(group), &table).unwrap() {
                let Recorded { encoding, cases } = recorded.unwrap();
                count += cases.len();
                for (case, answer) in cases.iter().zip(&encoding.answers) {
                    let defs = case.words.iter().map(|&word| decode(word).defs());
                    let defs = defs.fold(Mask::default(), |all, one| all | one);
                    let (before, after) = (&case.state, &answer.state);
                    let x = (0..31).filter(|&n| before.x[n] != after.x[n]);
                    let v = (0..32).filter(|&n| before.v[n] != after.v[n]);
                    let x =
                        x.fold(0, |all, n| all | 1 << n) | u32::from(before.sp != after.sp) << 31;
                    let v = v.fold(0, |all, n| all | 1 << n);
                    let nzcv = (before.nzcv ^ after.nzcv) >> 28;
                    let beyond = (x & !defs.x, v & !defs.v, nzcv & !u32::from(defs.nzcv));
                    assert_eq!(beyond, (0, 0, 0), "{} {:08x?}", encoding.name, case.words);
                }
            }
            assert!(count > 1000, "{group:?} has {count} cases");
        }
    }

    /// Addresses have 47 bits, and a program's own have a tag above them, which only a data pointer
    /// keeps. macOS sets that in TCR_EL1.
    #[test]
    fn a_signature_is_replaced_by_bit_55_up_to_the_tag() {
        let table = Table::new();
        let recorded = Reader::new(recording(Group::Integer), &table).unwrap();
        let mut count = 0;
        for Recorded { encoding, cases } in recorded.map(Result::unwrap) {
            for (case, answer) in cases.iter().zip(&encoding.answers) {
                let Inst::Xpac { data, rd, .. } = decode(case.words[0]) else {
                    continue;
                };
                let rd = usize::from(rd.0);
                let (signed, high) = (case.state.x[rd], case.state.x[rd] >> 55 & 1 != 0);
                let bits = if data && !high {
                    0xff << 47
                } else {
                    u64::MAX << 47
                };
                let plain = if high { signed | bits } else { signed & !bits };
                assert_eq!(answer.state.x[rd], plain, "{} {signed:#x}", encoding.name);
                count += 1;
            }
        }
        assert!(count > 80);
    }

    #[test]
    fn answers_are_read_as_they_were_written() {
        let table = Table::new();
        for name in [
            "STP_Q_ldstpair_pre",
            "SUBS_64S_addsub_imm",
            "FMADD_D_floatdp3",
        ] {
            let leaf = table.leaves.iter().find(|leaf| leaf.name == name).unwrap();
            let (cases, hash) = cases(leaf, 8);
            let changed = |(n, case): (usize, &Case)| {
                let mut state = case.state;
                state.x[n] = !state.x[n];
                state.v[n + 8] ^= 1 << (n * 16);
                (state.sp, state.pc, state.fpsr) = (16, n as u64, 1 << n);
                let outcomes = [
                    Outcome::Done,
                    Outcome::Undefined,
                    Outcome::Fault {
                        va: 1 << 40,
                        write: true,
                    },
                    Outcome::Fault {
                        va: 3,
                        write: false,
                    },
                    Outcome::Exception(0xf200_0001),
                    Outcome::Endless,
                ];
                let stored = vec![(0, vec![1, 2]), (16383, vec![3])];
                let stored = if n % 2 == 0 { stored } else { Vec::new() };
                Answer {
                    outcome: outcomes[n % outcomes.len()],
                    state,
                    stored,
                }
            };
            let answers: Vec<_> = cases.iter().enumerate().map(changed).collect();
            let encoding = Encoding {
                name: name.into(),
                numbers: 8,
                hash,
                answers,
            };
            let mut writer = Writer::default();
            writer.add(&encoding, &cases);
            let read = Reader::new(&*writer.finish(), &table)
                .unwrap()
                .next()
                .unwrap()
                .unwrap();
            assert_eq!(read.encoding.answers, encoding.answers);
        }
    }
}
