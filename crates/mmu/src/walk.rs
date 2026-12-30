//! From an ARM virtual address to the page behind it, or to the fault an ARM CPU raises.
use core::cell::Cell;
use core::ops::RangeInclusive;

use el1::{Access, Attributes, Fault, Leaf, Level, Reason};

use crate::regime::{Half, Regime};

/// Memory that holds page tables.
pub trait Tables {
    /// The eight bytes at physical address `at`, a multiple of eight, read at once. `None`: there is
    /// no memory.
    fn read(&self, at: u64) -> Option<u64>;

    /// The same of eight in a row, from a multiple of 64 on. Each is read at once, in any order.
    fn read_line(&self, at: u64) -> Option<[u64; 8]> {
        let mut line = [0; 8];
        for (word, at) in line.iter_mut().zip((at..).step_by(8)) {
            *word = self.read(at)?;
        }
        Some(line)
    }
}

impl<T: Tables + ?Sized> Tables for &T {
    fn read(&self, at: u64) -> Option<u64> {
        (**self).read(at)
    }

    fn read_line(&self, at: u64) -> Option<[u64; 8]> {
        (**self).read_line(at)
    }
}

/// The most levels that tables have.
pub(crate) const LEVELS: usize = 4;

/// So many pages lie side by side in what a fault fills at once, its own among them: see [`Noted::beside`].
pub(crate) const TOGETHER: usize = 4;

/// Those beside a page.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Beside {
    /// Which of the [`TOGETHER`] it is, a bit for each.
    there: u32,
    /// Where the entry of the first one lies, and its address.
    at: u64,
    va: u64,
    /// The size of each, in address bits.
    bits: u32,
    /// What the entries of those that are there said.
    words: [u64; TOGETHER],
}

impl Beside {
    fn each(&self) -> impl Iterator<Item = (u64, u64)> {
        let mut left = self.there;
        core::iter::from_fn(move || {
            let n = left.trailing_zeros();
            let word = *self.words.get(n as usize)?;
            left &= left - 1;
            Some((n.into(), word))
        })
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.there == 0
    }

    /// Each with its address and its physical one.
    pub(crate) fn pages(&self) -> impl Iterator<Item = (u64, u64)> {
        let address = ones(self.bits, 48);
        self.each()
            .map(move |(n, word)| (self.va + (n << self.bits), word & address))
    }

    /// Where the entry of each lies, and what it said.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (u64, u64)> {
        self.each().map(|(n, word)| (self.at + n * 8, word))
    }

    /// Whether all that was read is still so.
    pub(crate) fn is_same(&self, tables: &impl Tables) -> bool {
        self.entries()
            .all(|(at, word)| tables.read(at) == Some(word))
    }
}

/// Tables that note what one [`walk`] reads of them. The same walk would read just that again, one word after the other, as
/// long as each is the same: so if all are, it would end the same. It is made at each fault, so it has room for a walk and no more: that is cleared
/// by a few stores, and twice as much by a call.
pub(crate) struct Noted<'a, T> {
    tables: &'a T,
    words: [Cell<(u64, Option<u64>)>; LEVELS],
    count: Cell<usize>,
}

