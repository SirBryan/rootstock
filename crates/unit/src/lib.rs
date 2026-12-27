//! A unit: a piece of translated code as the translator writes it, the cache places it and the
//! monitor reads it back (docs/interfaces.md, section 5).
//!
//! Nothing in a unit depends on where it will run but through a [`Reloc`] or an [`Exit`], so the same
//! bytes serve every address, every process and the file.
#![no_std]
extern crate alloc;

use alloc::vec::Vec;
use core::ops::{Range, RangeInclusive};

/// What a translation depends on beyond the bytes it was made from. A new dependency is a new bit
/// here, never an assumption. PAN is none: the CPU checks it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Ctx(pub u32);

impl Ctx {
    /// The code runs at EL1, in ring 0.
    pub const EL1: Ctx = Ctx(1 << 0);
    /// Floating point and NEON trap.
    pub const FP_TRAPPED: Ctx = Ctx(1 << 1);
    /// Data addresses of the low half carry a tag in their top byte.
    pub const TBI: Ctx = Ctx(1 << 2);
    /// One ARM instruction, then an exception.
    pub const SINGLE_STEP: Ctx = Ctx(1 << 3);
    /// FPCR.FZ: denormal numbers are taken for zero.
    pub const FP_FLUSH: Ctx = Ctx(1 << 4);
    /// FPCR.DN: a NaN that comes out is always the same one.
    pub const FP_ONE_NAN: Ctx = Ctx(1 << 5);
    /// FPCR.FZ16 or FPCR.AHP: numbers of 16 bits are not as the CPU has them.
    pub const FP_HALF: Ctx = Ctx(1 << 6);
    /// SCTLR_EL1.WXN: a page that can be written is not executed. No unit differs by it, but which ones may
    /// be entered does.
    pub const WXN: Ctx = Ctx(1 << 7);

    /// Whether every bit of `bits` is set.
    #[must_use]
    pub const fn has(self, bits: Ctx) -> bool {
        self.0 & bits.0 == bits.0
    }

    /// Both sets of bits.
    #[must_use]
    pub const fn with(self, bits: Ctx) -> Ctx {
        Ctx(self.0 | bits.0)
    }
}

/// An address space: an ASID with the tables of one low half, a [region](SpaceId::region), [`SpaceId::GLOBAL`] for
/// what every one of them shares, or [`SpaceId::FLAT`].
///
/// Two vCPUs may use one ASID for different tables at the same time (without `TTBR.CnP`), and macOS does,
/// as it has fewer ASIDs than programs. So the ASID alone does not say what is at an address.
///
/// The low half, too, has pages that are the same for many ASIDs, such as the libraries that macOS gives all
/// programs. But not every program has them, and some have others there. So each vCPU is in one region or in
/// none, and its own code may lead into the region's, where its tables do (`state::Parts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct SpaceId(pub u32);

impl SpaceId {
    /// The kernel: what every space shares.
    pub const GLOBAL: SpaceId = SpaceId(u32::MAX);
    /// While the MMU is off, and every address is the memory's. It shares nothing, and is no ASID's.
    pub const FLAT: SpaceId = SpaceId(1 << 30);
    /// An ASID's spaces are next to each other.
    const ASID: u32 = 14;
    const NUMBER: u32 = 6;
    const FIRST_SHARED: u32 = 1 << 31;
    /// The bits of an address inside of a [part](SpaceId::part).
    pub const PART_BITS: u32 = 25;
    const LAST_REGION: u32 = (1 << SpaceId::NUMBER) - 1;

    /// That of an ASID with one of the tables it is used for, which has this number among them, on a vCPU in no
    /// region.
    #[must_use]
    pub const fn own(asid: u16, number: u8) -> SpaceId {
        SpaceId((asid as u32) << SpaceId::ASID | (number as u32) << SpaceId::NUMBER)
    }

    /// The same on a vCPU in the region of this number, up to 63. 0 is none.
    #[must_use]
    pub const fn within(self, region: u8) -> SpaceId {
        assert!(self.0 < SpaceId::FLAT.0 && region as u32 <= SpaceId::LAST_REGION);
        SpaceId(self.0 & !SpaceId::LAST_REGION | region as u32)
    }

    /// The same in every region and in none.
    #[must_use]
    pub const fn in_any(self) -> RangeInclusive<SpaceId> {
        assert!(self.0 < SpaceId::FLAT.0);
        self.within(0)..=SpaceId(self.0 | SpaceId::LAST_REGION)
    }

