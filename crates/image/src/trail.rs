//! The rows of a [region](unit::Unit::is_region), and where the registers and NZCV are in each.
//!
//! Its registers move all the time, and some are nowhere but in a sum or a number. So each row says what has changed since the one
//! before, in 2 to 9 bytes for each change, and to look for one is to read all before it. Of a few hundred, that takes some
//! microseconds, for a fault or an interrupt there.

use alloc::vec::Vec;

use unit::{Compared, FlagsAt, Home, How, Made, Malformed, MapId, RegisterMap, Row, Then};

use crate::maps::{code_of, home_of};
use crate::reader::{Reader, Short, varint};

/// Nothing if the unit is no region. Else a byte for the home of each vector register, which is the same in all rows, and then for each
/// row:
/// - how far its code and its word are behind those of the row before,
/// - its `commit` plus 1, or 0 if that is `u16::MAX`,
/// - how many homes have changed, and which, and what each is now.
#[derive(Clone, Copy)]
pub struct Trail<'a>(&'a [u8]);

#[derive(Clone, Copy, PartialEq, Eq)]
enum At {
    Home(Home),
    Made(Made),
}

/// X0 to X30, SP, and the operands that NZCV comes from.
type Homes = [At; ALL];
const ALL: usize = 32 + RegisterMap::OPERANDS;

const NOWHERE: At = At::Home(Home::Slot);

/// Behind the homes: how NZCV comes from these.
const FLAGS: u8 = ALL as u8;

/// What a home begins with that is none of a quick unit's: [`code_of`] has the others.
const SUM: u8 = 0x40;
const ADDED: u8 = 0x60;
const VALUE: u8 = 0x61;
const PC: u8 = 0x62;
const REGISTER: u8 = 0x63;
const KEPT: u8 = 0x68;

/// A row, and where the registers are there.
#[derive(Clone, Copy)]
struct State {
    row: Row,
    homes: Homes,
}

const BEFORE: State = State {
    row: Row {
        host: 0,
        word: 0,
        len: 1,
        flags: FlagsAt::Saved,
        map: MapId::PLAN,
        commit: u16::MAX,
        enter: false,
    },
    homes: [NOWHERE; ALL],
};

fn signed(to: &mut Vec<u8>, value: i32) {
    varint(to, (value << 1 ^ value >> 31).cast_unsigned());
}

fn read_signed(read: &mut Reader<'_>) -> Result<i32, Short> {
    let value = read.varint()?;
    Ok((value >> 1).cast_signed() ^ -(value & 1).cast_signed())
}

fn pack_home(to: &mut Vec<u8>, home: At) {
    match home {
        At::Made(Made::Sum { reg, add }) => {
            to.push(SUM | reg);
            signed(to, add);
        }
        At::Made(Made::Added(by)) => {
            to.push(ADDED);
            signed(to, by);
        }
        At::Made(Made::Kept { word, add }) => {
            to.push(KEPT | word);
            signed(to, add);
        }
        At::Made(Made::Register { arm, add }) => {
            to.extend([REGISTER, arm]);
            signed(to, add);
        }
        At::Made(Made::Value(value)) => {
            to.push(VALUE);
            to.extend(value.to_le_bytes());
        }
        At::Made(Made::Pc(at)) => {
            to.push(PC);
            signed(to, at);
        }
        At::Home(home) => to.push(code_of(home)),
    }
}

fn read_home(read: &mut Reader<'_>) -> Result<At, Short> {
    let [first] = read.array()?;
    Ok(At::Made(match first {
        0..16 | u8::MAX => return Ok(At::Home(home_of(first))),
        SUM..0x50 => Made::Sum {
            reg: first - SUM,
            add: read_signed(read)?,
        },
        ADDED => Made::Added(read_signed(read)?),
        KEPT..0x70 => Made::Kept {
            word: first - KEPT,
            add: read_signed(read)?,
        },
        VALUE => Made::Value(i64::from_le_bytes(read.array()?)),
        PC => Made::Pc(read_signed(read)?),
        REGISTER => {
            let [arm @ 0..32] = read.array()? else {
                return Err(Short);
            };
            let add = read_signed(read)?;
            Made::Register { arm, add }
        }
        _ => return Err(Short),
    }))
}

