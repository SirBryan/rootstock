//! One vCPU's x86 page tables, and how all vCPUs learn that an ARM mapping is gone.
//!
//! Each vCPU has tables of its own, a set for each ARM address space it has run lately, with the
//! high half shared by its sets. They are filled when a page is touched and hold nothing that a walk
//! of ARM's tables would not give again, so any part may be thrown away at any time.
//!
//! What keeps a stale mapping from being used:
//!
//! 1. **Only the vCPU itself writes its tables**, inside the monitor with interrupts off. Whatever
//!    it removes from the tables in use, it removes from its TLB before it returns to ARM code. So a
//!    mapping that another vCPU doesn't find in them is not in use either: the owner is in the
//!    monitor, its ARM loads and stores are done, and its stores became visible before the removal
//!    did, as x86 keeps the order of stores.
//! 2. **A fill looks again after it has written**, with a full barrier between, at each word that its walk
//!    has read, and takes the entry back if one has changed. A vCPU that removes an ARM mapping writes, then has a full barrier,
//!    then looks into the others' tables. So either the fill sees the removal, or the look sees the
//!    entry. **The pages beside the one asked for** come in the same go where ARM's entries say the same of them,
//!    and the words of these are read again too: all stay, or none.
//! 3. **A `TLBI` for all vCPUs goes into a log** that each works through by itself: at a request,
//!    and before it uses a set of tables again. The `dsb` that follows interrupts only the vCPUs
//!    whose tables in use hold the mapping, and waits until they have worked through the log up to
//!    it. While it waits it works through the log itself, so two that wait for each other both go on.
//!    A vCPU that says it uses none, between [`Shadow::sleep`] and [`Shadow::wake`], is neither asked
//!    nor waited for. **Whatever else the monitor waits for another vCPU for**, it does so then, or
//!    calls [`Shadow::answer`] on each turn, or that one may be waiting for this.
//!    Nor is one waited for that was asked and that the host keeps off its CPU ([`Hardware::is_held`]): the request
//!    comes to it before it goes on.
//! 4. **A vCPU says which tables it uses** before it looks at the log for them, with a full barrier
//!    between, so a `dsb` that finds others in use knows that the log will be read.
//! 5. **An access that the monitor does by hand** walks ARM's tables and then uses the physical
//!    address, with nothing in the x86 tables to show for it. So it is announced, with a full barrier
//!    before the walk, and a `dsb` waits for those that had begun.
//! 6. **No `dsb` waits for a walk that `fill` makes**, so the tables under it may be given up and used
//!    for something else. What it says of an access, a fault above all, counts when a second look
//!    finds the same words.
//! 7. **A `TLBI` for this vCPU alone** drops only what ARM's tables no longer say, since an ARM CPU may walk
//!    them again right behind it. In the set in use that is found out at once, in the others when they are used
//!    again. One walk is enough for that: an entry that stays was there before it, so if another vCPU takes the
//!    mapping away meanwhile, the `TLBI` that tells of it is still to come from the log.
//!
//! **`LDTR` and `STTR`** run in ring 0 with EL0's rights, and nothing but the tables keeps them from a page
//! of the low half that is the kernel's alone. So a set starts open: it may have such pages, and units do
//! neither, as [`Shadow::low_end`] tells them. The first one done by hand closes it, for as long as the set
//! exists: such pages go, none comes, and units do the rest. All of it is this vCPU's own.
//!
//! 8. **What nobody has written isn't compared again.** Which of ARM's tables are written is known as the pages
//!    that they lie on are read-only here: [`watch`]. What the high half is made from is in one list: [`places`].
//!
//! 9. **Sets have tables of the last level in common**, as macOS has one for its libraries in all programs: for each 2 MiB of an
//!    ARM table one of ours, if the ARM tables above it take away the same rights. It maps nothing but what EL0 may read and
//!    nobody may write. What keeps that right:
//!
//!    - Global pages have tables apart. A `TLBI` for an ASID is for them in every space, and which parts of the low half have any
//!      is known by the faults there. A table with both would bring some to where no fault has asked for one.
//!    - A set that takes one over compares it with ARM's first, by a walk of its own and behind a full barrier, as a fill
//!      looks again (2). So it gets what a fault for each page would have given it.
//!    - What a fault puts in is there for all sets that lead to the table. Each of them would find the same, as long as its
//!      walk gets to that table. A `TLBI` for one address of ARM's table or more may be about where it gets to, or about a page.
//!      So each set that it may concern compares, at once if it is in use and else before it is again: whether its walk still gets to
//!      that table, for all the 2 MiB that this is for, and the pages in the range. macOS does such a `TLBI` for all its
//!      libraries again and again, and mostly nothing has changed.
//!    - What goes from the table itself, as a comparison found it out of date, may still be in the TLB under the other sets'
//!      tags, where another vCPU's `dsb` doesn't find it in their tables. So these tags are of no use then.
//!    - A table that no set has goes on, for the next one. Now and then all sets leave what they have in common, each before it is
//!      used again, and what nobody took over since goes. Until then nobody goes by the entries that lead there.
//!
//! `tests/race` runs all of this on a simulated machine.
use alloc::boxed::Box;
use alloc::vec;
use core::ops::Range;

use crate::regime::Regime;
use crate::walk::{
    Access, Beside, Fault, Known, LastTable, Leaf, Noted, Path, TOGETHER, Tables, Walker,
};

mod places;
mod watch;

use places::Places;
use watch::{Compared, Watch};

/// The machine around the tables: words of memory that all vCPUs see, and this vCPU's TLB. The
/// words are read and written at once, and in the order x86 gives ordinary moves.
pub trait Hardware: Tables {
    fn load(&self, word: usize) -> u64;
    fn store(&self, word: usize, value: u64);
    /// Stores 0 to `words` words from `word` on.
    fn clear(&self, word: usize, words: usize);
    /// Loads `words` words from `from` on and stores them from `to` on.
    fn copy(&self, from: usize, to: usize, words: usize);
    /// Adds to a word and gives what it held. A full barrier.
    fn add(&self, word: usize, value: u64) -> u64;
    /// A full barrier: later loads happen after earlier stores are seen by all.
    fn fence(&self);
    /// The physical address of the frame at `word`, a multiple of 512 words.
    fn frame(&self, word: usize) -> u64;

    // Each of the four below is a full barrier, as INVLPG and a write of CR3 or CR4 are.

    /// Forgets the TLB's entry for `va` in the tables in use, whatever its size, and a global one under
    /// every tag; and what the CPU remembers of the tables above it.
    fn forget(&self, va: u64);
    /// Forgets all but global entries of the tables in use, and what the CPU remembers of the tables.
    fn forget_space(&self);
    /// Forgets everything, under every tag.
    fn forget_all(&self);
    /// Uses the tables whose top frame is at physical `root`, with `tag` for their entries in the
    /// TLB. `keep`: what the TLB has under that tag may stay.
    fn use_tables(&self, root: u64, tag: u16, keep: bool);

    /// Asks these vCPUs, a bit for each, to call [`Shadow::answer`].
    fn request(&self, cpus: u64);
    /// One turn of waiting for another vCPU.
    fn pause(&self);
    /// The same, for that one.
    #[track_caller]
    fn pause_for(&self, _cpu: usize) {
        self.pause();
    }

    /// Whether vCPU `cpu`, which was requested by now, is known to do nothing more in ARM code before it answers.
    fn is_held(&self, _cpu: usize) -> bool {
        false
    }

    /// Where the machine has an ARM physical address.
    fn guest_physical(&self, pa: u64) -> u64;
    /// Whether ARM physical `pa` is ordinary memory.
    fn is_memory(&self, pa: u64) -> bool;
    /// Which of [`Shape::pages`] is at physical `at`, if one is. Those of 2 MiB at a multiple of that lie side by side.
    fn page(&self, at: u64) -> Option<usize>;
    /// Whether all `len` bytes at ARM physical `pa` are a device's, and plain memory for the machine all the same.
    fn is_plain(&self, _pa: u64, _len: u64) -> bool {
        false
    }
}

/// How much room there is, the same for every vCPU of a machine.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub cpus: usize,
    /// Frames for each vCPU's tables, 4 KiB each. At least 16.
    pub frames: usize,
    /// Address spaces a vCPU keeps tables for, 2 to [`SETS`].
    pub sets: usize,
    /// Entries of the log of `TLBI`s. A vCPU that falls further behind throws its tables away.
    pub log: usize,
    /// Of the ARM system's memory, 4 KiB each, those of which it is known when they are written, a multiple of 512.
    pub pages: usize,
    /// After so many `TLBI`s of all that found one of ARM's tables unchanged it is worth knowing when it is written,
    /// and a vCPU looks as seldom for more of those. At least 1.
    pub settled: u32,
}

/// Address spaces a vCPU can keep tables for.
pub const SETS: usize = 64;
/// Sets are looked up by the lowest bits of their ASID.
const GROUPS: usize = 64;
/// A set that missed more `TLBI`s that may concern any set starts empty. To look for the page of each takes some 50 ns, and it
/// mostly isn't there. An empty set takes a fault for each page that is used again, of 1 to 2 µs, so this many cost no more
/// than some 20 pages do.
const RECENT: usize = 512;
/// The first and the last address of each half.
const LOW: (u64, u64) = (0, (1 << HALF_BITS) - 1);
const HIGH: (u64, u64) = (!0 << HALF_BITS, !0);
/// The low half is told apart by pieces of 32 MiB, and those 128 GiB from each other count as one.
const PIECES: usize = 4096;
const PIECE_BITS: u32 = 25;

