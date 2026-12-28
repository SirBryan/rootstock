//! Which ways vCPUs take from the conditional branches of a page: an `int3` stands for a while where each begins, in place of the first
//! byte there. The first vCPU to come puts the byte back and goes on. Where one is left at the end nobody was meanwhile.
//!
//! It costs an exception for each place that is come to, once, and nothing while there is none. So whoever has time asks for it page by
//! page, for units that run again and again: [`Cache::stop_at_ways`], then [`Cache::ways`], and [`Cache::go_by`].
//!
//! **What is written** is one byte, the first of an instruction: the `int3`, and what was there. Another vCPU may have either at
//! hand still. One that comes here with an old `int3` finds no more than that the byte is back, and goes on.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use unit::Words;
use unit::notes::is_conditional;

use crate::area::Entries;
use crate::lock::{Lock, Waits};
use crate::placed::Placed;
use crate::ways::target;
use crate::x86::INT3;
use crate::{Cache, Key, level, slots_of};
use image::Notes;

/// A place where one is: the byte that belongs there, and in 3 bytes how far into the unit's code it is.
#[derive(Clone, Copy)]
pub(crate) struct Stop([u8; 4]);

impl Stop {
    const MOST: u32 = 1 << 24;

    fn new(host: u32, byte: u8) -> Stop {
        Stop((host << 8 | u32::from(byte)).to_le_bytes())
    }

    pub(crate) fn host(self) -> u32 {
        u32::from_le_bytes(self.0) >> 8
    }

    fn byte(self) -> u8 {
        self.0[0]
    }
}

/// Those of every unit that has some, by its slot and in their order in it, until its memory is free. Whoever has this lock takes no other.
pub(crate) struct Stops {
    of: Lock<BTreeMap<u32, Box<[Stop]>>>,
    /// How many there are, for whoever only wants to know that.
    count: AtomicUsize,
    /// How often a vCPU has come to one.
    passed: AtomicUsize,
}

impl Stops {
    /// None, for vCPUs that wait for each other so.
    pub(crate) fn new(waits: Waits) -> Stops {
        let mut of = Lock::new(BTreeMap::new());
        of.wait_by(waits);
        Stops {
            of,
            count: AtomicUsize::new(0),
            passed: AtomicUsize::new(0),
        }
    }

    fn are_none(&self) -> bool {
        self.count.load(Ordering::Relaxed) == 0
    }

    /// The places in a unit, or `None` if it has none now.
    pub(crate) fn of(&self, slot: u32) -> Option<Box<[Stop]>> {
        if self.are_none() {
            return None;
        }
        self.of.lock().get(&slot).cloned()
    }

    /// Ends the stop at a place in a unit, which is at `at` in the code. False: there is another `int3`.
    ///
    /// All of it is under this lock. An `int3` is written only once its unit's list is here, and the list goes only when all are gone:
    /// so without a stop there is none of ours now, and nobody puts one there before the byte is read.
    fn pass(&self, slot: u32, inside: u32, code: &Entries, at: u32) -> bool {
        let of = self.of.lock();
        let stop = of.get(&slot).and_then(|its| {
            let n = its.binary_search_by_key(&inside, |stop| stop.host());
            its.get(n.ok()?)
        });
        let Some(stop) = stop else {
            return code.byte(at) != INT3;
        };
        code.store_byte(at, stop.byte());
        self.passed.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// The byte that belongs at a place in a unit, which is at `at` in the code. As there, a stop's `int3` is only where the list says so.
    #[cfg(feature = "checks")]
    pub(crate) fn behind(&self, slot: u32, inside: u32, code: &Entries, at: u32) -> u8 {
        let of = self.of.lock();
        let stop = of.get(&slot).and_then(|its| {
            let n = its.binary_search_by_key(&inside, |stop| stop.host());
            its.get(n.ok()?)
        });
        stop.map_or_else(|| code.byte(at), |stop| stop.byte())
    }

    fn add(&self, slot: u32, stops: Vec<Stop>) {
        self.count.fetch_add(stops.len(), Ordering::Relaxed);
        self.of.lock().insert(slot, stops.into_boxed_slice());
    }

    /// Forgets those of a unit: the bytes are back, or its memory is about to be free.
    pub(crate) fn forget(&self, slot: u32) {
        if self.are_none() {
            return;
        }
        if let Some(its) = self.of.lock().remove(&slot) {
            self.count.fetch_sub(its.len(), Ordering::Relaxed);
        }
    }
}

/// The places in a unit where the ways begin that aren't known to be taken, of the branches of which not both are.
fn places(unit: &Placed, code: &Entries, words: &[u32], [on, jumped]: [&Words; 2]) -> Vec<Stop> {
    let Notes { side, .. } = unit.notes();
    let mut begins = Words::NONE;
    for row in side.rows() {
        // Of instructions that are one row, the last is the branch.
        let word = row.word + u32::from(row.len) - 1;
        let its = words.get(word as usize).copied();
        let Some(its) = its.filter(|&its| is_conditional(its)) else {
            continue;
        };
        if !on.has(word) {
            begins.add(word + 1);
        }
        if let Some(to) = target(word, its).filter(|_| !jumped.has(word)) {
            begins.add(to);
        }
    }
    let (mut stops, mut last): (Vec<Stop>, _) = (Vec::new(), None);
    for row in side.rows() {
        // The first of a word's rows.
        let is_begin = last.replace(row.word) != Some(row.word) && begins.has(row.word);
        // One without code is where the next one is, or behind the last.
        let is_new = stops.last().is_none_or(|last| last.host() != row.host);
        if is_begin && is_new && row.host < unit.code_len.min(Stop::MOST) {
            let byte = code.byte(unit.at + row.host);
            if byte != INT3 {
                stops.push(Stop::new(row.host, byte));
            }
        }
    }
    stops
}

impl Cache {
    /// How many stops there are. Each takes some 5 bytes, and an exception if a vCPU comes to it.
    #[must_use]
    pub fn stops(&self) -> usize {
        self.stops.count.load(Ordering::Relaxed)
    }

