//! The ARM system on the machine: its page tables, what it does to them, and what it may count on.
//!
//! It keeps ARM's rules and no more. A page is only free, or without a right, once a `dsb` after the
//! `TLBI` has returned, on any CPU that began the `TLBI` when the change to the tables was there to
//! see. From then on no access may reach the page, or use the right. Each access says for which
//! address, in which address space, it was made, so one that lands in another's page is seen too.
use crate::x86::{Pending, Random, World};
use mmu::{Access, Fault, Key, Leaf, Op, Regime, Registers, Tables, walk};
use std::collections::{HashMap, VecDeque};

const PAGE: u64 = 0x4000;
const TABLES: u64 = 0x1000_0000;
const TABLES_END: u64 = TABLES + 64 * PAGE;
pub(crate) const PAGES_OF_TABLES: usize = 512;
/// Room for a table that [`Guest`] leaves alone. There is no other: a walk that leads out of these
/// tables ends in an external abort.
pub(crate) const SPARE_TABLE: u64 = TABLES_END - PAGE;
const PAGE_BITS: u32 = 14;
/// 128 pages that say of themselves that they are one mapping.
const RUN_BITS: u32 = 21;
const BLOCK_BITS: u32 = 25;
const PA_BITS: u32 = 38;
/// How far from its ARM physical address the machine has memory.
pub(crate) const MEMORY_MOVED: u64 = 1 << 38;
pub(crate) const MEMORY_ENDS: u64 = 0x10_0000_0000;

/// A word of ARM's page tables, if there is memory.
pub(crate) fn read(tables: &HashMap<u64, u64>, at: u64) -> Option<u64> {
    (TABLES..TABLES_END)
        .contains(&at)
        .then(|| tables.get(&at).copied().unwrap_or(0))
}

/// Which 4 KiB of the tables, and of what is behind them up to 2 MiB, are at an ARM physical address.
pub(crate) fn page_of_tables(at: u64) -> Option<usize> {
    let page = at.checked_sub(TABLES)? >> 12;
    (page < PAGES_OF_TABLES as u64).then_some(page as usize)
}

/// Where the kernel has all tables: as one block, page by page, and in the low half of each program that has one.
pub(crate) const TABLES_AT: u64 = TABLES;
pub(crate) const WINDOWS: [u64; 3] = [
    !0 << 47 | 10 << 36 | 3 << BLOCK_BITS,
    !0 << 47 | 10 << 36 | 4 << BLOCK_BITS,
    2 << BLOCK_BITS,
];

/// The tables as one CPU sees them in one moment.
struct Seen<'a>(&'a HashMap<u64, u64>, &'a VecDeque<Pending>);
impl Tables for Seen<'_> {
    fn read(&self, at: u64) -> Option<u64> {
        let own = self.1.iter().rev().filter_map(|p| match p {
            Pending::Table(to, value) if *to == at => Some(*value),
            _ => None,
        });
        own.chain(read(self.0, at)).next()
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Space {
    pub(crate) key: Key,
    pub(crate) regime: Regime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// A table of pages.
    Pages,
    /// One block of 32 MiB: which page.
    Block(usize),
    /// No entry leads here, and the tables may have been used for something else.
    Nothing,
}

/// The 32 MiB that one table of pages maps.
#[derive(Debug)]
struct Region {
    va: u64,
    /// The address spaces that have it.
    spaces: Vec<usize>,
    asids: Vec<u16>,
    global: bool,
    /// The entries that lead to it.
    links: Vec<u64>,
    /// What they hold, leading to pages.
    link: u64,
    /// The entry of a middle table that belongs to this region alone: it is used again with the rest.
    middle: Option<(u64, u64)>,
    blocks: bool,
    state: State,
    busy: bool,
}

/// A place for a page, or for a run of them.
#[derive(Debug)]
struct Slot {
    region: usize,
    va: u64,
    bits: u32,
    entry: u64,
    page: Option<usize>,
    busy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rights {
    /// The access flag.
    flag: bool,
    user: bool,
    write: bool,
}

/// Where a device's memory is plain memory too: in every second 256 KiB.
pub(crate) fn is_plain(pa: u64, len: u64) -> bool {
    pa >> 18 & 1 == 1 && pa >> 18 == (pa + len - 1) >> 18
}

/// Physical memory of one size, and what the ARM system may count on for it.
#[derive(Debug)]
struct Page {
    pa: u64,
    bits: u32,
    /// The region and address it is for. `None`: it is free.
    holder: Option<(usize, u64)>,
    rights: Rights,
    device: bool,
}

/// An access, when it takes effect.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Use {
    pub(crate) space: usize,
    pub(crate) va: u64,
    /// ARM's physical address.
    pub(crate) pa: u64,
    pub(crate) write: bool,
    pub(crate) user: bool,
    pub(crate) by_hand: bool,
}

/// What a `TLBI` has to drop.
#[derive(Clone, Copy, Debug)]
enum Target {
    Mapping { region: usize, va: u64, bits: u32 },
    Space(u16),
}

#[derive(Clone, Debug)]
enum After {
    Free(usize),
    Rights(usize, Rights),
    SlotEmpty(usize),
    SlotReady(usize),
    RegionReady(usize),
    /// The region leads nowhere; its tables are used for something else first.
    Reuse(usize),
}

/// Something taken away, until a `dsb` says that it is gone.
#[derive(Clone, Debug)]
struct Change {
    target: Target,
    after: Vec<After>,
    seen: bool,
    done: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Release {
    Slot(usize),
    Region(usize),
    Change(usize),
    /// A vCPU's first or second own page is at another place, or it has moved it itself.
    Own(usize, usize, Option<u64>),
}

/// Who may change the entry for a vCPU's own page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Move {
    Anybody,
    /// Somebody is at it.
    Busy,
    /// Another vCPU has moved it there. The one whose page it is may count on that after a `TLBI` for itself alone.
    Told(u64),
}

/// An access that `fill` is asked about, and each right answer since it began.
#[derive(Debug)]
pub(crate) struct Question {
    pub(crate) regime: Regime,
    pub(crate) va: u64,
    pub(crate) access: Access,
    pub(crate) user: bool,
    pub(crate) pan: bool,
    pub(crate) answers: Vec<Result<Leaf, Fault>>,
}

/// How often what the test is about has happened.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub(crate) loads: u64,
    pub(crate) stores: u64,
    pub(crate) by_hand: u64,
    /// To devices, by walks that had been done before.
    pub(crate) known: u64,
    pub(crate) faults: u64,
    pub(crate) requests: u64,
    pub(crate) changes: u64,
    /// A second CPU's `dsb` was the first to return.
    pub(crate) joined: u64,
    /// A `TLBI` was finished with no `dsb`, as nobody had to be waited for.
    pub(crate) alone: u64,
    /// A `dsb` did not wait for a CPU that was asked and stood still.
    pub(crate) held: u64,
    pub(crate) reused_tables: u64,
    /// Another vCPU moved one's own page.
    pub(crate) moved: u64,
    /// Pages of tables that nobody could write unseen at the end, and how often one was written after that.
    pub(crate) kept: u64,
    pub(crate) written: u64,
}