const LOG_WORDS: usize = 4;
/// The number the next entry of the log gets.
const HEAD: usize = 0;
const ENTRIES: usize = 8;
const CPU_WORDS: usize = 8;
/// In a vCPU's words: up to where its tables in use follow the log.
const FOLLOWED: usize = 0;
/// Which tables it uses: `Shadow::packed`, or 0 while it uses none.
const IN_USE: usize = 1;
/// Odd while the vCPU does an ARM access by hand.
const BY_HAND: usize = 2;
const WORDS: usize = 512;
/// What a vCPU has about each of its frames, by the words after one another. The next frame of its list.
const LINK: usize = 0;
/// Which [`LINE`]s of it have had an entry since it was empty, one bit each, so that nobody has to read or to clear
/// 4 KiB for a few. All others are 0, in free frames too.
const FILLED: usize = 1;
/// Of a table of the last level: [`LastTable::packed`] of ARM's that all its entries were compared with, or 0; and
/// what was known then of the page that has it, as [`watch`] says.
const SEEN: usize = 2;
const STATE: usize = 3;
/// Of a table of the last level that every set may use, as it maps nothing but what EL0 may read: [`LastTable::packed`] of the ARM
/// table that it is for, from bit [`PIECE`] on which 2 MiB of that, and [`FOR_ALL`] if its pages are global, else 0; with [`SHARED`]
/// once a second set has it.
const OF: usize = 4;
const ABOUT: usize = 8;
const SHARED: u64 = 1 << 63;
/// The lowest bit of [`Shadow::age`] when a set took it over last.
const AGE: u32 = 62;
const MARKS: u64 = SHARED | 1 << AGE;
const PIECE: u32 = 5;
/// Global pages and others are never in one table: so a set gets global ones only where it has asked for one, and
/// [`Shadow::has_globals`] knows.
const FOR_ALL: u64 = 1 << 9;
/// Tables are found by the ARM table that they are for: the last one of each group. There are as many places as frames, or so many.
const SHARES: usize = 128;
/// So many of them can be for one ARM table.
const SIDE_BY_SIDE: u64 = 16;
/// About frame 0, the high half's first table, which is never in common: [`Shadow::lost`].
const LOST: usize = OF;
/// Entries that lie in one cache line.
const LINE: usize = 8;
/// The bits of [`FILLED`] for a table's upper half.
const UPPER: u64 = !0 << 32;

impl Shape {
    /// Words before the first vCPU's frames: whole frames, zero at the start.
    pub const fn shared_words(&self) -> usize {
        (self.cpu(self.cpus, 0) + watch::SHARED).next_multiple_of(WORDS)
    }

    /// Words of a vCPU, a power of two: those about its frames and about [`Shape::pages`], then the frames. Physically
    /// contiguous.
    pub const fn cpu_words(&self) -> usize {
        ((self.before_frames() + self.frames) * WORDS).next_power_of_two()
    }

    /// All words. Behind the vCPUs' there is one for each of [`Shape::pages`].
    pub const fn words(&self) -> usize {
        self.states() + self.pages
    }

    /// Where the words begin that say what is known of each page.
    pub const fn states(&self) -> usize {
        self.shared_words() + self.cpus * self.cpu_words()
    }

    const fn before_frames(&self) -> usize {
        (ABOUT * self.frames + watch::words(self.pages)).div_ceil(WORDS)
    }

    const fn cpu(&self, cpu: usize, word: usize) -> usize {
        ENTRIES + self.log * LOG_WORDS + cpu * CPU_WORDS + word
    }

    /// The words about a vCPU's frames, [`ABOUT`] for each.
    fn about(&self, cpu: usize) -> usize {
        self.shared_words() + cpu * self.cpu_words()
    }

    /// The first of a vCPU's frames, as a word.
    pub const fn pool(&self, cpu: usize) -> usize {
        self.shared_words() + cpu * self.cpu_words() + self.before_frames() * WORDS
    }
}

/// An address space as the ARM registers name it: its number, and its tables, so that a number used
/// for other tables before anyone was told is still another space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub asid: u16,
    /// The first table's address; `u64::MAX` with translation off.
    pub table: u64,
}

/// What a `TLBI` drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    All,
    /// All that belongs to one address space alone.
    Space(u16),
    /// `len` bytes at `va`, sign-extended; in one address space and what is global there, or in all.
    Range {
        asid: Option<u16>,
        va: u64,
        len: u64,
    },
}

/// What came of a fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filled {
    /// The access can be tried again.
    Mapped,
    /// The access is allowed, but no x86 mapping may stand for this one: a device; in closed tables, a page
    /// of the low half that EL0 has no access to, which `LDTR` in ring 0 could reach; or an address of the
    /// low half that is not in x86's. The monitor does it with [`Shadow::by_hand`], which walks again: this
    /// answer may be out of date by then.
    ByHand(Leaf),
}

/// Something is wrong in the monitor itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    /// The access raises this at the ARM system.
    Arm(Fault),
    /// The ARM system maps an address where the monitor lives.
    Reserved,
    /// There are too few frames for a single mapping.
    Frames,
}

impl From<Fault> for Failed {
    fn from(fault: Fault) -> Failed {
        Failed::Arm(fault)
    }
}

// The x86 entry.
const PRESENT: u64 = 1;
const WRITE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
/// Accessed and dirty, set from the start: nobody reads them, and the CPU need not write them.
const USED: u64 = 1 << 5 | 1 << 6;
const LARGE: u64 = 1 << 7;
const GLOBAL: u64 = 1 << 8;
/// Ours: ARM calls the mapping global.
const ARM_GLOBAL: u64 = 1 << 9;
/// Ours, in an entry of the second level: it leads to a table, and stands for one page of 2 MiB all the same. Its 512
/// entries are all there, and come and go with it. So one page among them can be watched by itself.
const SPLIT: u64 = 1 << 11;
/// Ours: the size of the ARM mapping that this entry is a part of, in address bits.
const PART_OF: u32 = 52;
const NO_EXECUTE: u64 = 1 << 63;
/// An entry that leads to a table: what may be done is said by the last one.
const TO_TABLE: u64 = PRESENT | WRITE | USER | USED;
/// Ours, in an entry of the second level: it leads to a table that sets may have in common. After a `TLBI` for any address of the
/// ARM table that it is for this set's walk may lead elsewhere, and the entry goes, but not the table.
const COMMON: u64 = 1 << 58;
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
/// The same of ARM's for a page. Of larger pages the lowest bits are 0.
const ARM_ADDRESS: u64 = 0x0000_ffff_ffff_f000;

const PAGE_BITS: u32 = 12;
const LARGE_BITS: u32 = 21;
const TOP: u32 = 4;
/// The width of the addresses of one half.
const HALF_BITS: u32 = 47;
/// More pages than this are not forgotten one by one.
const MANY: usize = 32;
const NONE: u64 = u64::MAX;

fn shift(level: u32) -> u32 {
    PAGE_BITS + 9 * (level - 1)
}

/// The address bits of the ARM mapping that an entry is a part of.
fn part_of(entry: u64) -> u32 {
    (entry >> PART_OF & 63) as u32
}

/// The address bits that an entry for a page covers.
fn size(entry: u64) -> u32 {
    if entry & (LARGE | SPLIT) != 0 {
        LARGE_BITS
    } else {
        PAGE_BITS
    }
}

/// Of a mapping, as much around `va` as one table's entries can hold: one of 2 MiB pages holds 1 GiB.
fn largest_part(leaf: Leaf, va: u64) -> Leaf {
    let bits = leaf.bits.min(30);
    let within = !((1u64 << bits) - 1);
    Leaf {
        va: va & within,
        pa: leaf.at(va) & within,
        bits,
        ..leaf
    }
}

/// Whether an access to this, the [`largest_part`] of a mapping, must be done by hand, as it does more than memory does.
fn is_device<H: Hardware>(h: &H, part: &Leaf) -> bool {
    part.allows.device && !h.is_plain(part.pa, 1 << part.bits)
}

/// Whether ARM's tables no longer say what an entry does, by the entry and its address, for addresses in order.
fn differs<H: Hardware>(
    h: &H,
    view: &View,
    walker: &mut Walker<'_, H>,
) -> impl FnMut(u64, u64) -> bool {
    // The last mapping found: x86's entries for one lie side by side.
    let mut known: Option<Leaf> = None;
    move |entry, at| {
        let own = size(entry);
        let leaf = match known {
            Some(leaf) if (at ^ leaf.va) >> leaf.bits == 0 => Ok(leaf),
            _ => walker.walk(at, false).map(|leaf| largest_part(leaf, at)),
        };
        known = leaf.ok();
        !leaf.is_ok_and(|leaf| {
            leaf.bits >= own
                && !is_device(h, &leaf)
                && view.allowed(h, entry) == value(h, &leaf, at, own)
        })
    }
}

/// The entry for the page of `1 << own` bytes at `va`, a part of the mapping `leaf`.
fn value<H: Hardware>(h: &H, leaf: &Leaf, va: u64, own: u32) -> u64 {
    let flags = [
        (leaf.allows.write, WRITE),
        (leaf.allows.user, USER),
        (own == LARGE_BITS, LARGE),
        (leaf.allows.global, ARM_GLOBAL),
        // The high half is the same for all sets, so what is forgotten of it must be forgotten under
        // the tag of each: x86 does that for global entries. The pages that ARM calls private there
        // go before another address space is entered. A mapping of the low half is never global, even
        // where ARM's is: another set may hold it, and only the tables in use are looked at when it
        // goes.
        (is_high(va), GLOBAL),
    ];
    let always = PRESENT | USED | NO_EXECUTE | u64::from(leaf.bits) << PART_OF;
    let flags = flags
        .into_iter()
        .fold(always, |all, (on, flag)| if on { all | flag } else { all });
    h.guest_physical(leaf.at(va)) | flags
}

/// Which bits of a word are 1.
fn ones(mut left: u64) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let bit = left.trailing_zeros() as usize;
        left &= left.checked_sub(1)?;
        Some(bit)
    })
}

fn is_high(va: u64) -> bool {
    va >> 63 != 0
}

/// What [`OF`] says of a table that is in common, for ARM's table `of` and around `va`.
const fn name(of: u64, va: u64, global: bool) -> u64 {
    of | ((va >> LARGE_BITS) % SIDE_BY_SIDE) << PIECE | if global { FOR_ALL } else { 0 }
}

/// Where a table with that name is found. Those of one ARM table lie side by side, whatever the tables above it take away: so
/// that is told apart by the name alone.
const fn share(name: u64) -> usize {
    let piece = name >> PIECE & (SIDE_BY_SIDE - 1);
    let mixed = (name >> PAGE_BITS).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32;
    (mixed * SIDE_BY_SIDE + piece) as usize
}

/// The first and last address of a range within the half it begins in. Beyond the half's end there is
/// nothing, and the same bits of an address name an entry of the tables again.
fn within_half(va: u64, len: u64) -> Option<(u64, u64)> {
    let last = va.saturating_add(len.checked_sub(1)?);
    let (first, last) = if is_high(va) {
        (va.max(!0 << HALF_BITS), last)
    } else {
        (va, last.min((1 << HALF_BITS) - 1))
    };
    (first <= last).then_some((first, last))
}