impl<'a, T: Tables> Noted<'a, T> {
    pub(crate) fn new(tables: &'a T) -> Noted<'a, T> {
        Noted {
            tables,
            words: [const { Cell::new((0, None)) }; LEVELS],
            count: Cell::new(0),
        }
    }

    /// Where all is that was read.
    pub(crate) fn places(&self) -> impl Iterator<Item = u64> {
        let read = self.words.iter().take(self.count.get());
        read.map(|word| word.get().0)
    }

    /// What was read of so many bytes: each word that is there, and where it is.
    pub(crate) fn within(&self, first: u64, bytes: u64) -> impl Iterator<Item = (u64, u64)> {
        let read = self.words.iter().take(self.count.get()).map(Cell::get);
        read.filter_map(move |(at, word)| (at.wrapping_sub(first) < bytes).then_some((at, word?)))
    }

    /// Whether all that was read is still so.
    pub(crate) fn is_same(&self) -> bool {
        let mut read = self.words.iter().take(self.count.get()).map(Cell::get);
        read.all(|(at, word)| self.tables.read(at) == word)
    }

    fn note(&self, at: u64, word: Option<u64>) {
        let count = self.count.get();
        self.words[count].set((at, word));
        self.count.set(count + 1);
    }

    /// Behind a walk that ended at `leaf`: the other pages of the [`TOGETHER`] around it, as far as their entries say of them just
    /// what its own says of it, but for the address. So each is there, has been accessed, and has the same rights, attributes and
    /// ASID, by its own word. They lie beside the one just read, and are to be looked at again like that.
    pub(crate) fn beside(&self, leaf: &Leaf, pa_bits: u32) -> Beside {
        let mut beside = Beside::default();
        let (at, word) = match self.words[self.count.get().saturating_sub(1)].get() {
            // Not one of a run: its address is that of the whole, and so is `leaf`. Nor a device's: what lies beside it may be no plain
            // memory, where this is.
            (at, Some(word)) if leaf.level == 3 && word & RUN == 0 && !leaf.allows.device => {
                (at, word)
            }
            _ => return beside,
        };
        let address = ones(leaf.bits, 48);
        let mine = at / 8 % TOGETHER as u64;
        beside.at = at - mine * 8;
        beside.va = leaf.va - (mine << leaf.bits);
        beside.bits = leaf.bits;
        for (n, to) in (0..).zip(&mut beside.words) {
            if n == mine {
                continue;
            }
            let Some(other) = self.tables.read(beside.at + n * 8) else {
                continue;
            };
            let is_like = (other ^ word) & LastTable::SAYS & !address == 0;
            if is_like && other & address & !ones(0, pa_bits) == 0 {
                *to = other;
                beside.there |= 1 << n;
            }
        }
        beside
    }
}

impl<T: Tables> Tables for Noted<'_, T> {
    fn read(&self, at: u64) -> Option<u64> {
        let word = self.tables.read(at);
        let count = self.count.get();
        assert!(count < LEVELS, "a walk of more than {count} levels");
        self.note(at, word);
        word
    }
}

/// How a [`walk`] got to a table of the last level, for later ones of addresses that this table is for too.
///
/// It says nothing of what is there now, so nobody has to be told of a `TLBI`. Whoever goes along it reads all of its entries
/// again, and takes it only if each is what it was: by the registers, a walk begins at the first of them, and each says where the
/// next is. So it is the walk that a new one would be, without the time that a CPU waits for one entry to know where the next is.
/// A table that has been given up since, and holds something else now, is not on it: one of the entries has led elsewhere since.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Path {
    /// Where it begins, and the width that physical addresses had: they are all that a walk takes from the registers on its way.
    first: Table,
    pa_bits: u32,
    /// The entries on it, each with its address, as many as are not 0: one of a table never is.
    entries: [(u64, u64); LEVELS - 1],
    /// Where it ends, as in [`Walker::last`].
    last: (u64, Table),
}

/// A whole [`walk`] for data and where it led, for later ones of the same mapping. It stands for them as a [`Path`] does: only
/// where the registers say the same of these addresses, and each entry on it is read again and is what it was.
///
/// It is asked behind each exit of the VM, where the CPU has forgotten which way its branches go. So it has few.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Known {
    /// [`Regime::says`] of these addresses.
    says: [u64; 4],
    /// The last ones are there more than once if they are fewer.
    entries: [(u64, u64); LEVELS],
    pub(crate) leaf: Leaf,
    /// Whether it was EL0's, which has no way at all into some halves.
    user: bool,
    /// What it allows: a bit for each [`Known::may`].
    may: u8,
}

impl Known {
    fn may(write: bool, pan: bool) -> u8 {
        1 << (u8::from(write) | u8::from(pan) << 1)
    }

    /// Whether it may be a walk of `va`, by the address alone.
    pub(crate) fn has(&self, va: u64) -> bool {
        (self.leaf.va ^ va) >> self.leaf.bits == 0
    }

    /// All that it read, each word behind its address.
    pub(crate) fn way(&self) -> [(u64, u64); LEVELS] {
        self.entries
    }

    /// Where a walk of `va` leads now for a read or a write, if this one tells and it is allowed.
    pub(crate) fn leaf(
        &self,
        tables: &impl Tables,
        regime: &Regime,
        va: u64,
        (write, user, pan): (bool, bool, bool),
    ) -> Option<&Leaf> {
        let mut other = 0;
        for (now, then) in regime.says(va).iter().zip(&self.says) {
            other |= now ^ then;
        }
        for &(at, entry) in &self.entries {
            other |= tables.read(at)? ^ entry;
        }
        let may = self.may & Known::may(write, pan) != 0;
        (self.has(va) & (other == 0) & (self.user == user) & may).then_some(&self.leaf)
    }
}