impl Counts {
    pub(crate) fn add(&mut self, other: &Counts) {
        self.loads += other.loads;
        self.stores += other.stores;
        self.by_hand += other.by_hand;
        self.known += other.known;
        self.faults += other.faults;
        self.requests += other.requests;
        self.changes += other.changes;
        self.joined += other.joined;
        self.alone += other.alone;
        self.held += other.held;
        self.reused_tables += other.reused_tables;
        self.moved += other.moved;
        self.kept += other.kept;
        self.written += other.written;
    }
}

/// A page that one CPU alone uses: the place of its entry, and its address.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Own {
    pub(crate) entry: u64,
    pub(crate) va: u64,
}

impl Own {
    /// What the entry holds while the page is at `pa`.
    pub(crate) fn at(self, pa: u64) -> u64 {
        let rights = Rights {
            flag: true,
            user: false,
            write: false,
        };
        entry(pa, PAGE_BITS, rights, self.va >> 63 != 0, false)
    }
}

pub(crate) struct Guest {
    pub(crate) spaces: Vec<Space>,
    /// For each CPU an address space with a page of its own, and a page of the kernel's.
    pub(crate) own: Vec<(Space, [Own; 2])>,
    pub(crate) moves: Vec<[Move; 2]>,
    regions: Vec<Region>,
    slots: Vec<Slot>,
    /// Those that most of what happens is about.
    hot: Vec<usize>,
    /// The region that all programs reach by one table, each through an entry of its own, if most is about that: then its table is seldom
    /// written, so that the vCPUs keep what it says, and it is those entries that go, while a `TLBI` names one program's number.
    libraries: Option<usize>,
    pages: Vec<Page>,
    changes: Vec<Change>,
    pub(crate) questions: Vec<Option<Question>>,
    pub(crate) counts: Counts,
    /// The tables' first contents.
    first: Vec<(u64, u64)>,
}

/// What a CPU stores to change the tables, and the change that then needs a `TLBI`.
pub(crate) struct Plan {
    pub(crate) stores: Vec<Pending>,
    pub(crate) change: Option<usize>,
}

fn entry(pa: u64, bits: u32, rights: Rights, global: bool, device: bool) -> u64 {
    let kind = if bits == BLOCK_BITS { 1 } else { 3 };
    pa | kind
        | u64::from(device) << 2
        | u64::from(rights.user) << 6
        | u64::from(!rights.write) << 7
        | u64::from(rights.flag) << 10
        | u64::from(!global) << 11
        | u64::from(bits == RUN_BITS) << 52
}