/// The same with all else that the ARM tables of the last level are for that it touches, where a table may be in common.
const fn whole_tables((first, last): (u64, u64)) -> (u64, u64) {
    let within = (1 << PIECE_BITS) - 1;
    (first & !within, last | within)
}

/// The pieces that a part of the low half touches.
fn pieces((first, last): (u64, u64)) -> impl Iterator<Item = usize> {
    let all = first >> PIECE_BITS..=last >> PIECE_BITS;
    all.take(PIECES).map(|piece| piece as usize % PIECES)
}

#[derive(Clone, Copy, Debug)]
struct Set {
    key: Option<Key>,
    root: usize,
    /// The set's frames but the root, linked.
    frames: u64,
    /// How many of [`Shadow::for_all`] the set has followed, while it is not in use.
    followed: u64,
    /// When it was last put to use.
    used: u64,
    /// The TLB may hold what the tables don't.
    stale: bool,
    /// The high half's entries in the root are those of this time.
    high: u64,
    /// Units do `LDTR` here, so it has no page of the low half that EL0 has no access to.
    closed: bool,
    /// While it is open: it may have one.
    kernels: bool,
    /// A `TLBI` for this vCPU alone was about this part of the low half, first and last address, while the set
    /// was not in use: what it has there is compared with ARM's tables before it is used again.
    doubtful: Option<(u64, u64)>,
    /// The same of a `TLBI` for all vCPUs, and of the tables in common alone.
    told: Option<(u64, u64)>,
    /// As [`Watch::looks`] was when it was last looked through.
    looks: u64,
    /// As [`Shadow::lost`] was when it was last in use.
    lost: u64,
    /// The [`Shadow::age`] in which it took over all that it has in common.
    age: u64,
    /// It may have tables in common.
    commons: bool,
    /// Its own tables may have global pages.
    globals: bool,
}

/// One vCPU's tables, for that vCPU alone. It is handed on by value on a stack of the monitor, once for each function on the
/// way, so all that there is many of lies on the heap.
#[derive(Debug)]
pub struct Shadow {
    shape: Shape,
    cpu: usize,
    /// [`Shape::pool`] and [`Shape::about`] of this vCPU.
    pool: usize,
    about: usize,
    sets: Box<[Set; SETS]>,
    /// The set in use.
    now: usize,
    /// Free frames, linked.
    free: u64,
    /// A frame whose upper half is what every root's should be, and the frames below it.
    high_root: usize,
    high_frames: u64,
    high_time: u64,
    /// The tables of the last level that sets have in common and none of the lists above has, linked, and how many.
    shared: u64,
    shared_count: usize,
    /// Those of the age before, of which it isn't known yet which are still of use, linked. A new age begins when there are many:
    /// a set that is used again then leaves all it had, and takes over what it needs. Once no set is left from before, the tables
    /// that nobody took over go.
    before: u64,
    age: u64,
    /// By [`share`], a table that a set may take over, if it still says that it is that one.
    /// A new one takes the place of an older one, which then only the sets that have it know: the next one faults for its pages anew.
    shares: Box<[u32]>,
    /// The part of the set in use where such tables have just come, not yet compared.
    taken: Option<(u64, u64)>,
    /// The high half holds mappings that are not global: those of this address space, the one in use.
    high_private: Option<u16>,
    /// How the set in use reads ARM's tables.
    regime: Option<Regime>,
    /// The high half's entry that is not the ARM system's: its index and value.
    reserved: Option<(usize, u64)>,
    clock: u64,
    /// Up to where this vCPU follows the log.
    followed: u64,
    /// The last `TLBI`s that may concern the low half of any set, and how many there were. A set that is not in
    /// use follows these as it is put to use, and those for its ASID alone at once.
    for_all: Box<[Op; RECENT]>,
    for_all_count: u64,
    /// Where the low half has had pages that ARM calls global since [`Shadow::drop_all`]: a bit for each of its
    /// [`pieces`]. A `TLBI` for any ASID drops them, and macOS has them in a few parts of every program.
    globals: Box<[u64; PIECES / 64]>,
    /// The sets of each group of ASIDs, one bit each.
    holders: Box<[u64; GROUPS]>,
    /// The `TLBI`s of this vCPU that no `dsb` has finished: the first few, and the log's number
    /// after the last.
    waiting: [Op; 8],
    waiting_count: usize,
    /// Between [`Shadow::sleep`] and [`Shadow::wake`].
    asleep: bool,
    waiting_for: u64,
    watch: Watch,
    places: Places,
    /// How the last walk for a fault in the low and in the high half got to its last table. The next one mostly gets to the same.
    paths: [Option<Path>; 2],
    /// The last walks to pages of devices, each at a place that its address gives it: an access of one is done by hand each time,
    /// and a driver does many of the same page.
    devices: Box<[Option<Known>; DEVICES]>,
}

const _: () = assert!(size_of::<Shadow>() <= 1536);

/// `N` times the same, made on the heap: `Box::new` would have them on the stack first.
fn many<T: Clone, const N: usize>(value: T) -> Box<[T; N]> {
    match vec![value; N].into_boxed_slice().try_into() {
        Ok(all) => all,
        Err(_) => unreachable!("a vector of another length"),
    }
}

/// How many walks to devices are kept.
const DEVICES: usize = 16;

/// Where the one of this address is kept.
fn device_at(va: u64) -> usize {
    // By pages of 16 KiB. A driver's lie side by side, and those of two as far apart as whatever.
    (va >> 14 ^ va >> 18 ^ va >> 23) as usize % DEVICES
}

struct NoFrame;

/// What is compared with ARM's tables.
#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    All,
    /// Of what ARM's tables of the last level say, nothing.
    Blocks,
    /// The tables that sets have in common, and nothing else.
    Common,
}

/// What a walk leads to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    /// A page that the x86 tables may have.
    Page(Leaf),
    ByHand(Leaf),
}

impl Shadow {
    /// Makes the tables of vCPU `cpu`, empty, on zeroed words. `reserved`: an entry of the top level
    /// that every set has, by its index.
    pub fn new<H: Hardware>(
        h: &H,
        shape: Shape,
        cpu: usize,
        reserved: Option<(usize, u64)>,
    ) -> Shadow {
        assert!(shape.frames >= 16 && (2..=SETS).contains(&shape.sets) && shape.log > 0);
        assert!(shape.cpus <= u64::BITS as usize && cpu < shape.cpus);
        assert!(reserved.is_none_or(|(index, _)| (WORDS / 2..WORDS).contains(&index)));
        let empty = Set {
            key: None,
            root: 0,
            frames: NONE,
            followed: 0,
            used: 0,
            stale: false,
            high: 0,
            closed: false,
            kernels: false,
            doubtful: None,
            told: None,
            looks: 0,
            lost: 0,
            age: 0,
            commons: false,
            globals: false,
        };
        let mut s = Shadow {
            shape,
            cpu,
            pool: shape.pool(cpu),
            about: shape.about(cpu),
            sets: many(empty),
            now: 0,
            free: NONE,
            high_root: 0,
            high_frames: NONE,
            high_time: 1,
            shared: NONE,
            shared_count: 0,
            before: NONE,
            age: 0,
            shares: vec![0; shape.frames.next_power_of_two().max(SHARES)].into_boxed_slice(),
            taken: None,
            high_private: None,
            regime: None,
            reserved,
            clock: 0,
            followed: h.load(HEAD),
            for_all: many(Op::All),
            for_all_count: 0,
            globals: many(0),
            holders: many(0),
            waiting: [Op::All; 8],
            waiting_count: 0,
            asleep: false,
            waiting_for: 0,
            watch: Watch::new(&shape, cpu),
            places: Places::new(),
            paths: [None; 2],
            devices: many(None),
        };
        for frame in (1..shape.frames).rev() {
            s.release(h, frame);
        }
        s.reserve(h);
        h.store(shape.cpu(cpu, FOLLOWED), s.followed);
        s
    }

    fn word(&self, frame: usize, index: usize) -> usize {
        self.pool + frame * WORDS + index
    }

    fn physical<H: Hardware>(&self, h: &H, frame: usize) -> u64 {
        h.frame(self.pool) + ((frame as u64) << PAGE_BITS)
    }

    fn release<H: Hardware>(&mut self, h: &H, frame: usize) {
        h.store(self.about(frame, OF), 0);
        h.store(self.about(frame, LINK), self.free);
        self.free = frame as u64;
    }

    /// A zeroed frame.
    fn take<H: Hardware>(&mut self, h: &H) -> Result<usize, NoFrame> {
        if self.free == NONE {
            return Err(NoFrame);
        }
        let frame = self.free as usize;
        self.free = h.load(self.about(frame, LINK));
        self.clear(h, frame, !0);
        // It may come to stand for other addresses, and so for another page of the same table.
        h.store(self.about(frame, SEEN), 0);
        Ok(frame)
    }

    /// The same, for the tables in use: their high half, or the low one.
    fn take_for<H: Hardware>(&mut self, h: &H, high: bool) -> Result<usize, NoFrame> {
        let new = self.take(h)?;
        let list = if high {
            &mut self.high_frames
        } else {
            &mut self.sets[self.now].frames
        };
        let next = core::mem::replace(list, new as u64);
        h.store(self.about(new, LINK), next);
        Ok(new)
    }

    /// Clears those of these [`LINE`]s of a frame that have had an entry: a table mostly has a few.
    fn clear<H: Hardware>(&self, h: &H, frame: usize, lines: u64) {
        let filled = h.load(self.filled(frame));
        for line in ones(filled & lines) {
            h.clear(self.word(frame, line * LINE), LINE);
        }
        h.store(self.filled(frame), filled & !lines);
    }

    /// Gives the high half that all sets share its entry that is not the ARM system's.
    fn reserve<H: Hardware>(&self, h: &H) {
        if let Some((index, value)) = self.reserved {
            self.put(h, self.high_root, index, value);
        }
    }

    fn about(&self, frame: usize, what: usize) -> usize {
        self.about + ABOUT * frame + what
    }

    /// The word that says which parts of a frame have entries.
    fn filled(&self, frame: usize) -> usize {
        self.about(frame, FILLED)
    }

    /// Writes an entry. Whoever finds it also finds that there is something in its line.
    fn put<H: Hardware>(&self, h: &H, table: usize, index: usize, entry: u64) {
        self.fill_line(h, table, index);
        h.store(self.word(table, index), entry);
    }

