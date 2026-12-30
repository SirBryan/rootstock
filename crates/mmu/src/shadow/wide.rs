//! The tables of a wide machine, whose halves have 48 bits of address each (docs/interfaces.md, section 8).
//!
//! Each half has a top table with all of its 512 parts of 512 GiB, in ARM's order: a set's root for the low half, and `high_root`. The
//! CPU has one top table for both, and each of its parts belongs to one: the monitor, the kernel once it has had a page there or in
//! the one before, or else the programs. What another has there is done by hand. So a set has a third one, its **top**, which has the entries of whoever
//! a part belongs to, and which the CPU uses.
//!
//! The two parts of [`PROGRAMS`] are different: the kernel gets one only for a page of its own there, and [`Shadow::is_on_programs`] says so. In the
//! other of the two layouts that page lies elsewhere.

use alloc::boxed::Box;

use el1::wide::{HIGH, Layout, PART, PROGRAMS};

use super::{Hardware, LINE, PRESENT, SETS, Shadow, WORDS, is_high, ones};

#[derive(Debug)]
pub(super) struct Wide {
    layout: Layout,
    /// Of each part of x86's: whether it is the kernel's.
    kernels: [bool; WORDS],
    /// How often that has changed.
    changes: u64,
    /// The kernel's page that took one of [`PROGRAMS`] from them.
    on_programs: Option<u64>,
    /// The frame of each set's top.
    tops: [usize; SETS],
}

/// The ARM address where a part begins, of the low half or of the high one.
const fn start(high: bool, index: usize) -> u64 {
    let start = (index as u64) << PART;
    if high { HIGH | start } else { start }
}

impl Wide {
    fn new(layout: Layout) -> Wide {
        Wide {
            layout,
            kernels: [false; WORDS],
            changes: 0,
            on_programs: None,
            tops: [0; SETS],
        }
    }

    /// The part of x86's that has this ARM address, if there is one.
    fn part(&self, va: u64) -> Option<usize> {
        self.layout
            .to_x86(va)
            .map(|at| (at >> PART) as usize % WORDS)
    }

    /// Which part of the high half is in this one of x86's, if one is.
    fn high_part(&self, part: usize) -> Option<usize> {
        (0..WORDS).find(|&index| self.part(start(true, index)) == Some(part))
    }

    /// The kernel has a page at `va`, in this part of x86's. The parts that it takes with that: this one, and the one behind it, so that one test does
    /// for all of a page from an address on.
    fn take(&mut self, reserved: Option<(usize, u64)>, va: u64, part: usize) -> [Option<usize>; 2] {
        if self.kernels[part] {
            return [None; 2];
        }
        let programs = PROGRAMS.map(|va| self.part(va));
        if programs.contains(&Some(part)) {
            self.on_programs = Some(va);
        }
        let next = (part + 1) % WORDS;
        // Behind the kernel's last part is none, wherever the CPU has it.
        let is_free = va >> PART != u64::MAX >> PART
            && !programs.contains(&Some(next))
            && reserved.is_none_or(|(index, _)| index != next);
        let taken = [Some(part), is_free.then_some(next)];
        for part in taken.into_iter().flatten() {
            self.kernels[part] = true;
        }
        self.changes += 1;
        taken
    }

    /// Whether an access to `va`, with EL0's rights or not, can be the CPU's once it is mapped: the constant that is added leads there,
    /// and the part is not another's. One that is nobody's yet goes to the kernel if it asks.
    pub(super) fn has(&self, reserved: Option<(usize, u64)>, va: u64, user: bool) -> bool {
        let Some(part) = self.part(va).filter(|_| user != is_high(va)) else {
            return false;
        };
        !reserved.is_some_and(|(index, _)| index == part) && (is_high(va) || !self.kernels[part])
    }
}

impl Shadow {
    /// Has the tables be those of a wide machine, before any address space is entered.
    pub fn widen<H: Hardware>(&mut self, h: &H, layout: Layout) {
        assert!(self.sets.iter().all(|set| set.key.is_none()), "in use");
        self.halves.bits = 48;
        self.wide = Some(Box::new(Wide::new(layout)));
        // It is in each top.
        self.clear(h, self.high_root, !0);
    }