impl Guest {
    /// `spaces`: 2 to 4 address spaces. The first and the third have the same number, and the third
    /// no low half: so a kernel keeps itself off a program's memory without changing the number.
    pub(crate) fn new(random: &mut Random, spaces: usize, cpus: usize) -> Guest {
        let mut tables = (0..64).map(|n| TABLES + n * PAGE);
        let mut table = || tables.next().unwrap();
        let asids = [1u16, 2, 1, 3];
        let ttbr1: HashMap<u16, u64> = [1, 2, 3].map(|asid| (asid, table())).into();
        let ttbr0: Vec<u64> = asids.iter().map(|_| table()).collect();
        let mut g = Guest {
            spaces: Vec::new(),
            own: Vec::new(),
            moves: vec![[Move::Anybody; 2]; cpus],
            regions: Vec::new(),
            slots: Vec::new(),
            hot: Vec::new(),
            libraries: None,
            pages: Vec::new(),
            changes: Vec::new(),
            questions: (0..cpus).map(|_| None).collect(),
            counts: Counts::default(),
            first: Vec::new(),
        };
        let space = |asid: u16, ttbr0: u64, ttbr1: u64| {
            let registers = Registers {
                sctlr: 1,
                tcr: 17 | 17 << 16 | 2 << 14 | 1 << 30 | 5 << 32 | 1 << 36,
                ttbr0: ttbr0 | u64::from(asid) << 48,
                ttbr1,
                mair: 0x04ff,
                pa_bits: PA_BITS,
            };
            Space {
                key: Key { asid, table: ttbr0 },
                regime: Regime::new(&registers).unwrap(),
            }
        };
        for (n, asid) in asids.iter().enumerate().take(spaces) {
            g.spaces.push(space(*asid, ttbr0[n], ttbr1[asid]));
        }
        let full: Vec<usize> = (0..spaces).filter(|n| *n != 2).collect();
        let (shared, kernel, kernel_pages) = (table(), table(), table());
        let small = |at: u64| (at, PAGE_BITS);
        let windows = table();
        g.first.push((kernel + 2 * 8, windows | 3));
        // All tables, for the kernel alone.
        let all_tables = table();
        g.first.push((kernel + 3 * 8, TABLES | 0x401));
        g.first.push((kernel + 4 * 8, all_tables | 3));
        for n in 0..64 {
            g.first
                .push((all_tables + n * 8, (TABLES + n * PAGE) | 0x403));
        }
        for cpu in 0..cpus as u64 {
            let (low, near, pages, high) = (table(), table(), table(), table());
            g.first.push((low, near | 3));
            g.first.push((near + 8, pages | 3));
            g.first.push((high + 10 * 8, kernel | 3));
            let own = [
                Own {
                    entry: pages + 9 * 8,
                    va: (1 << 25) + 9 * PAGE,
                },
                Own {
                    entry: windows + cpu * 8,
                    va: (!0 << 47 | 10 << 36 | 2 << 25) + cpu * PAGE,
                },
            ];
            g.own.push((space(4 + cpu as u16, low, high), own));
        }
        for &n in &full {
            let (near, near_pages, far, far_pages) = (table(), table(), table(), table());
            g.first.push((ttbr0[n], near | 3));
            g.region(
                1 << 25,
                &[n],
                false,
                vec![near + 8],
                near_pages,
                None,
                &[small(0), small(1), small(5), small(700), (128, RUN_BITS)],
            );
            g.first.push((near + 3 * 8, shared | 3));
            g.first.push((near + 2 * 8, TABLES | 0x401 | 1 << 11));
            g.region(
                1000 << 36 | 5 << 25,
                &[n],
                false,
                vec![ttbr0[n] + 1000 * 8],
                far_pages,
                Some(far + 5 * 8),
                &[small(0), small(700), small(2047)],
            );
            // The high half's own pages of an address space, as where a kernel hides itself from
            // programs.
            let (own, own_pages) = (table(), table());
            let same: Vec<usize> = (0..spaces).filter(|m| asids[*m] == asids[n]).collect();
            g.first.push((ttbr1[&asids[n]] + 1500 * 8, own | 3));
            g.first.push((ttbr1[&asids[n]] + 10 * 8, kernel | 3));
            g.region(
                !0 << 47 | 1500 << 36 | 2 << 25,
                &same,
                false,
                vec![own + 2 * 8],
                own_pages,
                None,
                &[small(3), small(4)],
            );
        }
        // A page of programs that is the same in all of them, though each has its own entry above it.
        let links = g.first.iter().filter(|(_, to)| *to == shared | 3);
        let links = links.map(|(at, _)| *at).collect();
        g.region(
            3 << 25,
            &full,
            true,
            links,
            shared,
            None,
            &[small(0), small(9)],
        );
        let libraries = g.regions.len() - 1;
        let all: Vec<usize> = (0..spaces).collect();
        g.region(
            !0 << 47 | 10 << 36 | 1 << 25,
            &all,
            true,
            vec![kernel + 8],
            kernel_pages,
            None,
            &[small(0), small(1), (128, RUN_BITS)],
        );
        // Fewer pages than places, so that a page that is given up is soon another's.
        for (from, bits, count) in [
            (0x1_0000_0000, PAGE_BITS, 8),
            (0x2_0000_0000, RUN_BITS, 2),
            (0x3_0000_0000, BLOCK_BITS, 2),
        ] {
            g.pages.extend((0..count).map(|n| Page {
                pa: from + (n << bits),
                bits,
                holder: None,
                rights: Rights {
                    flag: false,
                    user: false,
                    write: false,
                },
                device: false,
            }));
        }
        let hot = 1 + random.below(3);
        g.hot = (0..hot).map(|_| random.below(g.slots.len())).collect();
        if random.one_in(3) {
            g.hot = g.slots_of(libraries);
            g.libraries = Some(libraries);
        }
        g
    }