    /// What all ASIDs share on a vCPU in this region, in the low half.
    #[must_use]
    pub const fn region(number: u8) -> SpaceId {
        assert!(number != 0 && number as u32 <= SpaceId::LAST_REGION);
        SpaceId(SpaceId::FIRST_SHARED | number as u32)
    }

    /// The number of the piece of the low half with this address, whose tables of the last level are one or another in a
    /// region: of 32 MiB, as one table has with pages of 16 KiB. Pieces 8 GiB apart have the same number.
    #[must_use]
    pub const fn part(va: u64) -> u8 {
        (va >> SpaceId::PART_BITS) as u8
    }

    /// The ASID of one that is a program's.
    #[must_use]
    pub const fn asid(self) -> u16 {
        (self.0 >> SpaceId::ASID) as u16
    }

    /// The number of the region that this is.
    #[must_use]
    pub const fn as_region(self) -> Option<u8> {
        let number = self.0 ^ SpaceId::FIRST_SHARED;
        if number <= SpaceId::LAST_REGION {
            Some(number as u8)
        } else {
            None
        }
    }

    /// What others share with this one: its region's code, or the kernel's if it is in none.
    #[must_use]
    pub const fn shared(self) -> SpaceId {
        let region = self.0 & SpaceId::LAST_REGION;
        if self.0 == SpaceId::FLAT.0 {
            self
        } else if self.0 == SpaceId::GLOBAL.0 || region == 0 {
            SpaceId::GLOBAL
        } else {
            SpaceId::region(region as u8)
        }
    }

    /// Whether code of this space may go on to code of `to`: where a vCPU runs the first, the other is its as well, but
    /// for a region's, which only is where the vCPU's [part](SpaceId::part) of it is the region's: a gate asks.
    #[must_use]
    pub const fn leads_to(self, to: SpaceId) -> bool {
        self.0 == to.0
            || to.0 == SpaceId::GLOBAL.0 && self.0 != SpaceId::FLAT.0
            || self.0 < SpaceId::FLAT.0
                && to.0 == SpaceId::FIRST_SHARED | self.0 & SpaceId::LAST_REGION
                && self.0 & SpaceId::LAST_REGION != 0
    }

    /// The spaces that code of this one may go straight to, itself first.
    pub fn reaches(self) -> impl Iterator<Item = SpaceId> {
        let region = (self.0 & SpaceId::LAST_REGION) as u8;
        let region = (self.0 < SpaceId::FLAT.0 && region != 0).then(|| SpaceId::region(region));
        let global = (self != SpaceId::GLOBAL && self != SpaceId::FLAT).then_some(SpaceId::GLOBAL);
        [Some(self), region, global].into_iter().flatten()
    }

    /// All that an ASID can have.
    #[must_use]
    pub const fn all_of(asid: u16) -> RangeInclusive<SpaceId> {
        let first = SpaceId::own(asid, 0);
        first..=SpaceId(first.0 | ((1 << SpaceId::ASID) - 1))
    }
}

/// Which x86 flags of EFLAGS hold ARM flags; the rest are in the saved form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct HostFlags(pub u8);

/// Where NZCV is at some point of a unit. `state` turns it into ARM's form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagsAt {
    /// In `Cpu.flags`.
    Saved,
    /// In EFLAGS as `cmp` leaves them: CF is the inverse of C.
    Borrow,
    /// In EFLAGS as `add` leaves them.
    Carry,
    /// N and Z in EFLAGS; C and V are 0.
    Logic,
    /// In EFLAGS as `ucomisd` leaves them.
    FpCompare {
        /// The operands were exchanged.
        swapped: bool,
    },
    /// In `Cpu.flags`, and these in EFLAGS as well.
    SavedAnd(HostFlags),
}

/// Where an ARM register is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home {
    /// In the host register with this number.
    Reg(u8),
    /// In its place in `Cpu`.
    Slot,
    /// Nowhere: it is the smallest of the 16 bytes in the vector register of the host with this number, and
    /// zeros above that. Whoever takes the registers from a stop works it out. A vCPU goes on in a row that
    /// says so only with the host's registers as they were.
    Smallest(u8),
}

/// Where every ARM register is at some point of a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterMap {
    /// X0 to X30, then SP.
    pub x: [Home; 32],
    /// V0 to V31.
    pub v: [Home; 32],
}

