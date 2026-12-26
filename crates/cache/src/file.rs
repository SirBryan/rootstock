//! Units in a file, so that the next start need not translate them again (docs/interfaces.md,
//! section 7). A file is made on the user's own computer, and whatever is in it, reading it ends in
//! a unit that passes [`Unit::check`] or in an error.
//!
//! Everything is little-endian, without padding or pointers:
//!
//! | Part | Contents |
//! |---|---|
//! | Header | [`MAGIC`], the [`Identity`], the digest of all that follows |
//! | Index | The number of units, and for each, sorted: the digest of its ARM page, its context, its offset and length |
//! | Units | One after the other |

use alloc::vec::Vec;
use core::ops::Range;

use unit::{
    Ctx, EntryPoint, Exit, FlagsAt, Home, HostFlags, Malformed, MapId, RegisterMap, Reloc, Row,
    Stub, Unit,
};

/// Its last byte is the version of the form.
pub const MAGIC: [u8; 8] = *b"rootstk\x01";

/// A SHA-256. The caller brings the function: the monitor has the CPU's instructions for it.
pub type Digest = [u8; 32];

/// What a file's units were made by and for. A file with another identity is of no use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The translator's version.
    pub translator: u32,
    /// The register plan's number.
    pub plan: u32,
    /// The features of the host's CPU the code uses.
    pub host_features: u64,
    /// The features the guest's ID registers tell of.
    pub guest_features: u64,
}

/// Why a file cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileError {
    /// It is no such file, or of another version of the form.
    Magic,
    Identity,
    /// It is cut short, or was changed.
    Damaged,
}

const INDEX_ROW: usize = 32 + 4 + 8 + 4;

/// The file that holds `units`, each with the digest of the ARM page it was made from. `None` if
/// there are more than it can count.
#[must_use]
pub fn write(
    identity: &Identity,
    units: &[(Digest, Ctx, &Unit)],
    digest: impl Fn(&[u8]) -> Digest,
) -> Option<Vec<u8>> {
    let mut sorted: Vec<&(Digest, Ctx, &Unit)> = units.iter().collect();
    sorted.sort_by_key(|(page, ctx, _)| (*page, *ctx));
    let mut index = Vec::with_capacity(4 + units.len() * INDEX_ROW);
    index.extend(u32::try_from(units.len()).ok()?.to_le_bytes());
    let mut bodies = Vec::new();
    for (page, ctx, unit) in sorted {
        let start = bodies.len();
        put_unit(&mut bodies, unit)?;
        index.extend(page);
        index.extend(ctx.0.to_le_bytes());
        index.extend((start as u64).to_le_bytes());
        index.extend(u32::try_from(bodies.len() - start).ok()?.to_le_bytes());
    }
    index.append(&mut bodies);
    let mut file = MAGIC.to_vec();
    put_identity(&mut file, identity);
    file.extend(digest(&index));
    file.append(&mut index);
    Some(file)
}

/// An open file.
pub struct File<'a> {
    index: &'a [[u8; INDEX_ROW]],
    units: &'a [u8],
}

impl<'a> File<'a> {
    /// Checks the header and the digest of the rest.
    pub fn open(
        bytes: &'a [u8],
        identity: &Identity,
        digest: impl Fn(&[u8]) -> Digest,
    ) -> Result<File<'a>, FileError> {
        let mut read = Reader(bytes);
        if read.array().ok() != Some(MAGIC) {
            return Err(FileError::Magic);
        }
        let mut wanted = Vec::new();
        put_identity(&mut wanted, identity);
        let found = read
            .bytes(wanted.len())
            .map_err(|Short| FileError::Damaged)?;
        if found != wanted {
            return Err(FileError::Identity);
        }
        let sum: Digest = read.array().map_err(|Short| FileError::Damaged)?;
        if digest(read.0) != sum {
            return Err(FileError::Damaged);
        }
        let count = read.u32().map_err(|Short| FileError::Damaged)?;
        let len = (count as usize)
            .checked_mul(INDEX_ROW)
            .ok_or(FileError::Damaged)?;
        let (index, _) = read
            .bytes(len)
            .map_err(|Short| FileError::Damaged)?
            .as_chunks();
        Ok(File {
            index,
            units: read.0,
        })
    }

    /// The units made from the page with this digest, in this context.
    pub fn units(&self, page: &Digest, ctx: Ctx) -> impl Iterator<Item = Result<Unit, Malformed>> {
        let wanted = (*page, ctx);
        let first = self.index.partition_point(|row| index_row(row).0 < wanted);
        let rows = self.index[first..].iter().map(index_row);
        rows.take_while(move |(key, _)| *key == wanted)
            .map(|(_, range)| {
                let bytes = range
                    .and_then(|range| self.units.get(range))
                    .ok_or(Malformed::Code)?;
                let mut read = Reader(bytes);
                let unit = get_unit(&mut read).map_err(|Short| Malformed::Code)?;
                if !read.0.is_empty() {
                    return Err(Malformed::Code);
                }
                unit.check().map(|()| unit)
            })
    }
}

