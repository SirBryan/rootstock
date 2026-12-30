//! Where the units of a page can be entered. Whoever comes to the page reads that without a lock, which is a hot path.
//!
//! What is there stays: entries that come later stand behind the sorted ones, as long as there is room for some. Else the page
//! gets a new list, and the last one stays until every vCPU has been quiet. Only the way in may be another meanwhile, one word of
//! an entry.

use alloc::alloc::{alloc, dealloc, handle_alloc_error};
#[cfg(test)]
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::ops::Deref;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU32, Ordering};

use crate::orders::step;
use image::rounded;

/// Where a live unit can be entered.
pub(crate) struct Start {
    word: u16,
    /// This is its unit's first, which has others beside those that are [listed](mod@crate::listed).
    pub(crate) has_more: bool,
    pub(crate) slot: u32,
    /// Offset of its code in the area, or with [`Start::GATE`] that of the gate in front of it.
    way: AtomicU32,
}

impl Start {
    /// No area is so long.
    const GATE: u32 = 1 << 31;

    pub(crate) fn new(word: u32, slot: u32, code: u32) -> Start {
        Start {
            word: word as u16,
            has_more: false,
            slot,
            way: AtomicU32::new(code),
        }
    }

    pub(crate) fn word(&self) -> u32 {
        self.word.into()
    }

    /// Where the code is, or the gate that is in front of it, if anybody has come from elsewhere yet.
    pub(crate) fn way(&self) -> Result<u32, Gate> {
        step();
        // The gate was written before.
        let way = self.way.load(Ordering::Acquire);
        if way & Start::GATE == 0 {
            Ok(way)
        } else {
            Err(Gate(way & !Start::GATE))
        }
    }

    pub(crate) fn set_way(&self, way: Result<u32, Gate>) {
        step();
        let way = way.unwrap_or_else(|Gate(at)| at | Start::GATE);
        self.way.store(way, Ordering::Release);
    }
}

/// Where a gate is in the area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gate(pub(crate) u32);

impl Clone for Start {
    fn clone(&self) -> Start {
        Start {
            way: AtomicU32::new(self.way.load(Ordering::Relaxed)),
            ..*self
        }
    }
}

/// What a list begins with. Its entries follow.
#[repr(C)]
pub(crate) struct Head {
    /// So many are sorted by word.
    sorted: u32,
    /// So many are there.
    count: AtomicU32,
    /// So many there is room for.
    most: u32,
    entries: [Start; 0],
}

#[cfg(test)]
extern crate std;
#[cfg(test)]
std::thread_local!(
    /// There is no memory for a list.
    pub(crate) static REFUSED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) }
);

/// The entries of a page. Of several for one word the first is the one that is found.
pub(crate) struct Starts(NonNull<Head>);

/// None.
static EMPTY: Head = Head {
    sorted: 0,
    count: AtomicU32::new(0),
    most: 0,
    entries: [],
};

/// As [`Starts`], for whoever only looks.
#[derive(Clone, Copy)]
pub(crate) struct Entries<'a> {
    sorted: &'a [Start],
    /// These came later.
    others: &'a [Start],
}

impl<'a> Entries<'a> {
    pub(crate) const NONE: Entries<'static> = Entries {
        sorted: &[],
        others: &[],
    };

    pub(crate) fn all(self) -> impl Iterator<Item = &'a Start> {
        self.sorted.iter().chain(self.others)
    }

    /// Those for a word.
    pub(crate) fn of(self, word: u32) -> impl Iterator<Item = &'a Start> {
        let first = self.sorted.partition_point(|start| start.word() < word);
        let sorted = self.sorted[first..].iter();
        let others = self.others.iter().filter(move |start| start.word() == word);
        sorted
            .take_while(move |start| start.word() == word)
            .chain(others)
    }

    /// The last ones before a word, the last one first.
    pub(crate) fn before(self, word: u32) -> [Option<&'a Start>; 4] {
        let mut last = [None; 4];
        let first = self.sorted.partition_point(|start| start.word() < word);
        let sorted = self.sorted[..first].iter().rev().take(last.len());
        let others = self.others.iter().filter(|start| start.word() < word);
        for start in sorted.chain(others) {
            let is_later = |other: &Option<&Start>| other.is_none_or(|it| it.word() < start.word());
            if let Some(at) = last.iter().position(is_later) {
                last[at..].rotate_right(1);
                last[at] = Some(start);
            }
        }
        last
    }
}