/// Where the registers are by a unit's map. `None`: it has something that a region has not.
fn homes_of(map: &RegisterMap) -> Option<Homes> {
    let mut homes = [NOWHERE; ALL];
    for (to, &home) in homes.iter_mut().zip(&map.x) {
        *to = At::Home(home);
    }
    for &(which, made) in &map.made {
        // One is for registers alone, and the other for the operands of NZCV.
        match made {
            Made::Added(_) if which >= 32 => return None,
            Made::Register { arm, .. } if which < 32 || arm >= 32 => return None,
            _ => {}
        }
        *homes.get_mut(usize::from(which))? = At::Made(made);
    }
    let is_known = |at: &At| match at {
        At::Home(home) => !matches!(home, Home::Smallest(_) | Home::Made),
        At::Made(made) => !matches!(made, Made::Kept { word: 8.., .. }),
    };
    homes.iter().all(is_known).then_some(homes)
}

const HOWS: [How; 3] = [How::Sub, How::Add, How::And];

const WORD: u8 = 7;

fn compared_code(Compared { how, wide }: Compared) -> u8 {
    1 + (how as u8) * 2 + u8::from(wide)
}

fn compared_of(code: u8) -> Result<Compared, Short> {
    let code = code.checked_sub(1).ok_or(Short)?;
    Ok(Compared {
        how: *HOWS.get(usize::from(code / 2)).ok_or(Short)?,
        wide: code % 2 != 0,
    })
}

/// 0 if NZCV is in memory, [`WORD`], or a comparison and 8 times the number of those behind it, each with a byte for its condition
/// and its flags and one for itself. False: a region has no such rows.
fn pack_flags(to: &mut Vec<u8>, flags: FlagsAt) -> bool {
    match flags {
        FlagsAt::Saved => to.push(0),
        FlagsAt::Word => to.push(WORD),
        FlagsAt::Of { how, wide } => to.push(compared_code(Compared { how, wide })),
        FlagsAt::Chain { first, then } => {
            let count = then.iter().flatten().count() as u8;
            to.push(count << 3 | compared_code(first));
            for link in then.iter().flatten() {
                to.extend([link.cond << 4 | link.nzcv, compared_code(link.compared)]);
            }
        }
        _ => return false,
    }
    true
}

fn read_flags(read: &mut Reader<'_>) -> Result<FlagsAt, Short> {
    let [code] = read.array()?;
    Ok(match (code >> 3, code & 7) {
        (0, 0) => FlagsAt::Saved,
        (0, WORD) => FlagsAt::Word,
        (0, code) => {
            let Compared { how, wide } = compared_of(code)?;
            FlagsAt::Of { how, wide }
        }
        (count, code) => {
            let mut then = [None; 2];
            for link in then.iter_mut().take(count.into()) {
                let [condition, compared] = read.array()?;
                *link = Some(Then {
                    cond: condition >> 4,
                    nzcv: condition & 15,
                    compared: compared_of(compared)?,
                });
            }
            FlagsAt::Chain {
                first: compared_of(code)?,
                then,
            }
        }
    })
}