/// A row's page and context, and where its unit is: `None` if that is no range.
fn index_row(row: &[u8; INDEX_ROW]) -> ((Digest, Ctx), Option<Range<usize>>) {
    let number = |range: Range<usize>| {
        row[range]
            .iter()
            .rev()
            .fold(0u64, |value, &byte| value << 8 | u64::from(byte))
    };
    let mut page = [0; 32];
    page.copy_from_slice(&row[..32]);
    let start = usize::try_from(number(36..44)).ok();
    let range = start.and_then(|start| Some(start..start.checked_add(number(44..48) as usize)?));
    ((page, Ctx(number(32..36) as u32)), range)
}

fn put_identity(out: &mut Vec<u8>, identity: &Identity) {
    out.extend(identity.translator.to_le_bytes());
    out.extend(identity.plan.to_le_bytes());
    out.extend(identity.host_features.to_le_bytes());
    out.extend(identity.guest_features.to_le_bytes());
}

/// Each list is its length and then its items.
fn put_unit(out: &mut Vec<u8>, unit: &Unit) -> Option<()> {
    fn list<T>(out: &mut Vec<u8>, items: &[T], put: impl Fn(&mut Vec<u8>, &T)) -> Option<()> {
        out.extend(u32::try_from(items.len()).ok()?.to_le_bytes());
        items.iter().for_each(|item| put(out, item));
        Some(())
    }
    let two = |out: &mut Vec<u8>, a: u32, b: u32| {
        out.extend(a.to_le_bytes());
        out.extend(b.to_le_bytes());
    };
    list(out, &unit.code, |out, &byte| out.push(byte))?;
    list(out, &unit.used, |out, range| {
        two(out, range.start, range.end)
    })?;
    list(out, &unit.entries, |out, entry| {
        two(out, entry.word, entry.host)
    })?;
    list(out, &unit.side, |out, row| {
        two(out, row.host, row.word);
        let (tag, value) = flags_code(row.flags);
        out.extend([row.len, tag, value]);
        out.extend(row.map.0.to_le_bytes());
        out.extend(row.commit.to_le_bytes());
    })?;
    list(out, &unit.maps, |out, map| {
        out.extend(map.x.iter().chain(&map.v).map(|&home| home_code(home)));
    })?;
    list(out, &unit.exits, |out, exit| {
        out.extend(exit.host.to_le_bytes());
        out.extend(exit.target.to_le_bytes());
    })?;
    list(out, &unit.relocs, |out, reloc| {
        let (tag, at, value) = reloc_code(*reloc);
        out.push(tag);
        out.extend(at.to_le_bytes());
        out.extend(value.to_le_bytes());
    })
}

