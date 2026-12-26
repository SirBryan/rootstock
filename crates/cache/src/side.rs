//! Side tables, packed: some 3 bytes for a row instead of 16. macOS runs some 22 million different
//! instructions from its start to a desktop with a few apps, and each has a row.
//!
//! Rows are read where the CPU left a unit in the middle, so they may take a moment to unpack.

use alloc::boxed::Box;
use alloc::vec::Vec;

use unit::{FlagsAt, MapId, Row};

/// Rows in the order of their host offsets.
pub(crate) struct Side {
    blocks: Box<[Block]>,
    /// The (length, flags, map) that rows share, the most frequent first, named by their index.
    kinds: Box<[Kind]>,
    /// The rows. The first byte has the row's form in its low bits:
    /// - 0 to [`LONG`] - 1: a row of the kind with that number, whose word is the one behind the row before. The
    ///   other bits are the host bytes since that row, and a byte for `commit` follows.
    /// - [`LONG`] with neither [`MOVED`] nor [`WIDE`]: the kind is in the upper 4 bits. A byte each for the host
    ///   bytes and `commit` follow. With [`MOVED`], the word comes after them, in 2 bytes.
    /// - [`LONG`] with [`WIDE`]: kind, `commit`, host bytes and word follow, in 4, 2, 4 and 4 bytes.
    bytes: Box<[u8]>,
}

type Kind = (u8, FlagsAt, MapId);

const LONG: u8 = 3;
const MOVED: u8 = 1 << 2;
const WIDE: u8 = 1 << 3;
/// Stands for `u16::MAX` in a byte for `commit`: the instruction may always be started again.
const NEVER: u8 = u8::MAX;

/// What an allocation takes by the monitor's allocator: up to 2048 bytes it has four sizes between one power of two and the
/// next, and above that powers of two.
pub(crate) fn block<T: ?Sized>(of: &T) -> usize {
    match size_of_val(of) {
        0 => 0,
        bytes @ 1..=64 => bytes.next_multiple_of(16),
        bytes @ ..=2048 => bytes.next_multiple_of(1 << ((bytes - 1).ilog2() - 2)),
        bytes => bytes.next_power_of_two(),
    }
}

/// Where a run of [`BLOCK`] rows starts, so that a search reads one run alone.
struct Block {
    /// Its first row's host offset and word.
    host: u32,
    word: u32,
    /// Its first byte.
    at: u32,
}

const BLOCK: usize = 64;

impl Side {
    /// Packs rows sorted by host offset.
    pub(crate) fn new(rows: &[Row]) -> Side {
        let kinds = kinds(rows);
        let mut blocks = Vec::with_capacity(rows.len().div_ceil(BLOCK));
        let mut bytes = Vec::with_capacity(rows.len() * 4);
        for run in rows.chunks(BLOCK) {
            let (mut host, mut word) = (run[0].host, run[0].word);
            blocks.push(Block {
                host,
                word,
                at: bytes.len() as u32,
            });
            for row in run {
                let kind = kinds.iter().position(|&kind| kind == kind_of(row));
                pack(&mut bytes, row, kind.unwrap_or_default(), host, word);
                (host, word) = (row.host, row.word.wrapping_add(row.len.into()));
            }
        }
        Side {
            blocks: blocks.into(),
            kinds: kinds.into(),
            bytes: bytes.into(),
        }
    }

    /// The bytes of its allocations.
    pub(crate) fn bytes(&self) -> usize {
        block(&*self.blocks) + block(&*self.kinds) + block(&*self.bytes)
    }

    /// The row that holds the host offset `host`: what [`unit::locate`] finds in the rows.
    pub(crate) fn locate(&self, host: u32) -> Option<Row> {
        self.run(self.block_of(host)?)
            .take_while(|row| row.host <= host)
            .last()
    }

