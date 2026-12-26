//! Side tables, packed: about 3 bytes for a row instead of 16. macOS runs some 22 million
//! different instructions from its start to a desktop with a few apps, and each has a row.

use alloc::boxed::Box;
use alloc::vec::Vec;

use unit::{FlagsAt, MapId, Row};

/// Rows in the order of their host offsets.
pub(crate) struct Side {
    blocks: Box<[Block]>,
    /// The (length, flags, map) that rows share, named by their index.
    kinds: Box<[(u8, FlagsAt, MapId)]>,
    /// Rows that do not fit the short form, whole.
    whole: Box<[Row]>,
    /// For each row [`SHORT`] bytes: host bytes since the row before, kind, commit. A kind of
    /// [`WHOLE`] is followed by an index into `whole` in place of the commit, 4 bytes.
    bytes: Box<[u8]>,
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
const SHORT: usize = 3;
const WHOLE: u8 = u8::MAX;

impl Side {
    /// Packs rows sorted by host offset.
    pub(crate) fn new(rows: &[Row]) -> Side {
        let mut blocks = Vec::with_capacity(rows.len().div_ceil(BLOCK));
        let mut kinds = Vec::new();
        let mut whole = Vec::new();
        let mut bytes = Vec::with_capacity(rows.len() * SHORT);
        for run in rows.chunks(BLOCK) {
            let (mut host, mut word) = (run[0].host, run[0].word);
            blocks.push(Block {
                host,
                word,
                at: bytes.len() as u32,
            });
            for row in run {
                let kind = (row.len, row.flags, row.map);
                let known = kinds.iter().position(|&other| other == kind).or_else(|| {
                    (kinds.len() < usize::from(WHOLE)).then(|| {
                        kinds.push(kind);
                        kinds.len() - 1
                    })
                });
                let short = (
                    u8::try_from(row.host - host),
                    known,
                    u8::try_from(row.commit),
                );
                match short {
                    (Ok(step), Some(kind), Ok(commit)) if row.word == word => {
                        bytes.extend([step, kind as u8, commit]);
                    }
                    _ => {
                        bytes.extend([0, WHOLE]);
                        bytes.extend((whole.len() as u32).to_le_bytes());
                        whole.push(*row);
                    }
                }
                (host, word) = (row.host, row.word.wrapping_add(row.len.into()));
            }
        }
        Side {
            blocks: blocks.into(),
            kinds: kinds.into(),
            whole: whole.into(),
            bytes: bytes.into(),
        }
    }

    /// The row that holds the host offset `host`: what [`unit::locate`] finds in the rows.
    pub(crate) fn locate(&self, host: u32) -> Option<Row> {
        let block = self
            .blocks
            .partition_point(|block| block.host <= host)
            .checked_sub(1)?;
        let Block {
            host: mut at_host,
            mut word,
            at,
        } = self.blocks[block];
        let end = self
            .blocks
            .get(block + 1)
            .map_or(self.bytes.len(), |next| next.at as usize);
        let mut bytes = &self.bytes[at as usize..end];
        let mut found = None;
        while let [step, kind, rest @ ..] = bytes {
            let row = if *kind == WHOLE {
                let (index, rest) = rest.split_first_chunk()?;
                bytes = rest;
                self.whole[u32::from_le_bytes(*index) as usize]
            } else {
                let (&commit, rest) = rest.split_first()?;
                bytes = rest;
                let (len, flags, map) = self.kinds[usize::from(*kind)];
                let host = at_host + u32::from(*step);
                Row {
                    host,
                    word,
                    len,
                    flags,
                    map,
                    commit: commit.into(),
                }
            };
            if row.host > host {
                break;
            }
            (at_host, word) = (row.host, row.word.wrapping_add(row.len.into()));
            found = Some(row);
        }
        found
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
            let commit = below(if strange { 65536 } else { 16 }) as u16;
            rows.push(Row {
                host,
                word,
                len,
                flags,
                map,
                commit,
            });
            host += 1 + below(if strange { 2000 } else { 24 });
            word = if strange {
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
    fn an_ordinary_row_takes_little_more_than_three_bytes() {
        let side = Side::new(&rows(4096, 2));
        let size = side.bytes.len()
            + size_of_val(&*side.blocks)
            + size_of_val(&*side.kinds)
            + size_of_val(&*side.whole);
        assert!(size < 4096 * 4, "{size} bytes");
    }
}