impl<T: Tables> Noted<'_, T> {
    /// The one walk of `va` that this has noted, which ended at `leaf`.
    pub(crate) fn known(&self, regime: &Regime, va: u64, user: bool, leaf: Leaf) -> Option<Known> {
        let read = &self.words[..self.count.get()];
        let last = read.last()?.get();
        let mut entries = [(last.0, last.1?); LEVELS];
        for (to, word) in entries.iter_mut().zip(read) {
            let (at, entry) = word.get();
            *to = (at, entry?);
        }
        let mut may = 0;
        for (access, write) in [(Access::Read, false), (Access::Write, true)] {
            for pan in [false, true] {
                if leaf.check(access, user, pan).is_ok() {
                    may |= Known::may(write, pan);
                }
            }
        }
        Some(Known {
            says: regime.says(va),
            entries,
            leaf,
            user,
            may,
        })
    }
}

impl<'a, 'b, T: Tables> Walker<'a, Noted<'b, T>> {
    /// As [`Walker::new`], for one walk of `va` that may go along `path`.
    pub(crate) fn along(
        tables: &'a Noted<'b, T>,
        regime: &'a Regime,
        path: Option<&Path>,
        va: u64,
    ) -> Walker<'a, Noted<'b, T>> {
        let is_same = |path: &Path| {
            let mut entries = path.entries.iter().take_while(|entry| entry.1 != 0);
            va >> path.last.1.width == path.last.0
                && path.pa_bits == regime.pa_bits
                && first_table(regime, va) == Ok(path.first)
                && entries.all(|&(at, entry)| tables.read(at) == Some(entry))
        };
        let last = path.filter(|path| is_same(path)).map(|path| path.last);
        if last.is_none() {
            tables.count.set(0);
        }
        Walker {
            tables,
            regime,
            last,
            above: None,
        }
    }

    /// Whether it goes along the path that it was given. Before it has walked.
    pub(crate) fn is_along(&self) -> bool {
        self.last.is_some()
    }

    /// The way that the walk of `va` went, if it got to a table of the last level below another one.
    pub(crate) fn path(&self, va: u64) -> Option<Path> {
        let last = self.last?;
        let mut entries = [(0, 0); LEVELS - 1];
        let read = self.tables.words.iter().map(Cell::get);
        // Behind them is the last level's own.
        let before = self.tables.count.get() - 1;
        for (to, (at, entry)) in entries.iter_mut().zip(read).take(before) {
            *to = (at, entry?);
        }
        Some(Path {
            first: first_table(self.regime, va).ok()?,
            pa_bits: self.regime.pa_bits,
            entries,
            last,
        })
    }
}

/// An entry that is one of several with this bit, which are one mapping.
const RUN: u64 = 1 << 52;

const fn ones(from: u32, to: u32) -> u64 {
    ((1 << to) - 1) & !((1 << from) - 1)
}

/// Finds the mapping of `va`, an address without a tag. What the mapping allows is for
/// [`Leaf::check`] to say, but where EL0 has nothing at all in this half, `user` alone faults here.
///
/// # Errors
/// The fault that any access to `va` raises.
pub fn walk<T: Tables>(tables: &T, r: &Regime, va: u64, user: bool) -> Result<Leaf, Fault> {
    Walker::new(tables, r).walk(va, user)
}

/// Finds the mappings of many addresses. It keeps the last level's table from one to the next, so
/// addresses in order take one read each.
///
/// A table that is replaced meanwhile is not noticed. So all walks of one of these are to count as done
/// together, at any time between its making and its end.
#[derive(Debug)]
pub struct Walker<'a, T> {
    tables: &'a T,
    regime: &'a Regime,
    /// The last level's table that was used last, and the upper bits of the addresses it is for.
    last: Option<(u64, Table)>,
    /// The same of the level above.
    above: Option<(u64, Table)>,
}

/// A table on the way to a mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Table {
    half: Half,
    at: u64,
    level: u32,
    /// How many of an address's bits it and those below it look at.
    width: u32,
    // What the tables above it take away: EL0's access, writing, running at EL0 and at EL1.
    no_user: bool,
    read_only: bool,
    no_run_user: bool,
    no_run_kernel: bool,
}