    /// The first row that starts behind `host`.
    pub(crate) fn behind(&self, host: u32) -> Option<Row> {
        let block = self.block_of(host);
        block
            .and_then(|block| self.run(block).find(|row| row.host > host))
            .or_else(|| self.run(block.map_or(0, |block| block + 1)).next())
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = Row> {
        (0..self.blocks.len()).flat_map(|block| self.run(block))
    }

    /// The last block that starts no later.
    fn block_of(&self, host: u32) -> Option<usize> {
        self.blocks
            .partition_point(|block| block.host <= host)
            .checked_sub(1)
    }

    /// The rows of a block; none if there is no such block.
    fn run(&self, block: usize) -> impl Iterator<Item = Row> {
        let start = self.blocks.get(block);
        let end = self
            .blocks
            .get(block + 1)
            .map_or(self.bytes.len(), |next| next.at as usize);
        let mut bytes = start.map_or(&[][..], |start| &self.bytes[start.at as usize..end]);
        let (mut host, mut word) = start.map_or((0, 0), |start| (start.host, start.word));
        core::iter::from_fn(move || {
            let row = self.unpack(&mut bytes, host, word)?;
            (host, word) = (row.host, row.word.wrapping_add(row.len.into()));
            Some(row)
        })
    }

    /// Takes a row off `bytes`. The row before began at `host`, and its last word is the one before `word`.
    fn unpack(&self, bytes: &mut &[u8], host: u32, word: u32) -> Option<Row> {
        fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
            let (these, rest) = bytes.split_first_chunk()?;
            *bytes = rest;
            Some(*these)
        }
        let [form] = take(bytes)?;
        let (kind, step, commit, word) = if form & LONG != LONG {
            let [commit] = take(bytes)?;
            (
                (form & LONG).into(),
                u32::from(form >> 2),
                narrow(commit),
                word,
            )
        } else if form & WIDE == 0 {
            let [step, commit] = take(bytes)?;
            let word = if form & MOVED == 0 {
                word
            } else {
                u16::from_le_bytes(take(bytes)?).into()
            };
            ((form >> 4).into(), step.into(), narrow(commit), word)
        } else {
            let kind = u32::from_le_bytes(take(bytes)?) as usize;
            let commit = u16::from_le_bytes(take(bytes)?);
            let step = u32::from_le_bytes(take(bytes)?);
            (kind, step, commit, u32::from_le_bytes(take(bytes)?))
        };
        let &(len, flags, map) = self.kinds.get::<usize>(kind)?;
        Some(Row {
            host: host + step,
            word,
            len,
            flags,
            map,
            commit,
        })
    }
}

const fn kind_of(row: &Row) -> Kind {
    (row.len, row.flags, row.map)
}

/// The kinds of the rows, the most frequent first.
fn kinds(rows: &[Row]) -> Vec<Kind> {
    let mut counts: Vec<(usize, Kind)> = Vec::new();
    for row in rows {
        match counts.iter_mut().find(|(_, kind)| *kind == kind_of(row)) {
            Some((count, _)) => *count += 1,
            None => counts.push((1, kind_of(row))),
        }
    }
    counts.sort_by_key(|&(count, _)| core::cmp::Reverse(count));
    counts.into_iter().map(|(_, kind)| kind).collect()
}

/// Adds a row to `bytes`: `host` and `word` are what [`Side::unpack`] will be given.
fn pack(bytes: &mut Vec<u8>, row: &Row, kind: usize, host: u32, word: u32) {
    let step = row.host - host;
    let commit = match row.commit {
        u16::MAX => Some(NEVER),
        commit => u8::try_from(commit).ok().filter(|&commit| commit != NEVER),
    };
    let moved = row.word != word;
    match (u8::try_from(step), commit, u16::try_from(row.word)) {
        (Ok(step), Some(commit), _) if !moved && kind < LONG.into() && step < 64 => {
            bytes.extend([step << 2 | kind as u8, commit]);
        }
        (Ok(step), Some(commit), Ok(word)) if kind < 16 => {
            let form = LONG | if moved { MOVED } else { 0 };
            bytes.extend([(kind as u8) << 4 | form, step, commit]);
            if moved {
                bytes.extend(word.to_le_bytes());
            }
        }
        _ => {
            bytes.push(LONG | WIDE);
            bytes.extend((kind as u32).to_le_bytes());
            bytes.extend(row.commit.to_le_bytes());
            bytes.extend(step.to_le_bytes());
            bytes.extend(row.word.to_le_bytes());
        }
    }
}

