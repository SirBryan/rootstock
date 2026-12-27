//! Side tables, packed: some 3 bytes for a row instead of 16. macOS runs some 22 million different
//! instructions from its start to a desktop with a few apps, and each has a row.
//!
//! Rows are read where the CPU left a unit in the middle, so they may take a moment to unpack.

use alloc::vec::Vec;

use unit::{FlagsAt, HostFlags, MapId, Row};

use crate::reader::{Reader, Short, list, number};

/// Rows in the order of their host offsets.
#[derive(Clone, Copy)]
pub(crate) struct Side<'a> {
    /// Where each run of [`BLOCK`] rows starts, so that a search reads one run alone: its first row's host offset and word,
    /// and its first byte.
    blocks: &'a [[u8; 12]],
    /// The length, flags and map that rows share, the most frequent first, named by their index: [`Kind`].
    kinds: &'a [[u8; 5]],
    /// The rows. The first byte has the row's form in its low bits:
    /// - 0 to [`LONG`] - 1: a row of the kind with that number, whose word is the one behind the row before. The
    ///   other bits are the host bytes since that row, and a byte for `commit` follows.
    /// - [`LONG`] with neither [`MOVED`] nor [`WIDE`]: the kind is in the upper 4 bits, or if they are [`FAR`] in a byte that
    ///   follows. Then a byte each for the host bytes and `commit`. With [`MOVED`], the word comes after them, in 2 bytes.
    /// - [`LONG`] with [`WIDE`]: kind, `commit`, host bytes and word follow, in 4, 2, 4 and 4 bytes.
    bytes: &'a [u8],
}

type Kind = (u8, FlagsAt, MapId);

const LONG: u8 = 3;
const MOVED: u8 = 1 << 2;
const WIDE: u8 = 1 << 3;
const FAR: u8 = 15;
/// Stands for `u16::MAX` in a byte for `commit`: the instruction may always be started again.
const NEVER: u8 = u8::MAX;

const BLOCK: usize = 64;

/// Adds the table of these rows, sorted by host offset, to `to`.
pub(crate) fn pack(to: &mut Vec<u8>, rows: &[Row]) {
    let (kinds, of) = kinds(rows);
    let mut blocks = Vec::with_capacity(rows.len().div_ceil(BLOCK));
    let mut bytes = Vec::with_capacity(rows.len() * 4);
    for (run, of) in rows.chunks(BLOCK).zip(of.chunks(BLOCK)) {
        let (mut host, mut word) = (run[0].host, run[0].word);
        blocks.push([host, word, bytes.len() as u32]);
        for (row, &kind) in run.iter().zip(of) {
            pack_row(&mut bytes, row, kind, host, word);
            (host, word) = (row.host, row.word.wrapping_add(row.len.into()));
        }
    }
    list(
        to,
        blocks.iter().map(|block| {
            let mut bytes = [0; 12];
            for (to, number) in bytes.as_chunks_mut().0.iter_mut().zip(block) {
                *to = number.to_le_bytes();
            }
            bytes
        }),
    );
    list(to, kinds.into_iter().map(kind_code));
    to.extend((bytes.len() as u32).to_le_bytes());
    to.extend(bytes);
}

impl<'a> Side<'a> {
    pub(crate) fn read(read: &mut Reader<'a>) -> Result<Side<'a>, Short> {
        let (blocks, kinds) = (read.list()?, read.list()?);
        let len = read.u32()? as usize;
        Ok(Side {
            blocks,
            kinds,
            bytes: read.bytes(len)?,
        })
    }

    /// Whether every kind means something, and its map is one of so many.
    pub(crate) fn is_sound(self, maps: usize) -> bool {
        let good = |kind: &[u8; 5]| {
            kind_of_code(*kind).is_some_and(|(.., map)| map.index().is_none_or(|map| map < maps))
        };
        self.kinds.iter().all(good)
    }

    /// The row that holds the host offset `host`: what [`unit::locate`] finds in the rows.
    pub(crate) fn locate(self, host: u32) -> Option<Row> {
        self.run(self.block_of(host)?)
            .take_while(|row| row.host <= host)
            .last()
    }

    /// The first row that starts behind `host`.
    pub(crate) fn behind(self, host: u32) -> Option<Row> {
        let block = self.block_of(host);
        block
            .and_then(|block| self.run(block).find(|row| row.host > host))
            .or_else(|| self.run(block.map_or(0, |block| block + 1)).next())
    }

    pub(crate) fn rows(self) -> impl Iterator<Item = Row> + use<'a> {
        (0..self.blocks.len()).flat_map(move |block| self.run(block))
    }

    /// The last block that starts no later.
    fn block_of(self, host: u32) -> Option<usize> {
        self.blocks
            .partition_point(|block| number(block, 0) <= host)
            .checked_sub(1)
    }