    #[expect(clippy::too_many_arguments, reason = "called in one place, by name")]
    fn region(
        &mut self,
        va: u64,
        spaces: &[usize],
        global: bool,
        links: Vec<u64>,
        pages: u64,
        middle: Option<u64>,
        slots: &[(u64, u32)],
    ) {
        let link = middle.map_or(pages, |m| m & !(PAGE - 1)) | 3;
        self.first.extend(links.iter().map(|at| (*at, link)));
        self.first.extend(middle.map(|m| (m, pages | 3)));
        let mut asids: Vec<u16> = spaces.iter().map(|n| self.spaces[*n].key.asid).collect();
        asids.dedup();
        self.slots.extend(slots.iter().map(|&(n, bits)| Slot {
            region: self.regions.len(),
            va: va + n * PAGE,
            bits,
            entry: pages + n * 8,
            page: None,
            busy: false,
        }));
        self.regions.push(Region {
            va,
            spaces: spaces.to_vec(),
            asids,
            global,
            links,
            link,
            middle: middle.map(|m| (m, pages | 3)),
            blocks: middle.is_none(),
            state: State::Pages,
            busy: false,
        });
    }

    pub(crate) fn first_tables(&self) -> HashMap<u64, u64> {
        self.first.iter().copied().collect()
    }

    pub(crate) fn release(&mut self, what: Release) {
        match what {
            Release::Slot(slot) => self.slots[slot].busy = false,
            Release::Region(region) => self.regions[region].busy = false,
            Release::Change(change) => self.changes[change].seen = true,
            Release::Own(cpu, which, to) => {
                self.moves[cpu][which] = to.map_or(Move::Anybody, Move::Told);
            }
        }
    }

    fn a_slot(&self, random: &mut Random) -> usize {
        if random.one_in(4) {
            random.below(self.slots.len())
        } else {
            random.pick(&self.hot)
        }
    }

    /// Where the entry for the page at `va` is.
    pub(crate) fn entry_of(&self, space: usize, va: u64) -> u64 {
        let slot = self
            .slots
            .iter()
            .find(|s| {
                let r = &self.regions[s.region];
                r.va == va >> BLOCK_BITS << BLOCK_BITS && r.spaces.contains(&space)
            })
            .unwrap();
        (slot.entry & !(PAGE - 1)) + (va >> PAGE_BITS & 0x7ff) * 8
    }

    /// The table whose entries lead to tables of pages, or to blocks, around `va`.
    pub(crate) fn table_above(&self, space: usize, va: u64) -> u64 {
        let here =
            |r: &&Region| r.va == va >> BLOCK_BITS << BLOCK_BITS && r.spaces.contains(&space);
        self.regions.iter().find(here).unwrap().links[0] & !(PAGE - 1)
    }

    /// An address that is mapped now and then.
    pub(crate) fn any_address(&self, random: &mut Random) -> u64 {
        let slot = &self.slots[self.a_slot(random)];
        let from = if random.one_in(5) {
            (self.regions[slot.region].va, BLOCK_BITS)
        } else {
            (slot.va, slot.bits)
        };
        from.0 + (random.next() & ((1 << from.1) - 1))
    }

    /// The same, or one by which the tables are written.
    pub(crate) fn any_place(&self, random: &mut Random) -> u64 {
        if random.one_in(6) {
            random.pick(&WINDOWS) + (random.next() % (TABLES_END - TABLES))
        } else {
            self.any_address(random)
        }
    }

    /// An address for an access in `space`: mostly one that is mapped there.
    pub(crate) fn address_in(&self, random: &mut Random, space: usize) -> u64 {
        for _ in 0..8 {
            let n = self.a_slot(random);
            let slot = &self.slots[n];
            let region = &self.regions[slot.region];
            let block = matches!(region.state, State::Block(_));
            if region.spaces.contains(&space) && (block || slot.page.is_some()) {
                return slot.va + (random.next() & ((1 << slot.bits) - 1));
            }
        }
        self.any_address(random)
    }

    fn check(&self, u: &Use) -> Result<(), String> {
        let page = self.pages.iter().find(|p| p.pa == u.pa >> p.bits << p.bits);
        let page = page.ok_or("an access goes where no page is")?;
        let (region, va) = page.holder.ok_or("an access reaches a freed page")?;
        let here = &self.regions[region];
        if !here.spaces.contains(&u.space) {
            return Err("an access reaches a page of another address space".into());
        }
        if u.va.wrapping_sub(va) != u.pa - page.pa {
            return Err("an access reaches the page of another address".into());
        }
        let r = page.rights;
        if !r.flag || u.write && !r.write || u.user && !r.user {
            return Err(format!("an access uses a right that is gone: {r:?}"));
        }
        if page.device && !is_plain(u.pa, 1) && !u.by_hand {
            return Err("an ordinary access reaches a device".into());
        }
        Ok(())
    }