/// A row's register map: [`MapId::PLAN`], or an index into [`Unit::maps`] plus one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct MapId(pub u16);

impl MapId {
    /// Every register is where the machine's plan puts it.
    pub const PLAN: MapId = MapId(0);

    /// The index into [`Unit::maps`], or `None` for the plan.
    #[must_use]
    pub const fn index(self) -> Option<usize> {
        (self.0 as usize).checked_sub(1)
    }
}

/// The host code of one ARM instruction, or of a group fused into one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// Its first byte. It ends where the next row starts.
    pub host: u32,
    /// The word it was made from, counted from the request's first.
    pub word: u32,
    /// How many ARM instructions it is.
    pub len: u8,
    /// Where NZCV is at its start.
    pub flags: FlagsAt,
    /// Where the registers are at its start.
    pub map: MapId,
    /// From this byte of the row on, the instruction must not be started again.
    pub commit: u16,
}

/// The row that holds the host offset `host`, in a table sorted by host offset.
#[must_use]
pub fn locate(side: &[Row], host: u32) -> Option<&Row> {
    side.get(
        side.partition_point(|row| row.host <= host)
            .checked_sub(1)?,
    )
}

/// Where a unit can be entered: registers in the plan, flags saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryPoint {
    /// The ARM word, counted from the request's first.
    pub word: u32,
    /// Its host code.
    pub host: u32,
}

/// A direct branch that leaves the unit: a `jmp`, a `call` or a conditional jump with a displacement of 4 bytes,
/// which the cache writes while other CPUs may be running it. So the displacement, at `host + 1`, is 4-aligned.
///
/// The code it goes to is entered in the plan with the flags saved, so a branch where something is to be done on
/// the way goes to a `jmp` behind that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    /// The last byte of the opcode.
    pub host: u32,
    /// The ARM address it goes to, in bytes from the request's first word.
    pub target: i64,
    /// `rax` has that address. So where the unit may not be linked to it, as the code there is not for all who run this
    /// unit, the branch goes to [`Stub::Lookup`] from then on.
    pub in_rax: bool,
}

/// Where translated code asks the runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stub {
    /// `rax` is an ARM address: find or make its code, and go there.
    Lookup,
    /// The same where a gate was shut: the vCPU may not run the code that the lookup tables have for the address, which
    /// is its region's.
    Walk,
    /// `rax` is the number of an exit that is not linked yet.
    Link,
    Svc,
    Hvc,
    Brk,
    Undefined,
    Eret,
    /// An instruction that needs floating point or NEON, in a unit where they trap.
    FloatTrapped,
    /// A system register that is not a plain field of `Vcpu`.
    SysRead,
    SysWrite,
    Tlbi,
    Ic,
    Dc,
    At,
    /// Where queued maintenance must be finished.
    DsbIsh,
    Wfi,
    Wfe,
    Sev,
    Yield,
    /// `rax` is the ARM address that a branch goes to, by a pointer that led elsewhere when the unit was made.
    Moved,
    /// Only has the host follow the page tables, if a unit has written another register of them (`Private::switched`). The
    /// instruction that found out begins again, or does without.
    Tables,
    /// A rare operation without a memory access. 0: all that the instruction does.
    Op(u16),
    /// A rare form of a memory access.
    Mem(u16),
}

/// A place in the code that depends on where the unit runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reloc {
    /// 8 bytes at `at`: the ARM address of the request's first word, plus `add`.
    GuestPc { at: u32, add: i64 },
    /// A 4-byte displacement at `at`, counted from its end, to a stub.
    Stub { at: u32, id: Stub },
    /// The same, to a known function of the runtime.
    Known { at: u32, id: u32 },
    /// 4 bytes at `at` that are `add` more in a unit of a region: it looks into another lookup table.
    Region { at: u32, add: u32 },
}

/// Some of the words of a page of 16 KiB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words(pub [u64; Words::MOST / 64]);

impl Words {
    /// How many the page has.
    pub const MOST: usize = 4096;
    pub const NONE: Words = Words([0; Words::MOST / 64]);
    pub const ALL: Words = Words([!0; Words::MOST / 64]);

    #[must_use]
    pub fn has(&self, word: u32) -> bool {
        let words = self.0.get(word as usize / 64);
        words.is_some_and(|words| words >> (word % 64) & 1 != 0)
    }