// SAFETY: it is the only one that frees the memory, and has no tie to a thread.
unsafe impl Send for Starts {}
// SAFETY: only the ways are written while it is shared, which are atomic.
unsafe impl Sync for Starts {}

impl Starts {
    /// None, which takes no memory.
    pub(crate) const NONE: Starts = Starts(NonNull::from_ref(&EMPTY));

    fn layout(most: u32) -> Layout {
        let len = size_of::<Head>() + most as usize * size_of::<Start>();
        let layout = Layout::from_size_align(len, align_of::<Head>());
        layout.unwrap_or_else(|_| handle_alloc_error(Layout::new::<Head>()))
    }

    /// These, and room for some more.
    pub(crate) fn new(mut starts: Vec<Start>) -> Starts {
        starts.sort_by_key(|start| start.word());
        let count = starts.len() as u32;
        if count == 0 {
            return Starts::NONE;
        }
        let most = Starts::with_more(count, starts.iter());
        let Some(list) = Starts::of(starts.into_iter(), [count; 2], most) else {
            handle_alloc_error(Starts::layout(most));
        };
        list
    }

    /// How many there is to be room for if so many of these are sorted.
    fn with_more<'a>(sorted: u32, mut starts: impl Iterator<Item = &'a Start>) -> u32 {
        /// So many are looked through at most by whoever finds nothing among the sorted ones.
        const OTHERS: u32 = 16;
        // Those that such a unit has beside come one by one. Most pages have none, and room for nobody would be most of their list.
        let one_by_one = if starts.any(|start| start.has_more) {
            3
        } else {
            0
        };
        // A new list for each eighth that comes, so all of them together cost a few copies of the last.
        sorted + (sorted / 8 + one_by_one).min(OTHERS)
    }

    /// As many as there are, the first of which are sorted, with room for `most`. `None`: there is no memory.
    fn of(
        starts: impl Iterator<Item = Start>,
        [sorted, count]: [u32; 2],
        most: u32,
    ) -> Option<Starts> {
        #[cfg(test)]
        if REFUSED.get() {
            return None;
        }
        // SAFETY: it is some bytes long.
        let memory = unsafe { alloc(Starts::layout(most)) }.cast::<Head>();
        let head = NonNull::new(memory)?;
        let new = Head {
            sorted,
            count: AtomicU32::new(count),
            most,
            entries: [],
        };
        // SAFETY: the memory is new, and as `layout` says.
        unsafe { head.write(new) };
        let list = Starts(head);
        for (n, start) in (0..count).zip(starts) {
            // SAFETY: there is room for as many, and nobody else has the list yet.
            unsafe { list.put(n, start) };
        }
        Some(list)
    }

    /// Two lists: the entries of all units but those in some slots, which are in order, and theirs. `None` if there is no memory for them. A
    /// page can have thousands of entries while the heap is full.
    pub(crate) fn without(&self, slots: &[u32]) -> Option<(Starts, Vec<Start>)> {
        let goes = |start: &&Start| slots.binary_search(&start.slot).is_ok();
        let Entries { sorted, others } = self.entries();
        let stay = [sorted, others].map(|of| of.iter().filter(|start| !goes(start)).count() as u32);
        let count = stay[0] + stay[1];
        let mut some = Vec::new();
        some.try_reserve_exact(self.len() - count as usize).ok()?;
        some.extend(self.iter().filter(goes).cloned());
        if count == 0 {
            return Some((Starts::NONE, some));
        }
        let left = || self.iter().filter(|start| !goes(start));
        let most = Starts::with_more(stay[0], left()).max(count);
        Some((Starts::of(left().cloned(), [stay[0], count], most)?, some))
    }

    /// The list without the entries that their units [have as well](Start::has_more). `None` if it has none, or if there is no memory: it may stay
    /// as it is.
    pub(crate) fn short(&self) -> Option<Starts> {
        let mut units: Vec<u32> = Vec::new();
        for start in self.iter().filter(|start| start.has_more) {
            units.try_reserve(1).ok()?;
            units.push(start.slot);
        }
        units.sort_unstable();
        let stays = |start: &&Start| start.has_more || units.binary_search(&start.slot).is_err();
        let Entries { sorted, others } = self.entries();
        let [sorted, others] = [sorted, others].map(|of| of.iter().filter(stays).count() as u32);
        let count = sorted + others;
        if count as usize == self.len() {
            return None;
        }
        let its = || self.iter().filter(stays);
        let most = Starts::with_more(sorted, its()).max(count);
        Starts::of(its().cloned(), [sorted, count], most)
    }

    /// Writes an entry.
    ///
    /// # Safety
    ///
    /// There is room for it, and nobody reads that place yet.
    unsafe fn put(&self, n: u32, start: Start) {
        // SAFETY: the entries follow the head, in the same memory.
        let first = unsafe { &raw mut (*self.0.as_ptr()).entries }.cast::<Start>();
        // SAFETY: the caller's word.
        let to = unsafe { first.add(n as usize) };
        // SAFETY: the same, and it is aligned as the head is.
        unsafe { to.write(start) };
    }

    /// Others come behind those that are there for the same word. The list from before if there is a new one: whoever has shared it
    /// shares this one, and keeps that until nobody reads it.
    pub(crate) fn add(&mut self, others: Vec<Start>) -> Option<Starts> {
        let count = self.len() as u32;
        // SAFETY: the head is there as long as the list, and this is written only in `new`.
        let most = unsafe { (*self.0.as_ptr()).most };
        if most - count < others.len() as u32 {
            let all = if self.is_empty() {
                others
            } else {
                self.iter().cloned().chain(others).collect()
            };
            return Some(core::mem::replace(self, Starts::new(all)));
        }
        let mut end = count;
        for start in others {
            // SAFETY: there is room, and whoever reads the list goes by `count`.
            unsafe { self.put(end, start) };
            end += 1;
        }
        step();
        // SAFETY: the head is there as long as the list, and an atomic may be shared.
        unsafe { &(*self.0.as_ptr()).count }.store(end, Ordering::Release);
        None
    }

    /// For [`Starts::read`].
    pub(crate) fn share(&self) -> *mut Head {
        self.0.as_ptr()
    }

    /// Those that somebody has shared.
    ///
    /// # Safety
    ///
    /// It is from [`Starts::share`], and they are not freed while these are used.
    pub(crate) unsafe fn read<'a>(shared: NonNull<Head>) -> Entries<'a> {
        step();
        // SAFETY: the caller's word, and an atomic may be shared.
        let count = unsafe { &(*shared.as_ptr()).count }.load(Ordering::Acquire);
        // SAFETY: the caller's word. It is written only before the list is shared.
        let sorted = unsafe { (*shared.as_ptr()).sorted };
        // SAFETY: the entries follow the head, in the same memory.
        let first = unsafe { &raw const (*shared.as_ptr()).entries };
        // SAFETY: there are as many, which were written before `count`, and since then only their atomic parts are.
        let all = unsafe { core::slice::from_raw_parts(first.cast(), count as usize) };
        let (sorted, others) = all.split_at(sorted as usize);
        Entries { sorted, others }
    }

    /// For whoever has it, as [`Starts::read`].
    pub(crate) fn entries(&self) -> Entries<'_> {
        // SAFETY: it is this one's memory, or `EMPTY`.
        unsafe { Starts::read(self.0) }
    }

    /// The bytes that it takes.
    pub(crate) fn bytes(&self) -> usize {
        // SAFETY: the head is there as long as the list, and this is written only in `new`.
        match unsafe { (*self.0.as_ptr()).most } {
            0 => 0,
            most => rounded(Starts::layout(most).size()),
        }
    }
}