    fn free_page(&self, random: &mut Random, bits: u32) -> Option<usize> {
        let free = |n: &usize| self.pages[*n].bits == bits && self.pages[*n].holder.is_none();
        let free: Vec<usize> = (0..self.pages.len()).filter(free).collect();
        (!free.is_empty()).then(|| random.pick(&free))
    }

    fn slots_of(&self, region: usize) -> Vec<usize> {
        let of = |n: &usize| self.slots[*n].region == region;
        (0..self.slots.len()).filter(of).collect()
    }

    fn idle(&self, region: usize) -> bool {
        !self.regions[region].busy && self.slots_of(region).iter().all(|n| !self.slots[*n].busy)
    }

    /// Gives a page to an address, and the entries that say so.
    fn give(
        &mut self,
        random: &mut Random,
        page: usize,
        region: usize,
        va: u64,
        entry_at: &[u64],
    ) -> Vec<Pending> {
        let rights = Rights {
            flag: !random.one_in(8),
            user: !random.one_in(4),
            write: !random.one_in(4),
        };
        let p = &mut self.pages[page];
        p.holder = Some((region, va));
        p.rights = rights;
        p.device = p.bits == PAGE_BITS && random.one_in(6);
        self.entries(page, entry_at)
    }

    /// The entries for a page as its rights are now.
    fn entries(&self, page: usize, entry_at: &[u64]) -> Vec<Pending> {
        let p = &self.pages[page];
        self.entries_with(page, entry_at, p.rights)
    }

    fn entries_with(&self, page: usize, entry_at: &[u64], rights: Rights) -> Vec<Pending> {
        let p = &self.pages[page];
        let global = p.holder.is_some_and(|(r, _)| self.regions[r].global);
        let value = |pa| entry(pa, p.bits, rights, global, p.device);
        let count = if p.bits == RUN_BITS { 128 } else { 1 };
        let all = entry_at
            .iter()
            .flat_map(|at| (0..count).map(move |n| (at + n * 8, n * PAGE)));
        all.map(|(at, n)| Pending::Table(at, value(p.pa + n)))
            .collect()
    }

    fn cleared(&self, slot: usize) -> Vec<Pending> {
        let s = &self.slots[slot];
        let count = if s.bits == RUN_BITS { 128 } else { 1 };
        (0..count)
            .map(|n| Pending::Table(s.entry + n * 8, 0))
            .collect()
    }

    fn change(&mut self, target: Target, after: Vec<After>, mut stores: Vec<Pending>) -> Plan {
        let change = self.changes.len();
        self.changes.push(Change {
            target,
            after,
            seen: false,
            done: false,
        });
        stores.push(Pending::Release(Release::Change(change)));
        Plan {
            stores,
            change: Some(change),
        }
    }

    /// Something that the ARM system does to its tables, if what the dice say can be done now.
    pub(crate) fn plan(&mut self, random: &mut Random) -> Option<Plan> {
        let slot = self.a_slot(random);
        let region = self.slots[slot].region;
        if random.one_in(25) {
            return self.end_space(random);
        }
        if self.libraries == Some(region) && self.regions[region].state == State::Pages {
            let slots = self.slots_of(region);
            return match slots.iter().find(|n| self.slots[**n].page.is_none()) {
                Some(empty) => self.plan_slot(random, *empty, false),
                None if random.one_in(2) => self.plan_region(random, region),
                None => None,
            };
        }
        if random.one_in(4) {
            return self.plan_region(random, region);
        }
        let less = random.one_in(2);
        self.plan_slot(random, slot, less)
    }

    /// What a kernel does about a fault: it maps the page, or gives the right that was missing.
    pub(crate) fn plan_for(&mut self, random: &mut Random, space: usize, va: u64) -> Option<Plan> {
        let here = |s: &Slot| {
            self.regions[s.region].spaces.contains(&space) && s.va == va >> s.bits << s.bits
        };
        let slot = self.slots.iter().position(here)?;
        let region = self.slots[slot].region;
        if self.regions[region].state == State::Nothing {
            return self.plan_region(random, region);
        }
        self.plan_slot(random, slot, false)
    }

    /// Changes one page: takes it or a right of it away, with `less`, or else gives one.
    fn plan_slot(&mut self, random: &mut Random, slot: usize, less: bool) -> Option<Plan> {
        let region = self.slots[slot].region;
        let r = &self.regions[region];
        if r.busy || r.state != State::Pages || self.slots[slot].busy {
            return None;
        }
        self.slots[slot].busy = true;
        let (va, bits, at) = {
            let s = &self.slots[slot];
            (s.va, s.bits, [s.entry])
        };
        let target = Target::Mapping { region, va, bits };
        let Some(page) = self.slots[slot].page else {
            let Some(page) = self.free_page(random, bits) else {
                self.slots[slot].busy = false;
                return None;
            };
            let mut stores = self.give(random, page, region, va, &at);
            self.slots[slot].page = Some(page);
            stores.push(Pending::Release(Release::Slot(slot)));
            return Some(Plan {
                stores,
                change: None,
            });
        };
        if less && random.one_in(2) {
            let after = vec![After::Free(page), After::SlotEmpty(slot)];
            let stores = self.cleared(slot);
            return Some(self.change(target, after, stores));
        }
        let old = self.pages[page].rights;
        if less || old.flag && old.user && old.write && random.one_in(4) {
            let mut new = old;
            match random.below(3) {
                0 => new.flag = false,
                1 => new.user = false,
                _ => new.write = false,
            }
            let stores = self.entries_with(page, &at, new);
            let after = vec![After::Rights(page, new), After::SlotReady(slot)];
            return Some(self.change(target, after, stores));
        }
        // More rights need no `TLBI`: whoever still has the old entry faults and looks again.
        self.pages[page].rights = Rights {
            flag: true,
            user: old.user || random.one_in(2),
            write: old.write || random.one_in(2),
        };
        let mut stores = self.entries(page, &at);
        stores.push(Pending::Release(Release::Slot(slot)));
        Some(Plan {
            stores,
            change: None,
        })
    }