    /// Adds a word, if the page has it.
    pub fn add(&mut self, word: u32) {
        if let Some(words) = self.0.get_mut(word as usize / 64) {
            *words |= 1 << (word % 64);
        }
    }
}

/// A piece of translated code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unit {
    /// The host code.
    pub code: Vec<u8>,
    /// The words it was made from, sorted: what must not change.
    pub used: Vec<Range<u32>>,
    /// Sorted by word.
    pub entries: Vec<EntryPoint>,
    /// Sorted by host offset.
    pub side: Vec<Row>,
    /// The register maps the rows name, beside the plan.
    pub maps: Vec<RegisterMap>,
    pub exits: Vec<Exit>,
    pub relocs: Vec<Reloc>,
}

/// What is wrong with a unit. One read from a file may be anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Malformed {
    /// No code, or 2 GiB of it or more.
    Code,
    /// The words are not sorted, or a range is empty.
    Used,
    /// There is no entry, or one is out of order, outside the code or of a word not used.
    Entries,
    /// A row is out of order, outside the code, of a word not used, or names no map.
    Side,
    /// An exit is outside the code, misaligned, or not a branch by 4 bytes.
    Exits,
    /// A relocation is outside the code.
    Relocs,
}

/// The first byte of `jmp rel32`.
pub const JMP: u8 = 0xe9;
/// The first byte of `call rel32`.
pub const CALL: u8 = 0xe8;
/// The first byte of a conditional jump by 4 bytes. The second one is `0x80` with the condition.
pub const JCC: u8 = 0x0f;

impl Unit {
    /// Checks everything that placing and reading the unit rely on. It says nothing about whether the
    /// code is right.
    pub fn check(&self) -> Result<(), Malformed> {
        let len = u32::try_from(self.code.len()).map_err(|_| Malformed::Code)?;
        require(len > 0 && len <= i32::MAX as u32, Malformed::Code)?;
        let inside = |at: u32, size: u32| at.checked_add(size).is_some_and(|end| end <= len);

        require(
            self.used.iter().all(|range| range.start < range.end),
            Malformed::Used,
        )?;
        require(
            self.used.is_sorted_by(|a, b| a.end <= b.start),
            Malformed::Used,
        )?;

        require(!self.entries.is_empty(), Malformed::Entries)?;
        require(
            self.entries.is_sorted_by(|a, b| a.word < b.word),
            Malformed::Entries,
        )?;
        let good = |entry: &EntryPoint| inside(entry.host, 1) && self.uses(entry.word);
        require(self.entries.iter().all(good), Malformed::Entries)?;

        require(
            self.side.is_sorted_by(|a, b| a.host < b.host),
            Malformed::Side,
        )?;
        let map = |row: &Row| row.map.index().is_none_or(|index| index < self.maps.len());
        let good = |row: &Row| inside(row.host, 1) && self.uses(row.word) && map(row);
        require(self.side.iter().all(good), Malformed::Side)?;

        let good = |exit: &Exit| {
            inside(exit.host, 5) && exit.host % 4 == 3 && self.branches_at(exit.host as usize)
        };
        require(self.exits.iter().all(good), Malformed::Exits)?;

        let good = |reloc: &Reloc| match *reloc {
            Reloc::GuestPc { at, .. } => inside(at, 8),
            Reloc::Stub { at, .. } | Reloc::Known { at, .. } | Reloc::Region { at, .. } => {
                inside(at, 4)
            }
        };
        require(self.relocs.iter().all(good), Malformed::Relocs)
    }

    /// Whether the last byte of an exit's opcode is at `host`.
    fn branches_at(&self, host: usize) -> bool {
        match self.code[host] {
            JMP | CALL => true,
            0x80..=0x8f => host > 0 && self.code[host - 1] == JCC,
            _ => false,
        }
    }

    /// Whether the unit was made from `word`.
    #[must_use]
    pub fn uses(&self, word: u32) -> bool {
        let next = self.used.partition_point(|range| range.end <= word);
        self.used
            .get(next)
            .is_some_and(|range| range.contains(&word))
    }
}