impl Default for Starts {
    fn default() -> Starts {
        Starts::NONE
    }
}

impl Deref for Starts {
    type Target = [Start];
    fn deref(&self) -> &[Start] {
        let Entries { sorted, others } = self.entries();
        // SAFETY: the two are one list, whose first entries are `sorted`.
        unsafe { core::slice::from_raw_parts(sorted.as_ptr(), sorted.len() + others.len()) }
    }
}

impl Drop for Starts {
    fn drop(&mut self) {
        if !ptr::eq(self.0.as_ptr(), &raw const EMPTY) {
            // SAFETY: the head is there until the next line.
            let most = unsafe { (*self.0.as_ptr()).most };
            // SAFETY: `new` got it with this layout, and a `Start` has nothing to drop.
            unsafe { dealloc(self.0.as_ptr().cast(), Starts::layout(most)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(starts: &Starts, word: u32) -> Vec<u32> {
        let of_word = starts.entries().of(word);
        of_word.map(|start| start.slot).collect()
    }

    #[test]
    fn a_page_is_entered_at_the_first_unit_that_came_for_a_word() {
        let mut starts = Starts::NONE;
        assert!(starts.is_empty() && slots(&starts, 0).is_empty() && starts.bytes() == 0);
        let before = starts.add([Start::new(7, 1, 64), Start::new(3, 1, 32)].into());
        assert!(before.is_some_and(|before| before.is_empty()));
        let one = starts.add([Start::new(3, 2, 128), Start::new(9, 2, 160)].into());
        let one = one.unwrap();
        assert_eq!(
            [3, 7, 9, 8].map(|word| slots(&one, word)),
            [vec![1], vec![1], vec![], vec![]]
        );
        assert_eq!(
            [3, 7, 9].map(|word| slots(&starts, word)),
            [vec![1, 2], vec![1], vec![2]]
        );
        starts[0].set_way(Err(Gate(96)));
        assert_eq!(starts[0].way(), Err(Gate(96)));
        assert_eq!(starts.to_vec()[0].way(), Err(Gate(96)));
        assert_eq!(one[0].way(), Ok(32), "a list is its own");
    }

    #[test]
    fn only_a_page_whose_units_have_more_has_room_for_others() {
        let room = |has_more: bool| {
            let mut start = Start::new(7, 1, 64);
            start.has_more = has_more;
            Starts::new([start].into()).bytes()
        };
        assert_eq!(room(false), rounded(size_of::<Head>() + size_of::<Start>()));
        assert!(room(true) > room(false));
    }

    #[test]
    fn what_comes_one_by_one_is_found_in_a_few_lists() {
        const MOST: u32 = 1000;
        let (mut starts, mut lists) = (Starts::NONE, 0);
        for n in 0..MOST {
            // Each word twice, in no order.
            let word = n * 7 % (MOST / 2);
            let shared = starts.share();
            let before = starts.add(vec![Start::new(word, n, n * 64)]);
            assert_eq!(before.is_none(), shared == starts.share());
            lists += u32::from(before.is_some());
            assert_eq!(slots(&starts, word).last(), Some(&n));
            assert_eq!(starts.len() as u32, n + 1);
        }
        assert!(lists < 100, "{lists}");
        for word in 0..MOST / 2 {
            let its = slots(&starts, word);
            assert!(its.len() == 2 && its[0] < its[1], "{word}: {its:?}");
            let before = starts.entries().before(word);
            let words = before.map(|start| start.map(|start| start.word()));
            assert_eq!(words, [1, 1, 2, 2].map(|back| word.checked_sub(back)));
        }
    }
}