    fn all_links(&self, region: usize, value: u64) -> Vec<Pending> {
        let links = self.regions[region].links.iter();
        links.map(|at| Pending::Table(*at, value)).collect()
    }

    /// The region's own tables, empty.
    fn clean_tables(&self, region: usize) -> Vec<Pending> {
        let slots = self.slots_of(region);
        let mut stores: Vec<Pending> = slots.iter().flat_map(|n| self.cleared(*n)).collect();
        let middle = self.regions[region].middle;
        stores.extend(middle.map(|(at, value)| Pending::Table(at, value)));
        stores
    }

    fn plan_region(&mut self, random: &mut Random, region: usize) -> Option<Plan> {
        if !self.idle(region) {
            return None;
        }
        let (va, blocks) = (self.regions[region].va, self.regions[region].blocks);
        let target = Target::Mapping {
            region,
            va,
            bits: BLOCK_BITS,
        };
        let links = self.regions[region].links.clone();
        let ready = Pending::Release(Release::Region(region));
        let gone = |g: &Guest| -> Vec<After> {
            let slots = g.slots_of(region);
            slots
                .iter()
                .flat_map(|n| {
                    let page = g.slots[*n].page.map(After::Free);
                    page.into_iter().chain([After::SlotEmpty(*n)])
                })
                .collect()
        };
        let plan = match self.regions[region].state {
            State::Nothing => {
                let block = if blocks && random.one_in(2) {
                    self.free_page(random, BLOCK_BITS)
                } else {
                    None
                };
                let mut stores;
                if let Some(page) = block {
                    stores = self.give(random, page, region, va, &links);
                    self.regions[region].state = State::Block(page);
                } else {
                    stores = self.clean_tables(region);
                    stores.extend(self.all_links(region, self.regions[region].link));
                    self.regions[region].state = State::Pages;
                }
                stores.push(ready);
                Plan {
                    stores,
                    change: None,
                }
            }
            State::Pages => {
                let mut after = gone(self);
                let block = if blocks && random.one_in(3) {
                    self.free_page(random, BLOCK_BITS)
                } else {
                    None
                };
                let stores = if let Some(page) = block {
                    // A block in place of the table at once, which some CPUs allow.
                    let stores = self.give(random, page, region, va, &links);
                    self.regions[region].state = State::Block(page);
                    after.push(After::RegionReady(region));
                    stores
                } else {
                    self.regions[region].state = State::Nothing;
                    after.push(After::Reuse(region));
                    self.all_links(region, 0)
                };
                self.change(target, after, stores)
            }
            State::Block(page) => {
                let mut stores = Vec::new();
                let mut after = vec![After::Free(page)];
                if random.one_in(2) {
                    self.regions[region].state = State::Nothing;
                    after.push(After::Reuse(region));
                    stores.extend(self.all_links(region, 0));
                } else {
                    // Pages in place of the block at once.
                    stores.extend(self.clean_tables(region));
                    for slot in self.slots_of(region) {
                        let (at, bits, entry) = {
                            let s = &self.slots[slot];
                            (s.va, s.bits, s.entry)
                        };
                        if let Some(page) = self.free_page(random, bits)
                            && !random.one_in(3)
                        {
                            stores.extend(self.give(random, page, region, at, &[entry]));
                            self.slots[slot].page = Some(page);
                        }
                    }
                    stores.extend(self.all_links(region, self.regions[region].link));
                    self.regions[region].state = State::Pages;
                    after.push(After::RegionReady(region));
                }
                self.change(target, after, stores)
            }
        };
        self.regions[region].busy = true;
        Some(plan)
    }

    /// Everything that is one address space's alone goes, by its number.
    fn end_space(&mut self, random: &mut Random) -> Option<Plan> {
        let asid = random.pick(&self.spaces).key.asid;
        let own = |r: &Region| !r.global && r.asids == [asid];
        let regions: Vec<usize> = (0..self.regions.len())
            .filter(|n| own(&self.regions[*n]))
            .collect();
        if !regions.iter().all(|n| self.idle(*n)) {
            return None;
        }
        let (mut stores, mut after) = (Vec::new(), Vec::new());
        for region in regions {
            self.regions[region].busy = true;
            if let State::Block(page) = self.regions[region].state {
                stores.extend(self.all_links(region, 0));
                after.push(After::Free(page));
                after.push(After::Reuse(region));
                self.regions[region].state = State::Nothing;
                continue;
            }
            for slot in self.slots_of(region) {
                if let Some(page) = self.slots[slot].page {
                    stores.extend(self.cleared(slot));
                    after.push(After::Free(page));
                    after.push(After::SlotEmpty(slot));
                }
            }
            after.push(After::RegionReady(region));
        }
        Some(self.change(Target::Space(asid), after, stores))
    }