const fn fault<T>(reason: Reason, level: u32) -> Result<T, Fault> {
    Err(Fault {
        reason,
        level: level as Level,
    })
}

impl<'a, T: Tables> Walker<'a, T> {
    pub fn new(tables: &'a T, regime: &'a Regime) -> Walker<'a, T> {
        Walker {
            tables,
            regime,
            last: None,
            above: None,
        }
    }

    /// Another one that goes on from the tables that this one has found, and reads by `tables` from there on.
    pub(crate) fn through<'b, U: Tables>(&self, tables: &'b U) -> Walker<'b, U>
    where
        'a: 'b,
    {
        Walker {
            tables,
            regime: self.regime,
            last: self.last,
            above: self.above,
        }
    }

    /// As [`walk`].
    ///
    /// # Errors
    /// The fault that any access to `va` raises.
    pub fn walk(&mut self, va: u64, user: bool) -> Result<Leaf, Fault> {
        self.walk_in_last(va, user).map(|(leaf, _)| leaf)
    }

    /// As [`Self::walk`]. If the mapping is one of a table of the last level, it is said where it is there: that
    /// table, and its [entry](LastTable::entry).
    ///
    /// # Errors
    /// The fault that any access to `va` raises.
    pub fn walk_in_last(
        &mut self,
        va: u64,
        user: bool,
    ) -> Result<(Leaf, Option<(LastTable, u64)>), Fault> {
        let r = self.regime;
        if !r.on {
            if va >> r.pa_bits != 0 {
                return fault(Reason::AddressSize, 0);
            }
            // A page of the smallest size: nothing says more about its neighbours.
            let page = va & !0xfff;
            let allows = Attributes {
                user: true,
                write: true,
                run_user: true,
                run_kernel: true,
                global: true,
                device: false,
                memory: 0,
                shareability: 2,
            };
            let leaf = Leaf {
                va: page,
                pa: page,
                bits: 12,
                level: 0,
                allows,
            };
            return Ok((leaf, None));
        }
        let mut table = self.first(va, user)?;
        loop {
            let (entry, to, shift) = match self.step(&table, va)? {
                Step::Table(next) => {
                    table = next;
                    continue;
                }
                Step::Leaf { entry, to, shift } => (entry, to, shift),
            };
            let leaf = leaf(r, &table, va, entry, to, shift)?;
            let place = (table.level == 3).then(|| (table.last(r, va), entry & LastTable::SAYS));
            return Ok((leaf, place));
        }
    }

    /// [`LastTable::packed`] of the last level's table that was used last, or 0.
    pub(crate) fn packed_last(&self) -> u64 {
        self.last.map_or(0, |(_, table)| table.packed())
    }

    /// The table of the last level that says where `va` is, if the walk gets to one.
    pub fn last_table(&mut self, va: u64, user: bool) -> Option<LastTable> {
        if !self.regime.on {
            return None;
        }
        let mut table = self.first(va, user).ok()?;
        while table.level < 3 {
            table = match self.step(&table, va).ok()? {
                Step::Table(next) => next,
                Step::Leaf { .. } => return None,
            };
        }
        Some(table.last(self.regime, va))
    }

    /// The table to begin with.
    fn first(&self, va: u64, user: bool) -> Result<Table, Fault> {
        let has = |(part, table): &(u64, Table)| va >> table.width == *part;
        let table = match self.last.filter(has).or_else(|| self.above.filter(has)) {
            Some((_, table)) => table,
            None => first_table(self.regime, va)?,
        };
        if user && table.half.el1_only {
            return fault(Reason::Translation, 0);
        }
        Ok(table)
    }

    /// What `table` says of `va`.
    fn step(&mut self, table: &Table, va: u64) -> Result<Step, Fault> {
        let physical = ones(0, self.regime.pa_bits);
        let (half, level) = (table.half, table.level);
        let (grain, stride) = (half.granule.bits(), half.granule.stride());
        let shift = grain + (3 - level) * stride;
        let index = va >> shift & ones(0, table.width - shift);
        let Some(entry) = self.tables.read(table.at + index * 8) else {
            return fault(Reason::External, level);
        };
        let is_table = entry & 3 == 3 && level < 3;
        let is_leaf = if level == 3 {
            entry & 3 == 3
        } else {
            entry & 3 == 1 && blocks(&half, level)
        };
        if !is_table && !is_leaf {
            return fault(Reason::Translation, level);
        }
        let to = entry & ones(if is_table { grain } else { shift }, 48);
        if to & !physical != 0 {
            return fault(Reason::AddressSize, level);
        }
        if !is_table {
            return Ok(Step::Leaf { entry, to, shift });
        }
        let takes = |bit: u32| !half.flat_permissions && entry >> bit & 1 != 0;
        let next = Table {
            half,
            at: to,
            level: level + 1,
            width: shift,
            no_user: table.no_user || takes(61),
            read_only: table.read_only || takes(62),
            no_run_user: table.no_run_user || takes(60),
            no_run_kernel: table.no_run_kernel || takes(59),
        };
        match next.level {
            2 => self.above = Some((va >> next.width, next)),
            3 => self.last = Some((va >> next.width, next)),
            _ => {}
        }
        Ok(Step::Table(next))
    }
}