fn require(holds: bool, or: Malformed) -> Result<(), Malformed> {
    if holds { Ok(()) } else { Err(or) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn a_space_leads_to_what_it_shares_alone() {
        let own = SpaceId::own(5, 2);
        let there = own.within(1);
        assert!(own.in_any().contains(&there) && SpaceId::all_of(5).contains(&there));
        assert!(!SpaceId::own(5, 1).in_any().contains(&there));
        let (region, global) = (SpaceId::region(1), SpaceId::GLOBAL);
        assert!(there.leads_to(region) && there.leads_to(global) && region.leads_to(global));
        for (from, to) in [
            (own, region),
            (own, there),
            (region, there),
            (global, region),
            (global, own),
            (SpaceId::region(2), region),
            (SpaceId::FLAT, region),
            (SpaceId::FLAT, global),
        ] {
            assert!(!from.leads_to(to), "{from:?} to {to:?}");
        }
        assert_eq!(region.as_region(), Some(1));
        let none = [own, there, global, SpaceId::FLAT];
        assert_eq!(none.map(SpaceId::as_region), [None; 4]);
        assert_eq!((there.within(0), there.asid()), (own, 5));
        let shared = [own, there, region, global, SpaceId::FLAT].map(SpaceId::shared);
        assert_eq!(shared, [global, region, region, global, SpaceId::FLAT]);
    }

    fn row(host: u32, word: u32) -> Row {
        Row {
            host,
            word,
            len: 1,
            flags: FlagsAt::Saved,
            map: MapId::PLAN,
            commit: 0,
        }
    }

    fn good() -> Unit {
        Unit {
            code: vec![0x90, 0x90, 0x90, JMP, 0, 0, 0, 0],
            used: vec![2..4, 6..7],
            entries: vec![EntryPoint { word: 2, host: 0 }],
            side: vec![row(0, 2), row(2, 3), row(3, 6)],
            exits: vec![Exit {
                host: 3,
                target: -8,
                in_rax: false,
            }],
            ..Unit::default()
        }
    }

    #[test]
    fn an_offset_belongs_to_the_row_it_is_in() {
        let side = [row(4, 0), row(9, 1)];
        assert_eq!(locate(&side, 3), None);
        assert_eq!(locate(&side, 4).unwrap().word, 0);
        assert_eq!(locate(&side, 8).unwrap().word, 0);
        assert_eq!(locate(&side, 9).unwrap().word, 1);
        assert_eq!(locate(&side, 900).unwrap().word, 1);
    }

    #[test]
    fn only_the_words_in_its_ranges_are_used() {
        let used: Vec<u32> = (0..10).filter(|&word| good().uses(word)).collect();
        assert_eq!(used, [2, 3, 6]);
    }

    #[test]
    fn an_exit_is_a_jump_a_call_or_a_conditional_jump() {
        for (opcode, checked) in [
            ([0x90, JMP], Ok(())),
            ([0x90, CALL], Ok(())),
            ([JCC, 0x84], Ok(())),
            ([0x90, 0x84], Err(Malformed::Exits)),
            ([JCC, 0x90], Err(Malformed::Exits)),
        ] {
            let mut unit = good();
            unit.code[2..4].copy_from_slice(&opcode);
            assert_eq!(unit.check(), checked, "{opcode:x?}");
        }
    }

    #[test]
    fn a_unit_that_would_break_its_reader_is_refused() {
        type Damage = fn(&mut Unit);
        let cases: &[(Damage, Malformed)] = &[
            (|u| u.code.clear(), Malformed::Code),
            (|u| u.used[1] = 3..5, Malformed::Used),
            (|u| u.used[0] = 3..3, Malformed::Used),
            (|u| u.entries.clear(), Malformed::Entries),
            (|u| u.entries[0].host = 8, Malformed::Entries),
            (|u| u.entries[0].word = 5, Malformed::Entries),
            (|u| u.side[1].host = 0, Malformed::Side),
            (|u| u.side[1].word = 4, Malformed::Side),
            (|u| u.side[1].map = MapId(1), Malformed::Side),
            (|u| u.exits[0].host = 4, Malformed::Exits),
            (|u| u.exits[0].host = u32::MAX, Malformed::Exits),
            (|u| u.code[3] = 0x90, Malformed::Exits),
            (
                |u| u.relocs.push(Reloc::GuestPc { at: 1, add: 0 }),
                Malformed::Relocs,
            ),
            (
                |u| {
                    u.relocs.push(Reloc::Known {
                        at: u32::MAX,
                        id: 0,
                    })
                },
                Malformed::Relocs,
            ),
        ];
        assert_eq!(good().check(), Ok(()));
        for (at, (damage, error)) in cases.iter().enumerate() {
            let mut unit = good();
            damage(&mut unit);
            assert_eq!(unit.check(), Err(*error), "case {at}");
        }
    }
}