/// Adds the rows of a region to `to`.
pub fn pack(to: &mut Vec<u8>, rows: &[Row], maps: &[RegisterMap]) -> Result<(), Malformed> {
    let vectors = maps.first().map_or([Home::Slot; 32], |map| map.v);
    let is_plain = |home: &Home| matches!(home, Home::Reg(_) | Home::Slot);
    if maps.is_empty() || !vectors.iter().all(is_plain) {
        return Err(Malformed::Side);
    }
    to.extend(vectors.map(code_of));
    let mut last = BEFORE;
    for &row in rows {
        // The plan is no map of the unit's own, so it can't be said here.
        let map = row.map.index().and_then(|index| maps.get(index));
        let map = map.filter(|map| map.v == vectors && row.len == 1 && !row.enter);
        let Some(homes) = map.and_then(homes_of) else {
            return Err(Malformed::Side);
        };
        varint(to, row.host - last.row.host);
        signed(to, row.word.wrapping_sub(last.row.word).cast_signed());
        varint(to, u32::from(row.commit.wrapping_add(1)));
        let changed = homes.iter().zip(&last.homes);
        let changed = changed.filter(|(now, before)| now != before).count() as u8;
        let flags = last.row.flags != row.flags;
        to.push(changed + u8::from(flags));
        for (which, (now, before)) in (0..).zip(homes.iter().zip(&last.homes)) {
            if now != before {
                to.push(which);
                pack_home(to, *now);
            }
        }
        if flags {
            to.push(FLAGS);
            if !pack_flags(to, row.flags) {
                return Err(Malformed::Side);
            }
        }
        last = State { row, homes };
    }
    Ok(())
}

impl<'a> Trail<'a> {
    pub fn read(read: &mut Reader<'a>) -> Result<Trail<'a>, Short> {
        let len = read.varint()?;
        read.bytes(len as usize).map(Trail)
    }

    pub fn is_region(self) -> bool {
        !self.0.is_empty()
    }

    fn vectors(self) -> [Home; 32] {
        let codes = self.0.first_chunk().copied().unwrap_or([u8::MAX; 32]);
        codes.map(home_of)
    }

    fn states(self) -> impl Iterator<Item = State> + use<'a> {
        let mut read = Reader(self.0.get(32..).unwrap_or_default());
        let mut last = BEFORE;
        core::iter::from_fn(move || {
            last = next(&mut read, &last).ok()?;
            Some(last)
        })
    }

    fn map(self, state: &State) -> RegisterMap {
        let mut map = RegisterMap {
            x: [Home::Slot; 32],
            v: self.vectors(),
            made: Vec::new(),
        };
        for (which, at) in (0..).zip(state.homes) {
            let home = match at {
                At::Home(home) => home,
                At::Made(made) => {
                    map.made.push((which, made));
                    Home::Made
                }
            };
            if let Some(to) = map.x.get_mut(usize::from(which)) {
                *to = home;
            }
        }
        map
    }

    /// The row that holds a host offset, whose number of a map means nothing, and where the registers are there.
    pub fn locate(self, host: u32) -> Option<(Row, RegisterMap)> {
        let before = self.states().take_while(|state| state.row.host <= host);
        before.last().map(|state| (state.row, self.map(&state)))
    }

    /// The same of the first row that starts behind it.
    pub fn behind(self, host: u32) -> Option<(Row, RegisterMap)> {
        let state = self.states().find(|state| state.row.host > host)?;
        Some((state.row, self.map(&state)))
    }

    /// The rows and the maps again.
    pub fn all(self) -> (Vec<Row>, Vec<RegisterMap>) {
        let (mut rows, mut maps) = (Vec::new(), Vec::new());
        for state in self.states() {
            let map = self.map(&state);
            let known = maps.iter().position(|known| *known == map);
            let index = known.unwrap_or(maps.len());
            if index == maps.len() {
                maps.push(map);
            }
            rows.push(Row {
                map: MapId(index as u16 + 1),
                ..state.row
            });
        }
        (rows, maps)
    }
}