    /// Writes the entries of one mapping, `first` and what follows from it, if there is nothing yet. Whether it did.
    fn put_all<H: Hardware>(&self, h: &H, table: usize, entries: Range<usize>, first: u64) -> bool {
        let filled = h.load(self.filled(table));
        let lines = !0 << (entries.start / LINE) & !0 >> (63 - (entries.end - 1) / LINE);
        // Lines that never had an entry needn't be looked at, and mostly are in no cache.
        if filled & lines != 0 {
            let mut words = entries.clone().map(|index| self.word(table, index));
            if words.any(|word| h.load(word) != 0) {
                return false;
            }
        }
        if filled & lines != lines {
            h.store(self.filled(table), filled | lines);
        }
        for (entry, index) in (first..).step_by(1 << size(first)).zip(entries) {
            h.store(self.word(table, index), entry);
        }
        true
    }

    /// An entry in the line of this one is about to be written.
    fn fill_line<H: Hardware>(&self, h: &H, table: usize, index: usize) {
        let word = self.filled(table);
        let (filled, line) = (h.load(word), 1 << (index / LINE));
        if filled & line == 0 {
            h.store(word, filled | line);
        }
    }

    /// Gives back a list of frames.
    fn release_all<H: Hardware>(&mut self, h: &H, mut list: u64) {
        while list != NONE {
            let frame = list as usize;
            list = h.load(self.about(frame, LINK));
            if h.load(self.about(frame, OF)) & SHARED != 0 {
                self.keep_shared(h, frame);
            } else {
                self.release(h, frame);
            }
        }
    }

    /// Frees the tables that sets have in common, and with them all of the low half.
    fn drop_shared<H: Hardware>(&mut self, h: &H) {
        for set in 0..self.shape.sets {
            if self.sets[set].key.is_some() && set != self.now {
                self.discard(h, set);
            }
        }
        if self.sets[self.now].key.is_some() {
            self.drop_low(h);
        }
        for mut list in [self.shared, self.before] {
            while list != NONE {
                let frame = list as usize;
                list = h.load(self.about(frame, LINK));
                self.release(h, frame);
            }
        }
        (self.shared, self.shared_count, self.before) = (NONE, 0, NONE);
    }

    /// A new [age](Shadow::age) of the tables in common.
    fn begin_age<H: Hardware>(&mut self, h: &H) {
        self.age += 1;
        self.before = core::mem::replace(&mut self.shared, NONE);
        self.shared_count = 0;
        if self.sets[self.now].key.is_some() {
            self.leave_common(h, self.now, true);
        }
    }

    /// Frees some of the tables that no set has taken over in this age.
    fn sweep<H: Hardware>(&mut self, h: &H) {
        /// So few that it takes a few microseconds.
        const AT_ONCE: usize = 64;
        for _ in 0..AT_ONCE {
            if self.before == NONE {
                return;
            }
            let frame = self.before as usize;
            self.before = h.load(self.about(frame, LINK));
            if h.load(self.about(frame, OF)) >> AGE & 1 == self.age & 1 {
                self.keep_shared(h, frame);
            } else {
                self.release(h, frame);
            }
        }
    }

    fn keep_shared<H: Hardware>(&mut self, h: &H, frame: usize) {
        h.store(self.about(frame, LINK), self.shared);
        self.shared = frame as u64;
        self.shared_count += 1;
    }

    /// How often something went from a table that sets have in common. The TLB may still have it for each of them but the one in
    /// use.
    fn lost<H: Hardware>(&self, h: &H) -> u64 {
        h.load(self.about(0, LOST))
    }

    /// A new table of the last level may be taken over by others, who find it by its `name`.
    fn offer<H: Hardware>(&mut self, h: &H, frame: usize, name: u64) {
        h.store(self.about(frame, OF), name);
        let place = share(name) % self.shares.len();
        self.shares[place] = frame as u32;
    }

    /// Has the set in use find again what it [left](Shadow::leave_own) around `va`, in `table`, one of the second level, and where it
    /// has nothing what others have for the ARM table of `asked`, a [`name`] or 0. It may be out of date until it is
    /// [compared](Shadow::compare_taken).
    fn take_over<H: Hardware>(&mut self, h: &H, table: usize, asked: u64, va: u64) {
        let middle = va >> LARGE_BITS;
        let first = middle & !(SIDE_BY_SIDE - 1);
        for (piece, place) in (first..first + SIDE_BY_SIDE).enumerate() {
            let index = place as usize % WORDS;
            let left = h.load(self.word(table, index));
            if left & PRESENT != 0 {
                continue;
            }
            let here = (place << LARGE_BITS, ((place + 1) << LARGE_BITS) - 1);
            if left != 0 {
                // While it was left, nobody saw what in it may write.
                self.withhold(h, (self.view(h).next(left), 1), here);
                h.store(self.word(table, index), left | PRESENT);
                self.has_taken(here);
                continue;
            }
            if asked == 0 {
                continue;
            }
            let name = asked & !((SIDE_BY_SIDE - 1) << PIECE) | (piece as u64) << PIECE;
            let frame = self.shares[share(name) % self.shares.len()] as usize;
            let its = self.about(frame, OF);
            if frame == 0 || h.load(its) & !MARKS != name {
                continue;
            }
            h.store(its, name | SHARED | (self.age & 1) << AGE);
            self.put(h, table, index, self.physical(h, frame) | TO_TABLE | COMMON);
            self.sets[self.now].commons = true;
            self.has_taken(here);
        }
    }

    fn has_taken(&mut self, (va, last): (u64, u64)) {
        let old = self.taken.unwrap_or((va, last));
        self.taken = Some((old.0.min(va), old.1.max(last)));
    }

    /// Drops what ARM's tables no longer say from the tables just [taken over](Shadow::take_over). They are in the set by now, for
    /// whoever changes ARM's to find: so either he does, or the change is seen here.
    fn compare_taken<H: Hardware>(&mut self, h: &H, regime: &Regime) {
        if let Some(part) = self.taken.take() {
            h.fence();
            let root = self.sets[self.now].root;
            self.compare(h, regime, root, part, (true, What::All));
        }
    }

    /// Before an entry comes into `table`, one of the last level for `va`, that isn't of the kind that others may use too, or is of
    /// another table of ARM's: gives one that is this set's alone, with the same in it.
    fn set_apart<H: Hardware>(&mut self, h: &H, table: usize, va: u64) -> Result<usize, NoFrame> {
        let of = h.load(self.about(table, OF));
        self.sets[self.now].globals |= of & FOR_ALL != 0;
        let new = if of & SHARED == 0 {
            h.store(self.about(table, OF), 0);
            table
        } else {
            let new = self.take_for(h, false)?;
            let filled = h.load(self.filled(table));
            h.store(self.filled(new), filled);
            for line in ones(filled) {
                let word = line * LINE;
                h.copy(self.word(table, word), self.word(new, word), LINE);
            }
            new
        };
        let above = self.table(h, va, 2, (0, false))?;
        let index = (va >> LARGE_BITS) as usize % WORDS;
        self.put(h, above, index, self.physical(h, new) | TO_TABLE);
        // The CPU may remember the old table by the one above.
        h.forget(va);
        Ok(new)
    }

    /// Empties the set in use, but for the high half.
    fn drop_low<H: Hardware>(&mut self, h: &H) {
        let set = self.now;
        self.empty(h, set);
        h.forget_space();
    }

    /// Takes everything out of a set's low half. The TLB is the caller's to see to.
    fn empty<H: Hardware>(&mut self, h: &H, set: usize) {
        let root = self.sets[set].root;
        self.clear(h, root, !UPPER);
        let list = core::mem::replace(&mut self.sets[set].frames, NONE);
        self.release_all(h, list);
        let set = &mut self.sets[set];
        (set.kernels, set.commons, set.globals) = (false, false, false);
        (set.doubtful, set.told) = (None, None);
    }

    /// Empties the high half of all sets.
    fn drop_high<H: Hardware>(&mut self, h: &H) {
        // No CPU uses this table, so it may be without the reserved entry meanwhile.
        self.clear(h, self.high_root, !0);
        self.reserve(h);
        self.high_time += 1;
        self.high_private = None;
        self.places.clear();
        if self.sets[self.now].key.is_some() {
            self.renew_high(h, self.now);
        }
        let list = core::mem::replace(&mut self.high_frames, NONE);
        self.release_all(h, list);
        h.forget_all();
    }

    /// Gives a root the high half's present entries.
    fn renew_high<H: Hardware>(&mut self, h: &H, set: usize) {
        let root = self.sets[set].root;
        let new = h.load(self.filled(self.high_root)) & UPPER;
        let old = h.load(self.filled(root));
        h.store(self.filled(root), new | old);
        for line in ones(new | old & UPPER) {
            let word = line * LINE;
            h.copy(self.word(self.high_root, word), self.word(root, word), LINE);
        }
        h.store(self.filled(root), new | old & !UPPER);
        self.sets[set].high = self.high_time;
    }

    /// Everything goes: the registers that say how to read ARM's tables have changed.
    pub fn drop_all<H: Hardware>(&mut self, h: &H) {
        self.drop_shared(h);
        self.globals.fill(0);
        self.drop_high(h);
    }

    /// Gives up a set that is not in use.
    fn discard<H: Hardware>(&mut self, h: &H, set: usize) {
        self.empty(h, set);
        self.release(h, self.sets[set].root);
        if let Some(key) = self.sets[set].key.take() {
            self.holders[usize::from(key.asid) % GROUPS] &= !(1 << set);
        }
        self.sets[set].stale = true;
    }

    /// Frees frames, the dearest last: another set, the set in use, the high half.
    fn make_room<H: Hardware>(&mut self, h: &H) -> Result<(), Failed> {
        let oldest = (0..self.shape.sets)
            .filter(|&n| n != self.now && self.sets[n].key.is_some())
            .min_by_key(|&n| self.sets[n].used);
        if self.before == NONE && self.shared_count > self.shape.frames / 2 {
            self.begin_age(h);
        }
        if self.before != NONE {
            self.sweep(h);
        } else if let Some(set) = oldest {
            self.discard(h, set);
        } else if self.sets[self.now].frames != NONE {
            self.drop_low(h);
        } else if self.shared != NONE || self.before != NONE {
            self.drop_shared(h);
        } else if self.high_frames != NONE {
            self.drop_high(h);
        } else {
            return Err(Failed::Frames);
        }
        Ok(())
    }