    /// How often it has changed what [`Shadow::parts_of`] gives, from 1 on, or 0 if the machine isn't wide.
    pub fn parts_changed(&self) -> u64 {
        self.wide.as_ref().map_or(0, |wide| wide.changes + 1)
    }

    /// A page of the kernel's that has taken from programs what each of them needs, if there is one. All that they have there is done by hand.
    pub fn is_on_programs(&self) -> Option<u64> {
        self.wide.as_ref().and_then(|wide| wide.on_programs)
    }

    /// For the part of so many of each half: whether units may do accesses with the rights of EL0 there, and whether they may do EL1's to
    /// the high half with the pages of programs open. Both from any address of the part to 4 KiB on.
    pub fn parts_of(&self, index: usize) -> [bool; 2] {
        let Some(wide) = &self.wide else {
            return [false; 2];
        };
        let is_reserved = |part| self.reserved.is_some_and(|(index, _)| index == part);
        let is_programs = |index| {
            (wide.part(start(false, index))).is_some_and(|p| !is_reserved(p) && !wide.kernels[p])
        };
        let is_kernels = |index| (wide.part(start(true, index))).is_some_and(|p| wide.kernels[p]);
        [
            // Behind the half's end is no address of x86's.
            is_programs(index) && (index + 1 == WORDS || is_programs(index + 1)),
            is_kernels(index) && index + 1 < WORDS && is_kernels(index + 1),
        ]
    }

    /// Whether the kernel's pages are where x86's address `at` is, and not a program's or the monitor's.
    pub fn is_kernels(&self, at: u64) -> bool {
        let part = (at >> PART) as usize % WORDS;
        self.wide.as_ref().is_some_and(|wide| wide.kernels[part])
    }

    /// The frame of a set's top, in a wide machine.
    pub(super) fn top(&self, set: usize) -> Option<usize> {
        self.wide.as_ref().map(|wide| wide.tops[set])
    }

    pub(super) fn set_top(&mut self, set: usize, frame: usize) {
        if let Some(wide) = &mut self.wide {
            wide.tops[set] = frame;
        }
    }

    /// Takes all out of a set's root, and out of its top. The TLB is the caller's to see to.
    pub(super) fn empty_wide<H: Hardware>(&mut self, h: &H, set: usize) {
        let (Some(wide), root) = (&self.wide, self.sets[set].root) else {
            return;
        };
        for line in ones(h.load(self.filled(root))) {
            for index in line * LINE..(line + 1) * LINE {
                if h.load(self.word(root, index)) & PRESENT == 0 {
                    continue;
                }
                if let Some(part) =
                    (wide.part(start(false, index))).filter(|&part| !wide.kernels[part])
                {
                    h.store(self.word(wide.tops[set], part), 0);
                }
            }
        }
        self.clear(h, root, !0);
    }

    /// Makes a set's top anew from the two roots.
    pub(super) fn renew_top<H: Hardware>(&mut self, h: &H, set: usize) {
        let (Some(wide), root) = (&self.wide, self.sets[set].root) else {
            return;
        };
        let top = wide.tops[set];
        let mut now = [0; WORDS];
        for (high, table) in [(false, root), (true, self.high_root)] {
            for line in ones(h.load(self.filled(table))) {
                for index in line * LINE..(line + 1) * LINE {
                    if let Some(part) =
                        (wide.part(start(high, index))).filter(|&part| wide.kernels[part] == high)
                    {
                        now[part] = h.load(self.word(table, index));
                    }
                }
            }
        }
        if let Some((part, value)) = self.reserved {
            now[part] = value;
        }
        for (part, &entry) in now.iter().enumerate() {
            if h.load(self.word(top, part)) != entry {
                self.put(h, top, part, entry);
            }
        }
    }