fn get_unit(read: &mut Reader) -> Result<Unit, Short> {
    let code = read.u32()? as usize;
    Ok(Unit {
        code: read.bytes(code)?.to_vec(),
        used: read.list(8, |read| Ok(read.u32()?..read.u32()?))?,
        entries: read.list(8, |read| {
            Ok(EntryPoint {
                word: read.u32()?,
                host: read.u32()?,
            })
        })?,
        side: read.list(15, |read| {
            let (host, word) = (read.u32()?, read.u32()?);
            let [len, tag, value] = read.array()?;
            let flags = flags_of(tag, value).ok_or(Short)?;
            let map = MapId(u16::from_le_bytes(read.array()?));
            Ok(Row {
                host,
                word,
                len,
                flags,
                map,
                commit: u16::from_le_bytes(read.array()?),
            })
        })?,
        maps: read.list(64, |read| {
            let (x, v): ([u8; 32], [u8; 32]) = (read.array()?, read.array()?);
            Ok(RegisterMap {
                x: x.map(home_of),
                v: v.map(home_of),
            })
        })?,
        exits: read.list(12, |read| {
            Ok(Exit {
                host: read.u32()?,
                target: i64::from_le_bytes(read.array()?),
            })
        })?,
        relocs: read.list(13, |read| {
            let [tag] = read.array()?;
            reloc_of(tag, read.u32()?, i64::from_le_bytes(read.array()?)).ok_or(Short)
        })?,
    })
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

/// No host has a register 255.
const SLOT: u8 = u8::MAX;

fn home_code(home: Home) -> u8 {
    match home {
        Home::Reg(number) => number,
        Home::Slot => SLOT,
    }
}

fn home_of(code: u8) -> Home {
    if code == SLOT {
        Home::Slot
    } else {
        Home::Reg(code)
    }
}

fn reloc_code(reloc: Reloc) -> (u8, u32, i64) {
    match reloc {
        Reloc::GuestPc { at, add } => (0, at, add),
        Reloc::Known { at, id } => (1, at, id.into()),
        Reloc::Stub { at, id } => (2, at, stub_code(id).into()),
    }
}

fn reloc_of(tag: u8, at: u32, value: i64) -> Option<Reloc> {
    Some(match tag {
        0 => Reloc::GuestPc { at, add: value },
        1 => Reloc::Known {
            at,
            id: value.try_into().ok()?,
        },
        2 => Reloc::Stub {
            at,
            id: stub_of(value.try_into().ok()?)?,
        },
        _ => return None,
    })
}

/// The stubs without a number, by their code. A new one goes to the end.
const STUBS: [Stub; 19] = [
    Stub::Lookup,
    Stub::Link,
    Stub::Svc,
    Stub::Hvc,
    Stub::Brk,
    Stub::Undefined,
    Stub::Eret,
    Stub::SysRead,
    Stub::SysWrite,
    Stub::Tlbi,
    Stub::Ic,
    Stub::Dc,
    Stub::At,
    Stub::DsbIsh,
    Stub::Isb,
    Stub::Wfi,
    Stub::Wfe,
    Stub::Sev,
    Stub::Yield,
];
const OP: u32 = 1 << 16;
const MEM: u32 = 2 << 16;

fn stub_code(stub: Stub) -> u32 {
    match stub {
        Stub::Lookup => 0,
        Stub::Link => 1,
        Stub::Svc => 2,
        Stub::Hvc => 3,
        Stub::Brk => 4,
        Stub::Undefined => 5,
        Stub::Eret => 6,
        Stub::SysRead => 7,
        Stub::SysWrite => 8,
        Stub::Tlbi => 9,
        Stub::Ic => 10,
        Stub::Dc => 11,
        Stub::At => 12,
        Stub::DsbIsh => 13,
        Stub::Isb => 14,
        Stub::Wfi => 15,
        Stub::Wfe => 16,
        Stub::Sev => 17,
        Stub::Yield => 18,
        Stub::Op(number) => OP | u32::from(number),
        Stub::Mem(number) => MEM | u32::from(number),
    }
}

fn stub_of(code: u32) -> Option<Stub> {
    let number = code as u16;
    match code & !0xffff {
        0 => STUBS.get(code as usize).copied(),
        OP => Some(Stub::Op(number)),
        MEM => Some(Stub::Mem(number)),
        _ => None,
    }
}

/// The bytes end too early, or hold a value that means nothing.
struct Short;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Result<&'a [u8], Short> {
        let (bytes, rest) = self.0.split_at_checked(len).ok_or(Short)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Short> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or(Short)?;
        self.0 = rest;
        Ok(*bytes)
    }

    fn u32(&mut self) -> Result<u32, Short> {
        self.array().map(u32::from_le_bytes)
    }

    /// A list of items of `size` bytes. It takes no memory for more than the bytes can hold.
    fn list<T>(
        &mut self,
        size: usize,
        get: impl Fn(&mut Reader<'a>) -> Result<T, Short>,
    ) -> Result<Vec<T>, Short> {
        let count = self.u32()? as usize;
        let mut items = Reader(self.bytes(count.checked_mul(size).ok_or(Short)?)?);
        let mut list = Vec::with_capacity(count);
        for _ in 0..count {
            list.push(get(&mut items)?);
        }
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    const IDENTITY: Identity = Identity {
        translator: 1,
        plan: 2,
        host_features: 3,
        guest_features: 4,
    };

    /// Enough of a digest to notice a changed byte.
    fn digest(bytes: &[u8]) -> Digest {
        let sum = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |sum, &byte| {
            (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
        let mut digest = [0; 32];
        digest[..8].copy_from_slice(&sum.to_le_bytes());
        digest
    }

    /// A unit with every kind of flags, home, stub and relocation.
    fn full(target: i64) -> Unit {
        let flags = [
            FlagsAt::Saved,
            FlagsAt::Borrow,
            FlagsAt::Carry,
            FlagsAt::Logic,
            FlagsAt::FpCompare { swapped: false },
            FlagsAt::FpCompare { swapped: true },
            FlagsAt::SavedAnd(HostFlags(0x41)),
        ];
        let row = |(at, &flags): (u32, _)| Row {
            host: at,
            word: 3 + at,
            len: 2,
            flags,
            map: MapId(at as u16 % 2),
            commit: 0x1234,
        };
        let stubs = STUBS
            .into_iter()
            .chain([Stub::Op(0), Stub::Op(u16::MAX), Stub::Mem(7)]);
        let mut relocs: Vec<Reloc> = stubs.map(|id| Reloc::Stub { at: 8, id }).collect();
        relocs.extend([
            Reloc::GuestPc { at: 8, add: -4 },
            Reloc::Known {
                at: 8,
                id: u32::MAX,
            },
        ]);
        let mut x = [Home::Slot; 32];
        x[0] = Home::Reg(3);
        Unit {
            code: vec![0, 0, 0, unit::JMP, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            used: vec![3..9, 9..11],
            entries: vec![
                EntryPoint { word: 3, host: 0 },
                EntryPoint { word: 9, host: 7 },
            ],
            side: (0..).zip(&flags).map(row).collect(),
            maps: vec![RegisterMap {
                x,
                v: [Home::Reg(31); 32],
            }],
            exits: vec![Exit { host: 3, target }],
            relocs,
        }
    }

    #[test]
    fn units_come_back_as_they_were_by_page_and_context() {
        let (a, b, c) = (full(-16), full(i64::MAX), full(4));
        let (one, two) = ([1; 32], [2; 32]);
        let units = [
            (two, Ctx(1), &a),
            (one, Ctx(0), &b),
            (two, Ctx(0), &c),
            (one, Ctx(0), &a),
        ];
        let bytes = write(&IDENTITY, &units, digest).unwrap();
        let file = File::open(&bytes, &IDENTITY, digest).unwrap();
        let get = |page, ctx| {
            file.units(&page, ctx)
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        assert_eq!(get(one, Ctx(0)), [b, a.clone()]);
        assert_eq!(get(two, Ctx(0)), [c]);
        assert_eq!(get(two, Ctx(1)), [a]);
        assert_eq!(get(one, Ctx(1)), []);
        assert_eq!(get([3; 32], Ctx(0)), []);
    }

    #[test]
    fn a_file_of_another_kind_or_with_a_changed_byte_is_refused() {
        let unit = full(0);
        let bytes = write(&IDENTITY, &[([1; 32], Ctx(0), &unit)], digest).unwrap();
        let open = |bytes: &[u8]| File::open(bytes, &IDENTITY, digest).err();
        assert_eq!(open(&bytes), None);
        for at in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[at] ^= 0x10;
            let error = match at {
                0..8 => FileError::Magic,
                8..32 => FileError::Identity,
                _ => FileError::Damaged,
            };
            assert_eq!(open(&changed), Some(error), "byte {at}");
            assert!(open(&bytes[..at]).is_some(), "{at} bytes");
        }
    }

    /// With a digest that passes everything, as if the file had been made so.
    #[test]
    fn no_contents_make_the_reader_fail_otherwise_than_with_an_error() {
        let blind = |_: &[u8]| [0; 32];
        let (unit, page) = (full(0), [1; 32]);
        let bytes = write(&IDENTITY, &[(page, Ctx(0), &unit)], blind).unwrap();
        for at in 8 + 24 + 32..bytes.len() {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut changed = bytes.clone();
                changed[at] = value;
                let Ok(file) = File::open(&changed, &IDENTITY, blind) else {
                    continue;
                };
                for unit in file.units(&page, Ctx(0)).flatten() {
                    assert_eq!(unit.check(), Ok(()));
                }
            }
        }
    }
}