    fn packed(&self, set: usize) -> u64 {
        1 << 63
            | (self.sets[set].root as u64) << 16
            | self.sets[set].key.map_or(0, |k| u64::from(k.asid))
    }

    /// Uses the tables of the address space `key`, those from the last time if they are still there. `regime`
    /// says how to read ARM's from now on.
    ///
    /// # Errors
    /// There are too few frames.
    pub fn enter<H: Hardware>(&mut self, h: &H, regime: &Regime, key: Key) -> Result<(), Failed> {
        let old = self.now;
        self.regime = Some(*regime);
        self.places.follow(regime);
        if self.sets[old].key == Some(key) {
            return Ok(());
        }
        // While the old tables are still in use: once they have no high half either, the CPU cannot
        // load from it again what is forgotten here.
        if self.high_private.is_some_and(|asid| asid != key.asid) {
            self.drop_high(h);
        }
        if self.has_open_low() {
            self.keep_again(h, false);
        }
        self.sets[old].followed = self.for_all_count;
        self.sets[old].lost = self.lost(h);
        self.clock += 1;
        let sets = 0..self.shape.sets;
        let found = self.held(key.asid).find(|&n| self.sets[n].key == Some(key));
        let set = if let Some(set) = found {
            set
        } else {
            let place = match sets
                .clone()
                .find(|&n| n != old && self.sets[n].key.is_none())
            {
                Some(place) => place,
                None => {
                    let others = sets.filter(|&n| n != old);
                    let place = others
                        .min_by_key(|&n| self.sets[n].used)
                        .ok_or(Failed::Frames)?;
                    self.discard(h, place);
                    place
                }
            };
            let root = loop {
                match self.take(h) {
                    Ok(root) => break root,
                    Err(NoFrame) => self.make_room(h)?,
                }
            };
            let new = &mut self.sets[place];
            (new.key, new.root, new.frames, new.high) = (Some(key), root, NONE, 0);
            (new.closed, new.kernels) = (false, false);
            new.followed = self.for_all_count;
            new.looks = self.watch.looks;
            new.age = self.age;
            self.holders[usize::from(key.asid) % GROUPS] |= 1 << place;
            place
        };
        self.now = set;
        self.sets[set].used = self.clock;
        if !self.asleep {
            h.store(self.shape.cpu(self.cpu, IN_USE), self.packed(set));
        }
        let mut keep = !self.sets[set].stale;
        // Before anything else: some of these tables may be used for something else by now, and `withhold_low` stores to what it finds.
        if self.sets[set].age != self.age {
            keep &= !self.leave_common(h, set, false);
        }
        let followed = self.sets[set].followed;
        if self.for_all_count - followed > RECENT as u64 {
            self.empty(h, set);
            keep = false;
        } else {
            // Nothing is filled in between, so one that asks for no more than the last did needn't be done. macOS does the same one
            // for its libraries by many ASIDs.
            let mut last: Option<(bool, (u64, u64))> = None;
            for number in followed..self.for_all_count {
                let op = self.for_all[number as usize % RECENT];
                if let Op::Range { asid, va, len } = op {
                    let Some(part) = within_half(va, len) else {
                        continue;
                    };
                    let here = asid.is_none_or(|asid| asid == key.asid);
                    let covers = |(all, (va, last)): (bool, (u64, u64))| {
                        (all || !here) && va <= part.0 && part.1 <= last
                    };
                    if last.is_some_and(covers) {
                        continue;
                    }
                    last = Some((here, part));
                }
                keep &= !self.apply_low(h, set, &op, false);
            }
        }
        let all = self.sets[set].doubtful.take().map(|part| (part, What::All));
        let common = self.sets[set].told.take().map(|part| (part, What::Common));
        for (part, what) in all.into_iter().chain(common) {
            keep &= !self.compare(h, regime, self.sets[set].root, part, (false, what));
        }
        self.withhold_low(h, set);
        keep &= self.sets[set].lost == self.lost(h);
        if self.sets[set].high != self.high_time {
            self.renew_high(h, set);
        }
        self.sets[set].stale = false;
        // A full barrier too: whoever still finds the old tables in use, and so doesn't ask, has its `TLBI` in
        // the log by the time that is looked into below. No ARM code runs before that.
        h.use_tables(self.physical(h, self.sets[set].root), set as u16 + 1, keep);
        self.answer(h);
        Ok(())
    }

    /// Units may do `LDTR` and `STTR` of addresses below this, and must leave the others to be done by hand:
    /// 0, or in a closed address space the end of the low half. It changes with [`Shadow::enter`] and
    /// [`Shadow::close`] alone.
    pub fn low_end(&self) -> u64 {
        if self.sets[self.now].closed {
            1 << HALF_BITS
        } else {
            0
        }
    }

    /// Whether EL1, with PAN set, finds nothing in the tables in use that another space may have otherwise: no
    /// page of the high half is for one ASID alone, and none of the low half is the kernel's.
    pub fn keeps_from_el1(&self) -> bool {
        self.high_private.is_none() && !self.sets[self.now].kernels
    }

    /// An `LDTR` or `STTR` of the low half is about to be done by hand. From now on units do them here.
    pub fn close<H: Hardware>(&mut self, h: &H) {
        self.sets[self.now].closed = true;
        if self.sets[self.now].kernels {
            self.drop_low(h);
        }
    }

    /// Works through the log, for the tables in use. What a request asks for; also right at any
    /// other time.
    pub fn answer<H: Hardware>(&mut self, h: &H) {
        let head = h.load(HEAD);
        if head == self.followed {
            return;
        }
        for number in self.followed..head {
            let Some(op) = self.read_op(h, number, head) else {
                self.drop_low(h);
                self.drop_high(h);
                // The other sets have missed too much too.
                self.for_all_count += RECENT as u64 + 1;
                break;
            };
            self.apply(h, &op);
        }
        self.followed = head;
        h.store(self.shape.cpu(self.cpu, FOLLOWED), head);
    }

    /// The sets whose ASID may be this.
    fn held(&self, asid: u16) -> impl Iterator<Item = usize> + use<> {
        ones(self.holders[usize::from(asid) % GROUPS])
    }

    /// Whether a page of the low half that ARM calls global may touch a range of it.
    fn has_globals(&self, va: u64, len: u64) -> bool {
        within_half(va, len).is_some_and(|part| {
            pieces(part).any(|piece| self.globals[piece / 64] >> (piece % 64) & 1 != 0)
        })
    }

    /// This vCPU runs no ARM code until [`Shadow::wake`], and need not be asked meanwhile.
    pub fn sleep<H: Hardware>(&mut self, h: &H) {
        self.asleep = true;
        h.store(self.shape.cpu(self.cpu, IN_USE), 0);
    }

    /// The end of [`Shadow::sleep`]. It has a full barrier, and then a look at what the vCPU has missed.
    pub fn wake<H: Hardware>(&mut self, h: &H) {
        self.asleep = false;
        h.store(self.shape.cpu(self.cpu, IN_USE), self.packed(self.now));
        h.fence();
        self.answer(h);
    }

    /// A `TLBI` for this vCPU alone, done at once. An ARM CPU may walk its tables again right behind it, so
    /// what they still say stays. macOS does one over gigabytes at most switches between programs, as a rule
    /// for nothing that has changed.
    pub fn invalidate_here<H: Hardware>(&mut self, h: &H, regime: &Regime, op: Op) {
        if op == Op::All {
            self.watch_again(h);
        }
        let (low, high) = match op {
            Op::All | Op::Space(_) => (Some(LOW), Some(HIGH)),
            Op::Range { va, len, .. } => match within_half(va, len) {
                Some(part) if is_high(va) => (None, Some(part)),
                part => (part, None),
            },
        };
        let about = |key: Key| !matches!(op, Op::Space(asid) if asid != key.asid);
        if let Some((va, last)) = low {
            let others = self.sets[..self.shape.sets].iter_mut().enumerate();
            for (_, set) in others.filter(|&(n, _)| n != self.now) {
                if set.key.is_some_and(about) {
                    let old = set.doubtful.unwrap_or((va, last));
                    set.doubtful = Some((old.0.min(va), old.1.max(last)));
                }
            }
            let now = self.sets[self.now];
            if now.key.is_some_and(about) {
                let what = (true, What::All);
                self.compare(h, regime, now.root, (va, last), what);
            }
        }
        // All sets share it. Its pages of one space are those of the set in use.
        if let Some(part) = high
            && !matches!(op, Op::Space(asid) if self.high_private != Some(asid))
        {
            if op == Op::All {
                self.compare_high(h, regime);
            } else {
                self.compare(h, regime, self.high_root, part, (true, What::All));
            }
        }
    }

    /// Drops the mappings between two addresses that ARM's tables no longer have like that. What was doubtful
    /// before now is not any more: a later change comes with a `TLBI` of its own. `loaded`: the CPU is using
    /// these tables. Whether anything went.
    fn compare<H: Hardware>(
        &self,
        h: &H,
        regime: &Regime,
        root: usize,
        part: (u64, u64),
        (loaded, what): (bool, What),
    ) -> bool {
        let (view, mut walker, mut gone) = (self.view(h), Walker::new(h, regime), false);
        // ARM's table of the last level that was looked at last: it is for more than one of ours.
        let mut last: Option<LastTable> = None;
        // By what the last level's tables and 2 MiB pages are for.
        let whole = if is_high(part.0) {
            part
        } else {
            whole_tables(part)
        };
        view.visit(h, (root, TOP), 2, whole, &mut |word, entry, at| {
            let end = at | ((1 << LARGE_BITS) - 1);
            let is_asked = at <= part.1 && end >= part.0;
            if (!is_asked || what == What::Common) && entry & COMMON == 0 {
                return;
            }
            let here = (at.max(part.0), end.min(part.1));
            if entry & (LARGE | SPLIT) != 0 {
                // The 2 MiB pages of a block are there together, as are those that a table has for one page of ARM's. So
                // the first says it for all, if the range has it. A kernel maps all memory by blocks.
                let first = at & !((1 << part_of(entry)) - 1);
                if (first == at || first < part.0) && differs(h, &view, &mut walker)(entry, at) {
                    let table = ((word - view.pool) / WORDS, 2);
                    gone |= view.drop_where(h, table, here, loaded, |_, _| true);
                }
                return;
            }
            if what == What::Blocks {
                return;
            }
            let table = view.next(entry);
            if last.is_none_or(|last| at < last.va || at > last.end()) {
                last = walker.last_table(at, false);
            }
            if entry & COMMON != 0 {
                // The name says what a table is for, not which one it is: one made anew for the same does as well, as its entries are
                // compared next. No other vCPU writes it.
                let of = h.load(view.about + ABOUT * table + OF) & !MARKS;
                if last.is_none_or(|last| name(last.packed(), at, of & FOR_ALL != 0) != of) {
                    h.store(word, 0);
                    if loaded {
                        h.forget_space();
                    }
                    gone = true;
                    return;
                }
                if !is_asked {
                    return;
                }
            }
            let compared = match &last {
                Some(of) => match Compared::begin(h, &self.watch, &view, (table, at), of) {
                    Some(begun) => Some(begun),
                    None => return,
                },
                None => None,
            };
            let same = view.is_same(h, &mut walker, table, here);
            if let Some(compared) = compared
                && here == (at, end)
            {
                compared.end(h, &self.watch, same);
            }
            if !same {
                let differs = differs(h, &view, &mut walker);
                gone |= view.drop_where(h, (table, 1), here, loaded, differs);
            }
        });
        gone
    }