    /// How often a vCPU has come to one.
    #[must_use]
    pub fn stops_passed(&self) -> usize {
        self.stops.passed.load(Ordering::Relaxed)
    }

    /// From now on the units of a page that are there [say](Cache::ways) which ways vCPUs take from its conditional branches, but for
    /// those that are `known` to be taken: on, and to where they lead. Whoever runs them calls [`Cache::pass`]. `words` are the page's.
    /// `breathe` is called every few microseconds, with no lock held. False: nothing is left to ask there.
    pub fn stop_at_ways(
        &self,
        key: &Key,
        words: &[u32],
        known: [&Words; 2],
        breathe: &mut impl FnMut(),
    ) -> bool {
        let code = &self.codes[level(key.ctx)];
        let mut has_some = false;
        for slot in self.slots_of(key) {
            breathe();
            // While this has the lock no memory of a unit gets free.
            let inner = self.inner.lock();
            let Some(unit) = inner.found(key, slot) else {
                continue;
            };
            if self.stops.of(slot).is_some() {
                has_some = true;
                continue;
            }
            let stops = places(unit, code, words, known);
            if stops.is_empty() {
                continue;
            }
            has_some = true;
            let hosts: Vec<u32> = stops.iter().map(|stop| stop.host()).collect();
            // Before anybody comes to one.
            self.stops.add(slot, stops);
            for host in hosts {
                code.store_byte(unit.at + host, INT3);
            }
        }
        has_some
    }

    /// The opposite: vCPUs go by where they stopped. `breathe` as there.
    pub fn go_by(&self, key: &Key, breathe: &mut impl FnMut()) {
        let code = &self.codes[level(key.ctx)];
        for slot in self.slots_of(key) {
            breathe();
            let inner = self.inner.lock();
            let Some(unit) = inner.found(key, slot) else {
                continue;
            };
            for stop in self.stops.of(slot).iter().flatten() {
                code.store_byte(unit.at + stop.host(), stop.byte());
            }
            self.stops.forget(slot);
        }
    }

    /// Lets a vCPU go on that came to an `int3` at this address: if it was a stop, it is none any more. False: it is another one.
    ///
    /// # Safety
    ///
    /// As for [`Cache::origin`].
    #[must_use]
    pub unsafe fn pass(&self, host: u64) -> bool {
        // SAFETY: the caller's word.
        let Some((slot, level, unit, inside)) = (unsafe { self.left.place(host) }) else {
            return false;
        };
        // Nobody frees the unit while this vCPU is in it, so what is there is its own.
        self.stops
            .pass(slot, inside, &self.codes[level], unit + inside)
    }

    /// The slots of the units of a page, some of which may be gone by the time that anybody looks.
    pub(crate) fn slots_of(&self, key: &Key) -> Vec<u32> {
        let inner = self.inner.lock();
        inner
            .pages
            .get(key)
            .map_or_else(Vec::new, |page| slots_of(&page.starts))
    }
}