    /// A root has a new entry, which leads to `va`: the top in use gets it too.
    pub(super) fn put_top<H: Hardware>(&mut self, h: &H, va: u64, entry: u64) {
        let now = self.now;
        let Some(wide) = &mut self.wide else {
            return;
        };
        let Some(part) = wide.part(va) else {
            return;
        };
        let [new, behind] = if is_high(va) {
            wide.take(self.reserved, va, part)
        } else {
            [None; 2]
        };
        let top = wide.tops[now];
        let mut had = h.load(self.word(top, part)) & PRESENT != 0;
        self.put(h, top, part, entry);
        if let Some(next) = behind {
            let index = self.wide.as_ref().and_then(|wide| wide.high_part(next));
            let entry = index.map_or(0, |index| h.load(self.word(self.high_root, index)));
            had |= h.load(self.word(top, next)) & PRESENT != 0;
            self.put(h, top, next, entry);
        }
        if is_high(va) {
            self.high_time += 1;
            self.sets[now].high = self.high_time;
        }
        if new.is_some() {
            // Programs may have had pages there.
            if had {
                h.forget_space();
            }
            for (n, set) in self.sets.iter_mut().enumerate() {
                set.stale |= n != now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    const GIB: u64 = 1 << 30;
    /// Where the monitor is.
    const RESERVED: Option<(usize, u64)> = Some((44, 3));

    /// Whether programs keep what each of them needs, beside a kernel that has pages at these addresses.
    fn is_good(layout: Layout, kernels: &[u64]) -> bool {
        let mut wide = Wide::new(layout);
        for &va in kernels {
            // What is where the monitor is, or has no place, takes none.
            if let Some(part) = wide.part(va).filter(|&part| part != 44) {
                wide.take(RESERVED, va, part);
            }
        }
        let is_good = PROGRAMS.iter().all(|&va| wide.has(RESERVED, va, true));
        assert_eq!(wide.on_programs.is_none(), is_good);
        is_good
    }

    /// What Linux has with pages of 4 KiB and memory from 1 GiB to `end`, but for its text: its map of all memory, its first mappings, and its
    /// list of pages, 64 bytes for each, as it lay from 5.11 on and as it lies in 6.12.
    fn linux(end: u64) -> Vec<u64> {
        let lists = [0xffff_fc00_0000_0000, 0xffff_fdff_c000_0000];
        let of_lists = lists
            .iter()
            .flat_map(|list| [GIB, end - 4096].map(|at| list + at / 64));
        [HIGH + GIB, HIGH + end - 1, HIGH + (1 << 47)]
            .into_iter()
            .chain(of_lists)
            .collect()
    }

    /// It lies beside the monitor's, where programs have nothing of what each of them needs.
    #[test]
    fn a_page_in_the_kernels_last_part_takes_no_other() {
        let mut wide = Wide::new(Layout::FIRST);
        let va = 0_u64.wrapping_sub(8 << 20);
        let part = wide.part(va).unwrap();
        assert_eq!((part, wide.high_part(part)), (45, Some(WORDS - 1)));
        assert_eq!(wide.take(RESERVED, va, part), [Some(part), None]);
        assert!(
            wide.has(RESERVED, va, false) && !wide.has(RESERVED, 0_u64.wrapping_sub(4096), false)
        );
        assert!(!wide.has(RESERVED, start(true, 299), false));
        assert_eq!(Wide::new(Layout::SECOND).part(va), None);
    }

    #[test]
    fn linux_leaves_programs_their_place_wherever_its_text_lies_in_one_layout_at_least() {
        for end in [
            GIB + (256 << 20),
            63 * GIB,
            64 * GIB,
            65 * GIB,
            128 * GIB,
            192 * GIB,
        ] {
            let bad = |layout| {
                let with = |text: &usize| {
                    let mut all = linux(end);
                    all.push(start(true, *text) + 5 * GIB);
                    !is_good(layout, &all)
                };
                // The first 47 bits are its map of all memory.
                (256..500).filter(with).collect::<Vec<_>>()
            };
            assert_eq!(
                (bad(Layout::FIRST), bad(Layout::SECOND)),
                (Vec::from([339]), Vec::from([340])),
                "memory that ends at {end:#x}"
            );
        }
    }
}