    /// A change that others can see and nobody has finished.
    pub(crate) fn unfinished_change(&self, random: &mut Random) -> Option<usize> {
        let open = |n: &usize| self.changes[*n].seen && !self.changes[*n].done;
        let all: Vec<usize> = (0..self.changes.len()).filter(open).collect();
        (!all.is_empty()).then(|| random.pick(&all))
    }

    /// The instructions that drop what a change took away: any that the manual lets one use.
    pub(crate) fn invalidations(&self, random: &mut Random, change: usize) -> Vec<Op> {
        let mut ops = self.some_invalidations(random, change);
        if self.leads_no_more(change) {
            ops = ops.iter().flat_map(|op| self.for_each_asid(*op)).collect();
        }
        assert!(self.suffice(change, &ops), "a kernel's fault: {ops:x?}");
        ops
    }

    /// Whether an entry above the last level led to a table before this change, and does no more.
    fn leads_no_more(&self, change: usize) -> bool {
        let change = &self.changes[change];
        matches!(change.target, Target::Mapping { .. }) && !self.one_mapping(change)
    }

    /// The ASIDs of all programs that go by a region's links.
    fn asids_of(&self, region: usize) -> Vec<u16> {
        let r = &self.regions[region];
        let mut asids = r.asids.clone();
        if r.va >> 63 != 0 && r.global {
            asids.extend(self.own.iter().map(|(space, _)| space.key.asid));
        }
        asids.sort_unstable();
        asids.dedup();
        asids
    }

    /// The same `TLBI` for each program that has a way there.
    fn for_each_asid(&self, op: Op) -> Vec<Op> {
        let Op::Range {
            asid: Some(_),
            va,
            len,
        } = op
        else {
            return vec![op];
        };
        let here = |r: &usize| va <= self.regions[*r].va && self.regions[*r].va - va < len;
        let regions = (0..self.regions.len()).filter(here);
        let mut asids: Vec<u16> = regions.flat_map(|r| self.asids_of(r)).collect();
        asids.sort_unstable();
        asids.dedup();
        let one = |asid| Op::Range {
            asid: Some(asid),
            va,
            len,
        };
        asids.into_iter().map(one).collect()
    }

    /// Whether these drop all that a CPU may have of what a change took away, by the manual's rules for a `TLBI` by address and
    /// ASID: an entry of the final level goes if it is global or the ASID's, **one from a level above only if the ASID is the one that
    /// walked there**. Until then a CPU may go on by a table that nothing leads to any more.
    fn suffice(&self, change: usize, ops: &[Op]) -> bool {
        let (region, va, bits) = match self.changes[change].target {
            Target::Space(of) => {
                return ops.iter().any(|op| match *op {
                    Op::All => true,
                    Op::Space(asid) => asid == of,
                    Op::Range { .. } => false,
                });
            }
            Target::Mapping { region, va, bits } => (region, va, bits),
        };
        let global = self.regions[region].global;
        let is_table = self.leads_no_more(change);
        // One page of a block stands for it, but neither one for a run, each of whose entries a CPU may have for itself, nor one
        // for a table.
        let covers = |from: u64, len: u64| {
            let end = from.saturating_add(len - 1);
            if is_table || bits == RUN_BITS {
                from <= va && va + ((1 << bits) - 1) <= end
            } else {
                from < va + (1 << bits) && va <= end
            }
        };
        let drops = |op: &Op, of: u16, above: bool| match *op {
            Op::All => true,
            Op::Space(asid) => asid == of && (above || !global),
            Op::Range { asid, va, len } => {
                covers(va, len) && asid.is_none_or(|asid| asid == of || global && !above)
            }
        };
        self.asids_of(region).into_iter().all(|of| {
            let goes = |above| ops.iter().any(|op| drops(op, of, above));
            goes(false) && (!is_table || goes(true))
        })
    }

    fn some_invalidations(&self, random: &mut Random, change: usize) -> Vec<Op> {
        let (region, va, bits) = match self.changes[change].target {
            Target::Space(asid) => return vec![Op::Space(asid)],
            Target::Mapping { region, va, bits } => (region, va, bits),
        };
        let r = &self.regions[region];
        let all_asids = [1, 2, 3];
        let asid = if random.one_in(3) {
            None
        } else if r.global {
            Some(random.pick(&all_asids))
        } else {
            Some(r.asids[0])
        };
        let whole = Op::Range {
            asid,
            va,
            len: 1 << bits,
        };
        match random.below(12) {
            0 => vec![Op::All],
            1 | 2 if !r.global => r.asids.iter().map(|asid| Op::Space(*asid)).collect(),
            3 => {
                // Far too much, over the ends of the half.
                let start = if va >> 63 == 0 { 0 } else { 0xff80 << 48 };
                let start = random.pick(&[start, va]);
                let len = random.pick(&[1 << 56, u64::MAX]);
                vec![Op::Range {
                    asid,
                    va: start,
                    len,
                }]
            }
            // A page of a block stands for all of it. Of a run of 128 each has to be named: a CPU may have them one by one.
            4..=8 if bits == BLOCK_BITS && self.one_mapping(&self.changes[change]) => {
                let page = random.next() & ((1 << bits) - 1) & !(PAGE - 1);
                vec![Op::Range {
                    asid,
                    va: va + page,
                    len: PAGE,
                }]
            }
            _ => vec![whole],
        }
    }