    /// The rows of a block; none if there is no such block.
    fn run(self, block: usize) -> impl Iterator<Item = Row> + use<'a> {
        let at = |block: usize| {
            self.blocks
                .get(block)
                .map(|block| number(block, 8) as usize)
        };
        let bytes = at(block).and_then(|start| {
            let end = at(block + 1).unwrap_or(self.bytes.len());
            self.bytes.get(start..end)
        });
        let mut bytes = bytes.unwrap_or_default();
        let start = self.blocks.get(block);
        let (mut host, mut word) =
            start.map_or((0, 0), |start| (number(start, 0), number(start, 4)));
        core::iter::from_fn(move || {
            let row = self.unpack(&mut bytes, host, word)?;
            (host, word) = (row.host, row.word.wrapping_add(row.len.into()));
            Some(row)
        })
    }

    /// Takes a row off `bytes`. The row before began at `host`, and its last word is the one before `word`.
    fn unpack(self, bytes: &mut &[u8], host: u32, word: u32) -> Option<Row> {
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
            let kind = match form >> 4 {
                FAR => take::<1>(bytes)?[0],
                kind => kind,
            };
            let [step, commit] = take(bytes)?;
            let word = if form & MOVED == 0 {
                word
            } else {
                u16::from_le_bytes(take(bytes)?).into()
            };
            (kind.into(), step.into(), narrow(commit), word)
        } else {
            let kind = u32::from_le_bytes(take(bytes)?) as usize;
            let commit = u16::from_le_bytes(take(bytes)?);
            let step = u32::from_le_bytes(take(bytes)?);
            (kind, step, commit, u32::from_le_bytes(take(bytes)?))
        };
        let (len, flags, map) = kind_of_code(*self.kinds.get::<usize>(kind)?)?;
        Some(Row {
            host: host.wrapping_add(step),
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

/// The kinds of the rows, the most frequent first, and which one each row is of.
fn kinds(rows: &[Row]) -> (Vec<Kind>, Vec<u32>) {
    let mut counts: Vec<(u32, u32, Kind)> = Vec::new();
    let mut of = Vec::with_capacity(rows.len());
    let mut last = 0;
    for row in rows {
        let kind = kind_of(row);
        // Mostly one of the last.
        if counts.get(last).is_none_or(|its| its.2 != kind) {
            let found = counts.iter().rposition(|its| its.2 == kind);
            last = found.unwrap_or(counts.len());
            if found.is_none() {
                counts.push((0, last as u32, kind));
            }
        }
        counts[last].0 += 1;
        of.push(last as u32);
    }
    counts.sort_unstable_by_key(|&(count, first, _)| (core::cmp::Reverse(count), first));
    let mut places = alloc::vec![0; counts.len()];
    for (place, &(_, first, _)) in (0..).zip(&counts) {
        places[first as usize] = place;
    }
    of.iter_mut().for_each(|of| *of = places[*of as usize]);
    (counts.into_iter().map(|(.., kind)| kind).collect(), of)
}

fn kind_code((len, flags, map): Kind) -> [u8; 5] {
    let (tag, value) = flags_code(flags);
    let [low, high] = map.0.to_le_bytes();
    [len, tag, value, low, high]
}

fn kind_of_code([len, tag, value, low, high]: [u8; 5]) -> Option<Kind> {
    let map = MapId(u16::from_le_bytes([low, high]));
    Some((len, flags_of(tag, value)?, map))
}

fn flags_code(flags: FlagsAt) -> (u8, u8) {
    match flags {
        FlagsAt::Saved => (0, 0),
        FlagsAt::Borrow => (1, 0),
        FlagsAt::Carry => (2, 0),
        FlagsAt::Logic => (3, 0),
        FlagsAt::FpCompare { swapped } => (4, swapped.into()),
        FlagsAt::SavedAnd(HostFlags(flags)) => (5, flags),
    }
}

fn flags_of(tag: u8, value: u8) -> Option<FlagsAt> {
    Some(match (tag, value) {
        (0, 0) => FlagsAt::Saved,
        (1, 0) => FlagsAt::Borrow,
        (2, 0) => FlagsAt::Carry,
        (3, 0) => FlagsAt::Logic,
        (4, 0 | 1) => FlagsAt::FpCompare {
            swapped: value == 1,
        },
        (5, flags) => FlagsAt::SavedAnd(HostFlags(flags)),
        _ => return None,
    })
}

/// Adds a row to `bytes`: `host` and `word` are what [`Side::unpack`] will be given.
fn pack_row(bytes: &mut Vec<u8>, row: &Row, kind: u32, host: u32, word: u32) {
    let step = row.host - host;
    let commit = match row.commit {
        u16::MAX => Some(NEVER),
        commit => u8::try_from(commit).ok().filter(|&commit| commit != NEVER),
    };
    let moved = row.word != word;
    let narrow = (u8::try_from(kind), u8::try_from(step), commit);
    match (narrow, u16::try_from(row.word)) {
        ((Ok(kind @ ..LONG), Ok(step @ ..64), Some(commit)), _) if !moved => {
            bytes.extend([step << 2 | kind, commit]);
        }
        ((Ok(kind), Ok(step), Some(commit)), Ok(word)) => {
            let form = LONG | if moved { MOVED } else { 0 };
            if kind < FAR {
                bytes.push(kind << 4 | form);
            } else {
                bytes.extend([FAR << 4 | form, kind]);
            }
            bytes.extend([step, commit]);
            if moved {
                bytes.extend(word.to_le_bytes());
            }
        }
        _ => {
            bytes.push(LONG | WIDE);
            bytes.extend(kind.to_le_bytes());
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
    use unit::locate;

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
            let map = MapId(if strange { below(300) as u16 } else { 0 });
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

    fn packed(rows: &[Row]) -> Vec<u8> {
        let mut bytes = Vec::new();
        pack(&mut bytes, rows);
        bytes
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
            let bytes = packed(&rows);
            let side = Side::read(&mut Reader(&bytes)).unwrap();
            assert!(side.rows().eq(rows.iter().copied()));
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
            let bytes = packed(&rows);
            let side = Side::read(&mut Reader(&bytes)).unwrap();
            assert!(side.rows().eq(rows.iter().copied()));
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
        let size = packed(&rows).len();
        assert!(size < 4096 * 3, "{size} bytes");
    }
}