const fn narrow(commit: u8) -> u16 {
    match commit {
        NEVER => u16::MAX,
        commit => commit as u16,
    }
}

#[cfg(test)]
mod tests {
    use unit::{HostFlags, locate};

    use super::*;

    /// A row for each instruction, `odd` of 256 of them out of the ordinary.
    fn rows(count: u32, odd: u32) -> Vec<Row> {
        let mut random = 0x2545_f491_u32;
        let mut below = |n: u32| {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            (random >> 8) % n
        };
        let (mut host, mut word) = (below(4), 0);
        let mut rows = Vec::new();
        for _ in 0..count {
            let strange = below(256) < odd;
            let flags = match below(3) {
                0 => FlagsAt::Saved,
                1 => FlagsAt::Borrow,
                _ if strange => FlagsAt::SavedAnd(HostFlags(below(256) as u8)),
                _ => FlagsAt::Logic,
            };
            let len = 1 + below(2) as u8;
            let map = MapId(if strange { below(9) as u16 } else { 0 });
            let commit = match below(4) {
                0 => u16::MAX,
                1 => 250 + below(8) as u16,
                _ => below(if strange { 65536 } else { 16 }) as u16,
            };
            rows.push(Row {
                host,
                word,
                len,
                flags,
                map,
                commit,
            });
            host += 1 + match below(16) {
                0 => 60 + below(6),
                1 if strange => 250 + below(10),
                _ => below(if strange { 2000 } else { 24 }),
            };
            // Code that is put behind the rest is ordinary but for its place.
            word = if strange || odd > 0 && below(8) == 0 {
                below(4096)
            } else {
                word + u32::from(len)
            };
        }
        rows
    }

    #[test]
    fn a_packed_table_finds_what_the_rows_say() {
        for (count, odd) in [
            (0, 0),
            (1, 0),
            (64, 0),
            (65, 9),
            (3000, 0),
            (3000, 20),
            (3000, 256),
        ] {
            let rows = rows(count, odd);
            let side = Side::new(&rows);
            // What a row holds changes at its edges alone.
            let edges = rows
                .iter()
                .flat_map(|row| [row.host.saturating_sub(1), row.host, row.host + 1]);
            for host in edges.chain([0, u32::MAX]) {
                assert_eq!(
                    side.locate(host),
                    locate(&rows, host).copied(),
                    "{host} of {count}"
                );
            }
        }
    }

    #[test]
    fn the_row_behind_is_the_next_one() {
        for (count, odd) in [(0, 0), (1, 0), (64, 0), (65, 9), (3000, 20)] {
            let rows = rows(count, odd);
            let side = Side::new(&rows);
            let mut host = None;
            for &row in &rows {
                let before = host.replace(row.host);
                let found = before.map_or_else(
                    || (row.host > 0).then(|| side.behind(0)).flatten(),
                    |before| side.behind(before),
                );
                assert!(found == Some(row) || before.is_none() && row.host == 0);
            }
            assert_eq!(side.behind(host.unwrap_or(u32::MAX)), None);
        }
    }

    #[test]
    fn an_ordinary_row_takes_less_than_three_bytes() {
        let mut rows = rows(4096, 0);
        for row in rows.iter_mut().filter(|row| row.commit != u16::MAX) {
            row.commit %= 16;
        }
        let side = Side::new(&rows);
        let size = side.bytes.len() + size_of_val(&*side.blocks) + size_of_val(&*side.kinds);
        assert!(size < 4096 * 3, "{size} bytes");
    }
}