    /// A `TLBI` for all vCPUs. Done when [`Shadow::finish`] returns.
    pub fn invalidate<H: Hardware>(&mut self, h: &H, op: Op) {
        let number = h.add(HEAD, 1);
        let at = ENTRIES + number as usize % self.shape.log * LOG_WORDS;
        let (kind, asid, va, len) = match op {
            Op::All => (0, 0, 0, 0),
            Op::Space(asid) => (1, asid, 0, 0),
            Op::Range {
                asid: Some(asid),
                va,
                len,
            } => (2, asid, va, len),
            Op::Range {
                asid: None,
                va,
                len,
            } => (3, 0, va, len),
        };
        // Whoever had this place a round ago may have been stopped before it wrote. Two writers at
        // once would leave a mixture of both, and readers waiting for ever.
        let before = number.checked_sub(self.shape.log as u64);
        while h.load(at) != before.map_or(0, |n| n + 1) {
            h.pause();
        }
        h.store(at, 0);
        h.store(at + 1, kind | u64::from(asid) << 16);
        h.store(at + 2, va);
        h.store(at + 3, len);
        h.store(at, number + 1);
        if let Some(place) = self.waiting.get_mut(self.waiting_count) {
            *place = op;
        }
        self.waiting_count += 1;
        self.waiting_for = number + 1;
    }

    /// Whether a `dsb` has something to wait for.
    pub fn unfinished(&self) -> bool {
        self.waiting_count != 0
    }

    /// The `dsb` after [`Shadow::invalidate`]: when it returns, no vCPU uses what was dropped, and
    /// all that they did with it is done.
    ///
    /// `others`, a bit for each, are vCPUs that are to be asked too, for something else that nobody waits for here.
    pub fn finish<H: Hardware>(&mut self, h: &H, others: u64) {
        let mut asked = 0u64;
        if self.waiting_count != 0 {
            h.fence();
            for cpu in (0..self.shape.cpus).filter(|&cpu| cpu != self.cpu) {
                if h.load(self.shape.cpu(cpu, FOLLOWED)) < self.waiting_for && self.may_use(h, cpu)
                {
                    asked |= 1 << cpu;
                }
            }
        }
        if asked | others != 0 {
            h.request(asked | others);
        }
        if self.waiting_count == 0 {
            return;
        }
        self.answer(h);
        let own = self.cpu;
        for cpu in (0..self.shape.cpus).filter(|&cpu| cpu != own) {
            let by_hand = h.load(self.shape.cpu(cpu, BY_HAND));
            while by_hand & 1 != 0 && h.load(self.shape.cpu(cpu, BY_HAND)) == by_hand {
                h.pause_for(cpu);
                self.answer(h);
            }
            while asked >> cpu & 1 != 0
                && h.load(self.shape.cpu(cpu, FOLLOWED)) < self.waiting_for
                && h.load(self.shape.cpu(cpu, IN_USE)) != 0
                && !h.is_held(cpu)
            {
                h.pause_for(cpu);
                self.answer(h);
            }
        }
        self.waiting_count = 0;
    }

    /// [`Shadow::finish`] if there is nobody to wait for. Whether it is done.
    pub fn finish_alone<H: Hardware>(&mut self, h: &H) -> bool {
        if self.waiting_count == 0 {
            return true;
        }
        h.fence();
        let others = || (0..self.shape.cpus).filter(|&cpu| cpu != self.cpu);
        if others().any(|cpu| {
            h.load(self.shape.cpu(cpu, FOLLOWED)) < self.waiting_for && self.may_use(h, cpu)
        }) || others().any(|cpu| h.load(self.shape.cpu(cpu, BY_HAND)) & 1 != 0)
        {
            return false;
        }
        self.answer(h);
        self.waiting_count = 0;
        true
    }

    /// Whether vCPU `cpu` may be using a mapping that this vCPU's unfinished `TLBI`s drop.
    fn may_use<H: Hardware>(&self, h: &H, cpu: usize) -> bool {
        let in_use = h.load(self.shape.cpu(cpu, IN_USE));
        if in_use == 0 {
            return false;
        }
        let Some(ops) = self.waiting.get(..self.waiting_count) else {
            return true;
        };
        let (root, asid) = ((in_use >> 16 & 0xffff_ffff) as usize, in_use as u16);
        let pool = self.shape.pool(cpu);
        ops.iter().any(|op| match *op {
            Op::All => true,
            Op::Space(of) => of == asid,
            Op::Range { asid: of, va, len } => {
                let Some((va, last)) = within_half(va, len) else {
                    return false;
                };
                let mut held = false;
                let here = of.is_none_or(|of| of == asid);
                let first = h.frame(pool);
                let view = View {
                    pool,
                    about: self.shape.about(cpu),
                    first,
                    frames: self.shape.frames,
                    passes: 0,
                };
                view.visit(h, (root, TOP), 1, (va, last), &mut |_, entry, _| {
                    held |= here || entry & ARM_GLOBAL != 0;
                });
                held
            }
        })
    }

    /// Entry `number` of the log; `None` if it has been written over since.
    fn read_op<H: Hardware>(&self, h: &H, number: u64, head: u64) -> Option<Op> {
        if head - number > self.shape.log as u64 {
            return None;
        }
        let at = ENTRIES + number as usize % self.shape.log * LOG_WORDS;
        loop {
            let stamp = h.load(at);
            if stamp > number + 1 {
                return None;
            }
            if stamp == number + 1 {
                break;
            }
            // Its writer has taken the number and is about to write.
            h.pause();
        }
        let (kind, va, len) = (h.load(at + 1), h.load(at + 2), h.load(at + 3));
        if h.load(at) != number + 1 {
            return None;
        }
        let asid = (kind >> 16) as u16;
        Some(match kind & 3 {
            0 => Op::All,
            1 => Op::Space(asid),
            2 => Op::Range {
                asid: Some(asid),
                va,
                len,
            },
            _ => Op::Range {
                asid: None,
                va,
                len,
            },
        })
    }

    fn view<H: Hardware>(&self, h: &H) -> View {
        let pool = self.pool;
        View {
            pool,
            about: self.about,
            first: h.frame(pool),
            frames: self.shape.frames,
            passes: 0,
        }
    }

    /// Drops what `op` names from the tables and from the TLB.
    fn apply<H: Hardware>(&mut self, h: &H, op: &Op) {
        self.apply_low(h, self.now, op, true);
        // In the other sets too, but for what the TLB may still have of them.
        let only = match *op {
            Op::Range { va, .. } if is_high(va) => {
                self.apply_high(h, op);
                return;
            }
            Op::Range { va, len, .. } if self.has_globals(va, len) => None,
            Op::All => None,
            Op::Space(asid) => Some(asid),
            Op::Range { asid, .. } => asid,
        };
        if let Some(asid) = only {
            let now = self.now;
            for set in self.held(asid).filter(|&set| set != now) {
                let gone = self.apply_low(h, set, op, false);
                self.sets[set].stale |= gone;
            }
        } else {
            self.for_all[self.for_all_count as usize % RECENT] = *op;
            self.for_all_count += 1;
        }
        self.apply_high(h, op);
    }

    /// The same for the high half, which all sets share.
    fn apply_high<H: Hardware>(&mut self, h: &H, op: &Op) {
        match *op {
            Op::All => self.drop_high(h),
            Op::Space(asid) => {
                if self.high_private == Some(asid) {
                    self.drop_high(h);
                }
            }
            Op::Range { asid, va, len } if is_high(va) => {
                let here = asid.is_none_or(|asid| self.high_private == Some(asid));
                self.drop_range(h, self.high_root, va, len, here, true);
            }
            Op::Range { .. } => (),
        }
    }

    /// The same for the low half of a set, which with `loaded` the CPU is using. Whether anything went.
    fn apply_low<H: Hardware>(&mut self, h: &H, set: usize, op: &Op, loaded: bool) -> bool {
        let Set {
            key: Some(key),
            root,
            frames,
            ..
        } = self.sets[set]
        else {
            return false;
        };
        match *op {
            Op::Space(asid) if asid != key.asid => false,
            Op::All | Op::Space(_) => {
                if frames == NONE {
                    return false;
                }
                self.empty(h, set);
                if loaded {
                    h.forget_space();
                }
                true
            }
            Op::Range { asid, va, len } if !is_high(va) => {
                let here = asid.is_none_or(|asid| asid == key.asid);
                if !here && !self.has_globals(va, len) {
                    return false;
                }
                let its = &mut self.sets[set];
                if !loaded
                    && its.commons
                    && let Some(part) = within_half(va, len)
                {
                    let old = its.told.unwrap_or(part);
                    its.told = Some((old.0.min(part.0), old.1.max(part.1)));
                }
                // Nothing to look for in most sets that missed one for another ASID.
                (loaded || here || its.globals) && self.drop_range(h, root, va, len, here, loaded)
            }
            Op::Range { .. } => false,
        }
    }

    /// Has a set no longer use the tables in common. Whether there were any.
    fn leave_common<H: Hardware>(&mut self, h: &H, set: usize, loaded: bool) -> bool {
        let its = &mut self.sets[set];
        its.age = self.age;
        if !core::mem::take(&mut its.commons) {
            return false;
        }
        let root = its.root;
        let mut left = false;
        self.view(h)
            .visit(h, (root, TOP), 2, LOW, &mut |word, entry, _| {
                if entry & COMMON != 0 {
                    h.store(word, 0);
                    left = true;
                }
            });
        if left && loaded {
            h.forget_space();
        }
        left
    }