enum Step {
    Table(Table),
    /// A mapping of `1 << shift` bytes at `to`.
    Leaf {
        entry: u64,
        to: u64,
        shift: u32,
    },
}

impl Table {
    /// In one word, never 0: which table it is, and what those above it take away.
    const fn packed(&self) -> u64 {
        self.at
            | 1 << 4
            | (self.no_user as u64) << 3
            | (self.read_only as u64) << 2
            | (self.no_run_user as u64) << 1
            | self.no_run_kernel as u64
    }

    fn last(&self, r: &Regime, va: u64) -> LastTable {
        LastTable {
            va: va & !ones(0, self.width),
            at: self.at,
            packed: self.packed(),
            width: self.width,
            page: self.half.granule.bits(),
            no_user: self.no_user,
            read_only: self.read_only,
            no_run_user: self.no_run_user,
            no_run_kernel: self.no_run_kernel,
            writable_never_runs: r.writable_never_runs,
        }
    }
}

/// A table of the last level, and what else says what its entries mean. Where two address spaces have an equal
/// one, they have the same mappings of all its addresses, now and whatever is written to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastTable {
    /// The first address that it is for.
    pub va: u64,
    at: u64,
    packed: u64,
    width: u32,
    page: u32,
    no_user: bool,
    read_only: bool,
    no_run_user: bool,
    no_run_kernel: bool,
    writable_never_runs: bool,
}

impl LastTable {
    /// The bits of an entry that a CPU looks at. The others are the kernel's own.
    const SAYS: u64 = ones(0, 55);

    /// The last address that it is for.
    pub const fn end(&self) -> u64 {
        self.va | ones(0, self.width)
    }

    /// How many address bits each of its entries is for.
    pub const fn page_bits(&self) -> u32 {
        self.page
    }

    /// The number of the entry for `va`, one of its addresses.
    pub const fn index(&self, va: u64) -> u16 {
        ((va - self.va) >> self.page) as u16
    }

    /// The physical address of an entry.
    pub const fn place(&self, index: u16) -> u64 {
        self.at + index as u64 * 8
    }

    /// Which table it is, and what those above it take away, in one word. `va` and what the registers say aren't in it.
    pub const fn packed(&self) -> u64 {
        self.packed
    }

    /// The addresses of an entry.
    pub const fn page(&self, index: u16) -> RangeInclusive<u64> {
        let va = self.va + ((index as u64) << self.page);
        va..=va | ones(0, self.page)
    }

    /// What that entry says now.
    pub fn entry(&self, tables: &impl Tables, index: u16) -> Option<u64> {
        let entry = tables.read(self.place(index))?;
        Some(entry & LastTable::SAYS)
    }

    /// The same of all eight in its line, the first of which has a multiple of eight as its number.
    pub(crate) fn line(&self, tables: &impl Tables, index: u16) -> Option<[u64; 8]> {
        let line = tables.read_line(self.place(index & !7))?;
        Some(line.map(|entry| entry & LastTable::SAYS))
    }
}

/// The first table for `va`.
fn first_table(r: &Regime, va: u64) -> Result<Table, Fault> {
    let (half, high) = r.half(va);
    let Some(half) = half else {
        return fault(Reason::Translation, 0);
    };
    let above = va >> half.bits;
    if above != if high { u64::MAX >> half.bits } else { 0 } {
        return fault(Reason::Translation, 0);
    }
    if half.table & !ones(0, r.pa_bits) != 0 {
        return fault(Reason::AddressSize, 0);
    }
    Ok(Table {
        half,
        at: half.table,
        level: half.first,
        width: half.bits,
        no_user: false,
        read_only: false,
        no_run_user: false,
        no_run_kernel: false,
    })
}