    /// Whether all that a change frees is one page, of whatever size.
    fn one_mapping(&self, change: &Change) -> bool {
        !change
            .after
            .iter()
            .any(|a| matches!(a, After::SlotEmpty(_)))
            || matches!(change.target, Target::Mapping { bits, .. } if bits != BLOCK_BITS)
    }

    /// Any `TLBI` at all: one is always allowed.
    pub(crate) fn any_invalidation(&self, random: &mut Random) -> Op {
        let asid = random.pick(&self.spaces).key.asid;
        match random.below(8) {
            0 => Op::All,
            1 => Op::Space(asid),
            _ => Op::Range {
                asid: (!random.one_in(3)).then_some(asid),
                va: self.any_place(random) & !(PAGE - 1),
                len: PAGE << random.below(4),
            },
        }
    }

    /// The `dsb` after a change's `TLBI` has returned on some CPU. What it stores next, where it is
    /// the first.
    pub(crate) fn finished(&mut self, random: &mut Random, change: usize) -> Vec<Pending> {
        if std::mem::replace(&mut self.changes[change].done, true) {
            return Vec::new();
        }
        self.counts.changes += 1;
        let mut stores = Vec::new();
        for after in self.changes[change].after.clone() {
            match after {
                After::Free(page) => self.pages[page].holder = None,
                After::Rights(page, rights) => self.pages[page].rights = rights,
                After::SlotEmpty(slot) => {
                    self.slots[slot].page = None;
                    self.slots[slot].busy = false;
                }
                After::SlotReady(slot) => self.slots[slot].busy = false,
                After::RegionReady(region) => self.regions[region].busy = false,
                After::Reuse(region) => {
                    stores.extend(self.rubbish(random, region));
                    stores.push(Pending::Release(Release::Region(region)));
                }
            }
        }
        stores
    }

    /// The tables of a region that nothing leads to hold anything at all from now on.
    fn rubbish(&mut self, random: &mut Random, region: usize) -> Vec<Pending> {
        self.counts.reused_tables += 1;
        let mut at: Vec<u64> = self
            .slots_of(region)
            .iter()
            .map(|n| self.slots[*n].entry)
            .collect();
        at.extend(self.regions[region].middle.map(|(at, _)| at));
        at.iter()
            .map(|at| {
                let page = random.pick(&[0x1_0000_0000u64, 0x1_0000_4000, 0x3_0000_0000]);
                let value = match random.below(6) {
                    0 => random.next(),
                    // A table or page beyond physical memory, and one where there is no memory.
                    1 => 1 << PA_BITS | 0x403,
                    2 => 0x5_0000_0403,
                    // A page of someone else: without the access flag, a device, or simply so.
                    3 => page | 0x043,
                    4 => page | 0x447,
                    _ => page | 0x443,
                };
                Pending::Table(*at, value)
            })
            .collect()
    }
}

impl World {
    pub(crate) fn used(&mut self, cpu: usize, what: &Use) {
        self.note(|| format!("cpu {cpu}: {what:x?}"));
        let counts = &mut self.guest.counts;
        if what.by_hand {
            counts.by_hand += 1;
        }
        if what.write {
            counts.stores += 1;
        } else {
            counts.loads += 1;
        }
        if let Err(why) = self.guest.check(what) {
            self.fail(&format!("{why}: {what:x?}"));
        }
    }

    /// `cpu` asks `fill` about an access.
    pub(crate) fn ask(&mut self, cpu: usize, question: Question) {
        self.guest.questions[cpu] = Some(question);
        self.answers();
    }

    /// What an ARM CPU would say in this moment is a right answer to a question that is open.
    pub(crate) fn answers(&mut self) {
        for (question, cpu) in self.guest.questions.iter_mut().zip(&self.cpus) {
            if let Some(q) = question {
                let seen = Seen(&self.tables, &cpu.buffer);
                let now = walk(&seen, &q.regime, q.va, q.user)
                    .and_then(|leaf| leaf.check(q.access, q.user, q.pan).map(|()| leaf));
                if !q.answers.contains(&now) {
                    q.answers.push(now);
                }
            }
        }
    }

    /// `fill` has answered.
    pub(crate) fn answered(&mut self, cpu: usize, answer: Option<&Result<Leaf, Fault>>) {
        let Some(q) = self.guest.questions[cpu].take() else {
            return;
        };
        if let Some(answer) = answer
            && !q.answers.contains(answer)
        {
            self.fail(&format!(
                "at no time was {answer:x?} right for {:#x}, but {:x?}",
                q.va, q.answers
            ));
        }
    }
}