    /// Has the CPU no longer find a set's own tables of the last level for a part of the low half. The next fault near them
    /// [takes them back](Shadow::take_over). Whether there were any.
    fn leave_own<H: Hardware>(&self, h: &H, root: usize, part: (u64, u64), loaded: bool) -> bool {
        let mut left = false;
        self.view(h)
            .visit(h, (root, TOP), 2, part, &mut |word, entry, _| {
                if entry & (LARGE | SPLIT | COMMON) == 0 {
                    h.store(word, entry & !PRESENT);
                    left = true;
                }
            });
        if left && loaded {
            h.forget_space();
        }
        left
    }

    /// Drops the mappings that touch a range: all, or with `here` false those ARM calls global.
    /// What is in tables in common is compared with ARM's instead, here for the set in use. It is as good for the other sets, so they
    /// go on from there.
    fn drop_range<H: Hardware>(
        &mut self,
        h: &H,
        root: usize,
        va: u64,
        len: u64,
        here: bool,
        loaded: bool,
    ) -> bool {
        let Some(part) = within_half(va, len) else {
            return false;
        };
        let mut gone = false;
        if loaded
            && !is_high(va)
            && let Some(regime) = self.regime
        {
            gone = self.compare(h, &regime, root, part, (true, What::Common));
        }
        let view = View {
            passes: COMMON,
            ..self.view(h)
        };
        // A `TLBI` for much of a set's own leaves that as it is, until the set is there again: mostly nothing has changed, and to
        // compare all of it costs less than the faults.
        if here && !is_high(va) && part.1 - part.0 >= (MANY as u64) << 14 {
            gone |= self.leave_own(h, root, part, loaded);
        }
        let goes = |entry, _| here || entry & ARM_GLOBAL != 0;
        view.drop_where(h, (root, TOP), part, loaded, goes) || gone
    }

    /// Maps what ARM's tables have at `va`, an address without a tag, for an access that faulted;
    /// or says what an ARM CPU does instead. `user`: the access is EL0's or like it. `pan`: EL1 may
    /// not touch what EL0 may.
    ///
    /// # Errors
    /// The fault that the access raises, or that the machine cannot go on.
    pub fn fill<H: Hardware>(
        &mut self,
        h: &H,
        regime: &Regime,
        va: u64,
        access: Access,
        user: bool,
        pan: bool,
    ) -> Result<Filled, Failed> {
        assert!(
            self.sets[self.now].key.is_some(),
            "no address space entered"
        );
        loop {
            let tables = Noted::new(h);
            let path = &mut self.paths[usize::from(is_high(va))];
            let mut walker = Walker::along(&tables, regime, path.as_ref(), va);
            let is_along = walker.is_along();
            let allowed = |leaf: Leaf| leaf.check(access, user, pan).map(|()| leaf);
            let leaf = walker.walk(va, user).and_then(allowed);
            if !is_along && let Some(new) = walker.path(va) {
                *path = Some(new);
            }
            let found = leaf
                .map_err(Failed::from)
                .and_then(|leaf| self.kind(h, regime, va, leaf));
            if let Ok(Found::Page(leaf)) = found {
                let part = largest_part(leaf, va);
                let beside = tables.beside(&part, regime.pa_bits);
                self.map(h, &part, (va, access), walker.packed_last(), &beside)?;
                self.compare_taken(h, regime);
                h.fence();
                // The page's entry and those of its neighbours: all of them stay, or none.
                if tables.is_same() {
                    return Ok(Filled::Mapped);
                }
                let len = if beside.iter().any(Option::is_some) {
                    (TOGETHER as u64) << part.bits
                } else {
                    1 << part.bits
                };
                self.drop_range(h, self.root_of(va), part.va & !(len - 1), len, true, true);
                continue;
            }
            // Nobody waits for a walk, so a table may have been given up and used for something else
            // under it. Whoever has read what is new in it also finds that nothing leads to it now.
            if tables.is_same() {
                return match found? {
                    Found::ByHand(leaf) => {
                        if leaf.allows.device {
                            self.devices[device_at(va)] = tables.known(regime, va, user, leaf);
                        }
                        Ok(Filled::ByHand(leaf))
                    }
                    Found::Page(_) => continue,
                };
            }
        }
    }

    /// What a page that ARM allows at `va` is for these tables.
    fn kind<H: Hardware>(
        &self,
        h: &H,
        regime: &Regime,
        va: u64,
        leaf: Leaf,
    ) -> Result<Found, Failed> {
        let closed = self.sets[self.now].closed;
        let kernel_only = closed && regime.on && !is_high(va) && !leaf.allows.user;
        let nothing_there = !regime.on && !h.is_memory(leaf.pa);
        let beyond = !is_high(va) && va >> HALF_BITS != 0;
        if is_device(h, &largest_part(leaf, va)) || kernel_only || nothing_there || beyond {
            return Ok(Found::ByHand(leaf));
        }
        let top = (va >> shift(TOP) & 511) as usize;
        if self.reserved.is_some_and(|(index, _)| index == top) {
            return Err(Failed::Reserved);
        }
        Ok(Found::Page(leaf))
    }

    /// Runs `access`, which walks ARM's tables with [`walk`](crate::walk::walk) and then reads or writes ARM's memory at
    /// the physical address it found. No `dsb` for a mapping that it uses returns before it is done.
    /// It must not wait for another vCPU.
    pub fn by_hand<H: Hardware, T>(&mut self, h: &H, access: impl FnOnce(&H) -> T) -> T {
        self.by_hand_with(h, |_, h| access(h))
    }

    /// The same for an access that may write, to two pages at most. Before it does, it calls [`Shadow::writes`] for each.
    pub fn by_hand_with<H: Hardware, T>(
        &mut self,
        h: &H,
        access: impl FnOnce(&mut Shadow, &H) -> T,
    ) -> T {
        if !self.watch.has_room(watch::IN_ONE) {
            self.keep_again(h, false);
        }
        let word = self.shape.cpu(self.cpu, BY_HAND);
        let turn = h.load(word);
        h.store(word, turn + 1);
        h.fence();
        let result = access(self, h);
        h.store(word, turn + 2);
        result
    }

    /// Whether [`Shadow::device`] may know the page at `va`, an address without a tag. It is quick to say.
    pub fn has_device(&self, va: u64) -> bool {
        self.devices[device_at(va)].is_some_and(|known| known.has(va))
    }

    /// The mapping of `va` for a read or a write that [`Shadow::by_hand_with`] runs, if that is a device's page which
    /// [`Shadow::fill`] has met, a walk now would end there as it did then, and the access is allowed. `None` says nothing at all.
    pub fn device<H: Hardware>(
        &self,
        h: &H,
        regime: &Regime,
        va: u64,
        (write, user, pan): (bool, bool, bool),
    ) -> Option<&Leaf> {
        let known = self.devices[device_at(va)].as_ref()?;
        known.leaf(h, regime, va, (write, user, pan))
    }

    fn root_of(&self, va: u64) -> usize {
        if is_high(va) {
            self.high_root
        } else {
            self.sets[self.now].root
        }
    }

    /// Writes the entries of one ARM mapping, or of the part of it that one x86 page covers where
    /// it is a run of entries, for an access to `va`. `of`: ARM's table of the last level that says so, as
    /// [`LastTable::packed`] gives it, or 0.
    fn map<H: Hardware>(
        &mut self,
        h: &H,
        leaf: &Leaf,
        (va, access): (u64, Access),
        of: u64,
        beside: &Beside,
    ) -> Result<(), Failed> {
        let high = is_high(leaf.va);
        let own = if leaf.bits >= LARGE_BITS {
            LARGE_BITS
        } else {
            PAGE_BITS
        };
        let level = if own == LARGE_BITS { 2 } else { 1 };
        let allows = &leaf.allows;
        // A table for pages of 64 KiB has more of them than [`whole_tables`] says.
        let name = if level == 1 && !high && leaf.bits < 16 && of != 0 {
            name(of, leaf.va, allows.global)
        } else {
            0
        };
        let is_common = name != 0 && allows.user && !allows.write;
        let table = loop {
            let found = self
                .table(h, leaf.va, level, (name, is_common))
                .and_then(|table| {
                    let of = h.load(self.about(table, OF)) & !MARKS;
                    if of == 0 || is_common && of == name {
                        return Ok(table);
                    }
                    self.set_apart(h, table, leaf.va)
                });
            match found {
                Ok(table) => break table,
                Err(NoFrame) => self.make_room(h)?,
            }
        };
        // Only now: making room may have emptied the high half, and with it this.
        if high && !leaf.allows.global {
            let asid = self.sets[self.now].key.map_or(0, |k| k.asid);
            self.high_private = Some(asid);
        }
        self.sets[self.now].kernels |= !high && !leaf.allows.user;
        if !high && leaf.allows.global {
            for piece in pieces((leaf.va, leaf.va + ((1 << leaf.bits) - 1))) {
                self.globals[piece / 64] |= 1 << (piece % 64);
            }
            let is_own = !is_common || h.load(self.about(table, OF)) == 0;
            self.sets[self.now].globals |= is_own;
        }
        let first = (leaf.va >> own & 511) as usize;
        // A part of a larger mapping, which the ARM system has replaced and not told yet. Its `TLBI`
        // may name any address of the larger one, so what is left must not lose touch with this.
        let old = h.load(self.word(table, first));
        if old & PRESENT != 0 && part_of(old) > leaf.bits {
            self.drop_range(h, self.root_of(leaf.va), leaf.va, 1, true, true);
        }
        if own == PAGE_BITS {
            let seen = self.about(table, SEEN);
            if h.load(seen) != of {
                h.store(seen, 0);
                if high {
                    self.places.doubt(leaf.va);
                }
            }
        } else if high && old & PRESENT == 0 {
            self.places.add_block();
        }
        if !self.watch.has_room(1) {
            self.keep_again(h, false);
        }
        // All that is mapped at once lies in the same 2 MiB, if it is less.
        let near = leaf.allows.write
            && (own == LARGE_BITS || self.watch.is_near(h, h.guest_physical(leaf.pa)));
        let all = first..first + (1 << (leaf.bits - own));
        // One mapping's entries differ in their addresses alone.
        let value = value(h, leaf, leaf.va, own);
        let of_part = |n: usize| (n as u64) << own;
        if !near && self.put_all(h, table, all.clone(), value) {
            // If nothing is at the pages beside it either, they are spared a fault of their own.
            for &(va, pa) in beside.iter().flatten() {
                let pa = h.guest_physical(pa);
                if leaf.allows.write && self.watch.is_near(h, pa) {
                    continue;
                }
                let first = (va >> own & 511) as usize;
                let beside = first..first + all.len();
                self.put_all(h, table, beside, value & !ADDRESS | pa);
            }
            return Ok(());
        }
        let (mut replaced, mut table_replaced) = (0, false);
        for n in 0..all.len() {
            let old = h.load(self.word(table, first + n));
            let at = leaf.va + of_part(n);
            let mut new = value + of_part(n);
            let is_split = old & SPLIT != 0 && self.view(h).allowed(h, old) == new;
            if is_split || near && self.watch.is_wanted(h, new) {
                let touched = (va ^ at) >> own == 0;
                if touched && access == Access::Write {
                    new = self.open(h, (old, new), va);
                    if new == old {
                        // It is split, and the page is as it is to be.
                        h.forget(va);
                        continue;
                    }
                } else if self.view(h).allowed(h, old) == new {
                    // It may be one that writes, and is listed.
                    if !touched {
                        continue;
                    }
                    new = old;
                } else {
                    new = watch::withheld(new);
                }
            }
            self.put(h, table, first + n, new);
            // An entry with other rights, or a table of smaller pages, may be in the TLB.
            if old & PRESENT != 0 {
                table_replaced |= own == LARGE_BITS && old & LARGE == 0;
                replaced += 1;
                if replaced <= MANY {
                    h.forget(at);
                }
            }
        }
        if replaced > MANY || table_replaced {
            if high {
                h.forget_all()
            } else {
                h.forget_space()
            }
        }
        Ok(())
    }