/// The mapping that `entry` of `table` makes of `va`, `1 << shift` bytes at `to` or more.
fn leaf(
    r: &Regime,
    table: &Table,
    va: u64,
    entry: u64,
    to: u64,
    shift: u32,
) -> Result<Leaf, Fault> {
    if entry >> 10 & 1 == 0 {
        return fault(Reason::AccessFlag, table.level);
    }
    let user = entry >> 6 & 1 != 0 && !table.no_user;
    let write = entry >> 7 & 1 == 0 && !table.read_only;
    let memory = (r.mair >> (8 * (entry >> 2 & 7))) as u8;
    let never = r.writable_never_runs && write;
    let allows = Attributes {
        user,
        write,
        run_user: entry >> 54 & 1 == 0 && !table.no_run_user && !(never && user),
        // What EL0 can write, EL1 never runs.
        run_kernel: entry >> 53 & 1 == 0 && !table.no_run_kernel && !never && !(user && write),
        global: entry >> 11 & 1 == 0,
        device: memory & 0xf0 == 0,
        memory,
        shareability: (entry >> 8 & 3) as u8,
    };
    // A run of entries that says of itself that it is one mapping, where its addresses do too.
    let run = shift
        + if entry & RUN != 0 {
            run_bits(&table.half, table.level)
        } else {
            0
        };
    let bits = if (va >> shift ^ to >> shift) & ones(0, run - shift) == 0 {
        run
    } else {
        shift
    };
    let within = !ones(0, bits);
    Ok(Leaf {
        va: va & within,
        pa: to & within,
        bits,
        level: table.level as Level,
        allows,
    })
}

/// Whether an entry of this level can be a block, with addresses of 48 bits.
fn blocks(h: &Half, level: u32) -> bool {
    use crate::regime::Granule::{K4, K16, K64};
    match h.granule {
        K4 => level == 1 || level == 2,
        K16 | K64 => level == 2,
    }
}