fn next(read: &mut Reader<'_>, last: &State) -> Result<State, Short> {
    let State { row, mut homes } = *last;
    let host = row.host.wrapping_add(read.varint()?);
    let word = row.word.wrapping_add_signed(read_signed(read)?);
    let commit = (read.varint()? as u16).wrapping_sub(1);
    let mut flags = row.flags;
    let [changed] = read.array()?;
    for _ in 0..changed {
        let [which] = read.array()?;
        if which == FLAGS {
            flags = read_flags(read)?;
        } else {
            *homes.get_mut(usize::from(which)).ok_or(Short)? = read_home(read)?;
        }
    }
    Ok(State {
        row: Row {
            host,
            word,
            commit,
            flags,
            ..BEFORE.row
        },
        homes,
    })
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    #[test]
    fn a_regions_rows_come_back_as_they_were() {
        let v = [Home::Reg(3); 32];
        let mut x = [Home::Slot; 32];
        (x[0], x[31]) = (Home::Reg(7), Home::Made);
        let made = vec![(31, Made::Sum { reg: 11, add: -16 })];
        let first = RegisterMap { x, v, made };
        [x[0], x[1], x[2], x[3]] = [Home::Made; 4];
        let made = vec![
            (0, Made::Value(i64::MIN)),
            (1, Made::Pc(-8)),
            (2, Made::Added(i32::MIN)),
            (3, Made::Value(-1)),
            (31, Made::Sum { reg: 11, add: 0 }),
            (32, Made::Sum { reg: 1, add: 0 }),
            (33, Made::Kept { word: 7, add: -1 }),
            (34, Made::Value(1 << 40)),
            (35, Made::Register { arm: 31, add: 1 }),
        ];
        let second = RegisterMap { x, v, made };
        let row = |host, word, map, flags, commit| Row {
            host,
            word,
            flags,
            map: MapId(map),
            commit,
            ..BEFORE.row
        };
        let of = |how| FlagsAt::Of {
            how,
            wide: how == How::Add,
        };
        let chain = |count| {
            let compared = |how| Compared { how, wide: true };
            let link = Then {
                cond: 13,
                nzcv: 4,
                compared: compared(How::Sub),
            };
            FlagsAt::Chain {
                first: compared(How::And),
                then: [Some(link), (count == 2).then_some(link)],
            }
        };
        let rows = vec![
            row(0, 9, 1, FlagsAt::Saved, u16::MAX),
            row(4, 5, 2, of(How::Add), 0),
            row(400, 70_000, 2, of(How::And), 77),
            row(401, 3, 2, of(How::And), u16::MAX - 1),
            row(402, 3, 1, FlagsAt::Saved, u16::MAX),
            row(403, 3, 2, chain(1), u16::MAX),
            row(404, 3, 2, chain(2), u16::MAX),
            row(405, 3, 2, FlagsAt::Word, u16::MAX),
        ];
        let maps = vec![first, second];
        let mut bytes = Vec::new();
        pack(&mut bytes, &rows, &maps).unwrap();
        let trail = Trail(&bytes);
        assert_eq!(trail.all(), (rows.clone(), maps.clone()));
        for (index, row) in rows.iter().enumerate() {
            let at = |found: Option<(Row, RegisterMap)>| found.map(|found| (found.0.host, found.1));
            let map = maps[row.map.index().unwrap()].clone();
            assert_eq!(at(trail.locate(row.host)), Some((row.host, map.clone())));
            if let Some(before) = index.checked_sub(1) {
                assert_eq!(at(trail.behind(rows[before].host)), Some((row.host, map)));
                assert_eq!(at(trail.locate(row.host - 1)).unwrap().0, rows[before].host);
            }
        }
        assert!(trail.behind(405).is_none());
    }

    #[test]
    fn rows_that_are_no_regions_are_refused() {
        let map = RegisterMap {
            x: [Home::Slot; 32],
            v: [Home::Slot; 32],
            made: Vec::new(),
        };
        let maps = [map];
        let good = Row {
            map: MapId(1),
            ..BEFORE.row
        };
        let bad = [
            Row { len: 2, ..good },
            Row {
                enter: true,
                ..good
            },
            Row {
                map: MapId::PLAN,
                ..good
            },
            Row {
                flags: FlagsAt::Borrow,
                ..good
            },
        ];
        assert_eq!(pack(&mut Vec::new(), &[good], &maps), Ok(()));
        for row in bad {
            let refused = pack(&mut Vec::new(), &[row], &maps);
            assert_eq!(refused, Err(Malformed::Side), "{row:?}");
        }
        let mut maps = maps;
        maps[0].made = vec![(32, Made::Added(8))];
        let refused = pack(&mut Vec::new(), &[good], &maps);
        assert_eq!(refused, Err(Malformed::Side), "an operand has no place");
    }
}