    /// The table of `level` that covers `va` in the tables in use, made with those above it. `name`: that of one of the last level, or 0,
    /// and whether a new one may be in common.
    fn table<H: Hardware>(
        &mut self,
        h: &H,
        va: u64,
        level: u32,
        (name, is_common): (u64, bool),
    ) -> Result<usize, NoFrame> {
        let high = is_high(va);
        let mut table = self.root_of(va);
        for at in (level + 1..=TOP).rev() {
            let index = (va >> shift(at) & 511) as usize;
            let word = self.word(table, index);
            let mut entry = h.load(word);
            if entry & PRESENT == 0 && at == 2 && !high {
                self.take_over(h, table, name, va);
                entry = h.load(word);
            }
            if entry & PRESENT != 0 && entry & (LARGE | SPLIT) == 0 {
                table = (((entry & ADDRESS) - self.physical(h, 0)) >> PAGE_BITS) as usize;
                continue;
            }
            if entry & PRESENT != 0 {
                // Smaller pages where a large one was: the ARM system has changed its tables and
                // not told yet. The large one goes, with all it was a part of.
                let page = va & !((1 << LARGE_BITS) - 1);
                let root = self.root_of(va);
                self.drop_range(h, root, page, 1 << LARGE_BITS, true, true);
            }
            let new = self.take_for(h, high)?;
            if high && at == 2 {
                self.places.add_table(va);
            }
            let mut value = self.physical(h, new) | TO_TABLE;
            if at == 2 && is_common {
                self.offer(h, new, name);
                self.sets[self.now].commons = true;
                value |= COMMON;
            }
            self.put(h, table, index, value);
            if high && at == TOP {
                // The root in use has the high half's entries copied.
                self.put(h, self.sets[self.now].root, index, value);
                self.high_time += 1;
                self.sets[self.now].high = self.high_time;
            }
            table = new;
        }
        Ok(table)
    }
}

/// A vCPU's frames, for reading its tables, by itself or by another. Another may read a frame that
/// is given back and taken again meanwhile, and sees some entry of now or then: both say no more
/// than that the vCPU may use a mapping, or that it was in the monitor and did not.
struct View {
    pool: usize,
    about: usize,
    first: u64,
    frames: usize,
    /// Behind entries with one of these bits it doesn't look.
    passes: u64,
}

impl View {
    /// What ARM lets be done by an entry, as if nothing were [`watch::WITHHELD`] and no page [`SPLIT`].
    fn allowed<H: Hardware>(&self, h: &H, entry: u64) -> u64 {
        if entry & SPLIT == 0 {
            return watch::allowed(entry);
        }
        let first = h.load(self.pool + self.next(entry) * WORDS);
        watch::allowed(first) | LARGE
    }

    /// The frame of the table that an entry leads to.
    fn next(&self, entry: u64) -> usize {
        ((entry & ADDRESS).wrapping_sub(self.first) >> PAGE_BITS) as usize
    }

    /// Whether the entries of a table of the last level that touch a range, of its own addresses, are what ARM's
    /// tables say now. False also where that takes a closer look.
    fn is_same<H: Hardware>(
        &self,
        h: &H,
        walker: &mut Walker<'_, H>,
        table: usize,
        (va, last): (u64, u64),
    ) -> bool {
        const PAGES: usize = 1 << (LARGE_BITS - PAGE_BITS);
        let Some(of) = walker.last_table(va, false) else {
            return false;
        };
        // The entries for one page of ARM's lie side by side: a fill makes them all, and they go together. So the first
        // says it for all.
        let step = 1 << (of.page_bits() - PAGE_BITS);
        let index = |va: u64| (va >> PAGE_BITS) as usize % PAGES;
        let lines = !0 << (index(va) / LINE) & !0 >> (63 - index(last) / LINE);
        let start = va & !((1 << LARGE_BITS) - 1);
        // What is not the address in an entry and in ARM's, in the last pair that was looked at closely. The next ones
        // are most often of the same kind.
        let mut kinds = (0, 0);
        let mut differs = differs(h, self, walker);
        for line in ones(h.load(self.about + ABOUT * table + FILLED) & lines) {
            let end = (line + 1) * LINE;
            let mut next = (line * LINE + step - 1) & !(step - 1);
            // Which of them are there is as good as by chance, so the CPU isn't made to guess it.
            while next < end {
                let index = next;
                next += step;
                let entry = h.load(self.pool + table * WORDS + index);
                let at = start | (index as u64) << PAGE_BITS;
                let Some(arm) = of.entry(h, of.index(at)) else {
                    return false;
                };
                let kind = (entry & !ADDRESS, arm & !ARM_ADDRESS);
                let other = (kind.0 ^ kinds.0)
                    | (kind.1 ^ kinds.1)
                    | (entry & ADDRESS ^ h.guest_physical(arm & ARM_ADDRESS));
                if other & (entry & PRESENT).wrapping_neg() == 0 {
                    continue;
                }
                if differs(entry, at) {
                    return false;
                }
                // How large one of a run counts as is not said by its kind.
                if arm >> 52 & 1 == 0 {
                    kinds = kind;
                }
            }
        }
        true
    }

    /// Drops the mappings between two addresses of which `goes` says so by an entry and its address, from `table`, one
    /// of some level, and those below. `loaded`: the CPU is using these tables. Whether anything went.
    fn drop_where<H: Hardware>(
        &self,
        h: &H,
        table: (usize, u32),
        part: (u64, u64),
        loaded: bool,
        mut goes: impl FnMut(u64, u64) -> bool,
    ) -> bool {
        let mut count = 0;
        let mut drop = |h: &H, (word, at): (usize, u64), split: bool| {
            h.store(word, 0);
            let frame = (word - self.pool) / WORDS;
            if h.load(self.about + ABOUT * frame + OF) & SHARED != 0 {
                let lost = self.about + LOST;
                h.store(lost, h.load(lost) + 1);
            }
            count += 1;
            if split {
                // The TLB has its pages one by one.
                count += MANY;
            }
            if loaded && count <= MANY {
                h.forget(at);
            }
        };
        self.visit(h, table, 1, part, &mut |word, entry, at| {
            if !goes(entry, at) {
                return;
            }
            let own = size(entry);
            // An ARM mapping larger than the entry goes as a whole: its entries lie side by side,
            // as a fill makes them all, within one table.
            let index = at >> own & 511;
            let run = 1u64 << (part_of(entry).max(own) - own);
            let start = index & !(run - 1);
            for other in start..start + run {
                let word = word - index as usize + other as usize;
                let entry = h.load(word);
                if entry & PRESENT != 0 {
                    let at = at.wrapping_sub(index << own).wrapping_add(other << own);
                    drop(h, (word, at), entry & SPLIT != 0);
                }
            }
        });
        if loaded && count > MANY {
            if is_high(part.0) {
                h.forget_all()
            } else {
                h.forget_space()
            }
        }
        count > 0
    }

    /// Calls `with` for each entry that touches a range: its word, its value and its first address. It goes through
    /// `table`, one of some level, and those below it down to the level `to`, but no further than to an entry for a
    /// page. One that is [`SPLIT`] counts as a page, but for `to` 0, which goes on to all there are. `with` may clear entries.
    fn visit<H: Hardware>(
        &self,
        h: &H,
        (table, level): (usize, u32),
        to: u32,
        (va, last): (u64, u64),
        with: &mut impl FnMut(usize, u64, u64),
    ) {
        if table >= self.frames {
            return;
        }
        let shift = shift(level);
        let index = |va: u64| (va >> shift) as usize % WORDS;
        let (first, end) = (index(va), index(last) + 1);
        let start = va >> shift >> 9 << 9 << shift;
        let lines = !0 << (first / LINE) & !0 >> (63 - (end - 1) / LINE);
        let mut filled = h.load(self.about + ABOUT * table + FILLED) & lines;
        while filled != 0 {
            let line = filled.trailing_zeros() as usize * LINE;
            filled &= filled - 1;
            for index in line.max(first)..(line + LINE).min(end) {
                let word = self.pool + table * WORDS + index;
                let entry = h.load(word);
                if entry & PRESENT == 0 || entry & self.passes != 0 {
                    continue;
                }
                let at = start | (index as u64) << shift;
                if level == to.max(1) || entry & LARGE != 0 || entry & SPLIT != 0 && to != 0 {
                    with(word, entry, at);
                } else {
                    let part = (at.max(va), (at | ((1 << shift) - 1)).min(last));
                    self.visit(h, (self.next(entry), level - 1), to, part, with);
                }
            }
        }
    }
}