/// How many address bits a run of contiguous entries adds at this level.
fn run_bits(h: &Half, level: u32) -> u32 {
    use crate::regime::Granule::{K4, K16, K64};
    match (h.granule, level) {
        (K4, _) => 4,
        (K16, 2) | (K64, _) => 5,
        (K16, _) => 7,
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::{Access, Known, LEVELS, Leaf, Noted, Path, Tables, Walker, walk};
    use crate::Registers;
    use crate::regime::Regime;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    const PAGE: u64 = 0x4000;
    /// So many pages from this on may be tables. Some of them are beyond physical addresses of `NARROW` bits.
    const AT: u64 = (1 << NARROW) - 3 * PAGE;
    const NARROW: u32 = 35;
    const PAGES: u64 = 6;

    #[derive(Default)]
    struct Memory {
        words: RefCell<HashMap<u64, u64>>,
        reads: Cell<usize>,
    }

    impl Tables for Memory {
        fn read(&self, at: u64) -> Option<u64> {
            self.reads.set(self.reads.get() + 1);
            let there = (AT..AT + PAGES * PAGE).contains(&at);
            there.then(|| self.words.borrow().get(&at).copied().unwrap_or(0))
        }
    }

    /// 16 KiB pages and 47 bits: tables of 2048, 2048 and 2048 entries below one of as many.
    fn regime(table: u64, pa_bits: u32, flat: bool) -> Regime {
        let registers = Registers {
            sctlr: 1,
            tcr: 17 | 2 << 14 | 1 << 23 | 5 << 32 | u64::from(flat) << 41,
            ttbr0: table,
            // Plain memory, and what bit 2 of an entry makes a device's.
            mair: 0xff,
            pa_bits,
            ..Registers::default()
        };
        Regime::new(&registers).unwrap()
    }

    #[test]
    fn a_walk_that_is_known_ends_as_a_new_one_does_whatever_has_changed() {
        let mut state = 1_u64;
        let mut below = |n: u64| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            (state >> 33) % n
        };
        let memory = Memory::default();
        let (mut path, mut known): (Option<Path>, Option<Known>) = (None, None);
        let (mut along, mut beside, mut whole, mut table) = (0, 0, 0, AT);
        let (mut pa_bits, mut flat) = (48, false);
        for _ in 0..200_000 {
            match below(40) {
                0 => table = AT + below(PAGES) * PAGE,
                1 => pa_bits = if pa_bits == 48 { NARROW } else { 48 },
                2 => flat = !flat,
                3..8 => {
                    // A few entries of a few tables: to other tables and pages, with rights above them, or to nothing.
                    let at = AT + below(PAGES) * PAGE + below(3) * 8;
                    let rights = [0, 0, 1 << 59, 1 << 60, 1 << 61, 1 << 62][below(6) as usize];
                    let device = [0, 0, 0, 4][below(4) as usize];
                    let entry = (AT + below(PAGES) * PAGE) | 0x443 | rights | device;
                    let entry = if below(6) == 0 { 0 } else { entry };
                    memory.words.borrow_mut().insert(at, entry);
                }
                _ => {}
            }
            let regime = regime(table, pa_bits, flat);
            let va = [14, 25, 36].map(|shift| below(8).min(2) << shift);
            let (va, user) = (va.iter().sum::<u64>() + 0x123, below(2) == 0);
            let expected = walk(&memory, &regime, va, user);
            let tables = Noted::new(&memory);
            let mut walker = Walker::along(&tables, &regime, path.as_ref(), va);
            let is_along = walker.is_along();
            assert_eq!(walker.walk(va, user), expected);
            memory.reads.set(0);
            let (write, pan) = (below(2) == 0, below(2) == 0);
            let access = if write { Access::Write } else { Access::Read };
            let allowed = expected.and_then(|leaf| leaf.check(access, user, pan).map(|()| leaf));
            let again = |known: &Known| {
                let leaf = known.leaf(&memory, &regime, va, (write, user, pan));
                leaf.copied()
            };
            if let Some(leaf) = known.as_ref().and_then(again) {
                assert_eq!(Ok(leaf), allowed);
                assert!(memory.reads.get() >= 3, "all that it stands on");
                whole += 1;
            } else if let Ok(leaf) = expected {
                known = tables.known(&regime, va, user, leaf);
            }
            if let Ok(leaf) = expected {
                let found = tables.beside(&leaf, pa_bits);
                assert!(found.is_same(&memory));
                for (va, pa) in found.pages() {
                    assert!(!leaf.allows.device);
                    assert_eq!(
                        walk(&memory, &regime, va, user),
                        Ok(Leaf { va, pa, ..leaf })
                    );
                    beside += 1;
                }
            }
            memory.reads.set(0);
            assert!(tables.is_same());
            if is_along {
                along += 1;
                assert!(memory.reads.get() >= 3, "all that it stands on");
            } else if let Some(new) = walker.path(va) {
                path = Some(new);
            }
        }
        assert!(
            along > 20_000 && beside > 1000 && whole > 2000,
            "{along}, {beside}, {whole}"
        );
        assert!(path.unwrap().entries.len() < LEVELS);
    }

    /// It goes on from the tables that it used last, if they are for the next address as well.
    #[test]
    fn one_walker_finds_at_each_address_what_a_new_one_does() {
        let mut state = 2_u64;
        let mut below = |n: u64| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            (state >> 33) % n
        };
        let mut found = 0;
        for _ in 0..5_000 {
            let memory = Memory::default();
            for at in (0..PAGES).flat_map(|page| (0..3).map(move |n| AT + page * PAGE + n * 8)) {
                let rights = [0, 0, 0, 1 << 59, 1 << 60, 1 << 61, 1 << 62][below(7) as usize];
                let entry = (AT + below(PAGES) * PAGE) | 0x443 | rights;
                memory.words.borrow_mut().insert(at, entry);
            }
            let regime = regime(AT, 48, false);
            let mut walker = Walker::new(&memory, &regime);
            for _ in 0..8 {
                let va = [14, 25, 36].map(|shift| below(3) << shift);
                let (va, user) = (va.iter().sum::<u64>() + 0x123, below(2) == 0);
                let mut new = Walker::new(&memory, &regime);
                if below(2) == 0 {
                    assert_eq!(walker.walk(va, user), new.walk(va, user), "{va:#x}");
                    continue;
                }
                let table = new.last_table(va, user);
                assert_eq!(walker.last_table(va, user), table, "{va:#x}");
                found += u64::from(table.is_some());
            }
        }
        assert!(found > 10_000, "{found}");
    }
}
