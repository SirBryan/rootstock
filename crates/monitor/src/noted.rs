//! Which ways the conditional branches of pages take is asked while a vCPU has nothing to do, and [kept](cache::store::Kept::profiled) in
//! the translation file with the page, for whoever makes something of its code: in this start or a later one.
//!
//! A page's units say it by [stops](Cache::stop_at_ways). They get them at one time, and at a later one somebody looks what has become of
//! them. So it is asked of code that runs again, and what runs once pays nothing.
//!
//! The pages have their turn in the cache's order, some at a time. Once all have had it, it begins again, after longer and longer pauses.
//! It is all on the stack of [`idle`], which [breathes](idle::breathe) in front of whatever takes long, with no lock held.
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[cfg(doc)]
use cache::Cache;
use cache::Key;
use cache::store::{PageDigest, Profile};
use unit::notes::Notes;

use crate::{guest, host, idle, log, start, x86};

/// So many seconds after the start the first pages get stops, and so long they have them at least.
const FIRST: u64 = 2;
/// The pause at most once all pages had their turn. Each time it is twice as long.
const MOST: u64 = 1024;
/// No more pages get stops while there are so many: they take some 5 MiB.
const STOPS: usize = 1 << 20;

/// From when on pages are to be looked at. Never, if there is no translation file.
static DUE: AtomicU64 = AtomicU64::new(NEVER);
const NEVER: u64 = u64::MAX;

/// What this works with, kept from one time to the next.
struct Own {
    words: Vec<u32>,
    /// The pages that have stops, and the last one that had its turn.
    stopped: Vec<Key>,
    last: Option<Key>,
    /// In seconds.
    pause: u64,
}
struct Place(UnsafeCell<Own>);
// SAFETY: only the work uses it, which one vCPU does at a time.
unsafe impl Sync for Place {}
static OWN: Place = Place(UnsafeCell::new(Own {
    words: Vec::new(),
    stopped: Vec::new(),
    last: None,
    pause: FIRST,
}));

/// There is a translation file, so from now on there is something to do.
pub(crate) fn begin() {
    DUE.store(x86::rdtsc() + FIRST * start::boot().tsc_hz, Relaxed);
}

/// Whether pages are to be looked at now.
pub(crate) fn is_due() -> bool {
    let due = DUE.load(Relaxed);
    due != NEVER && x86::rdtsc() >= due
}

/// Looks at all pages that have stops, and then others get some. The work's alone.
pub(crate) fn go_over() {
    // SAFETY: one vCPU at a time does the work, goes on with it only where it was, and calls this nowhere in it.
    let own = unsafe { &mut *OWN.0.get() };
    let (from, second, before) = (x86::rdtsc(), start::boot().tsc_hz, own.stopped.len());
    let mut new = 0;
    for key in core::mem::take(&mut own.stopped) {
        idle::breathe();
        new += u64::from(own.look_at(&key));
        host::cache().go_by(&key, &mut idle::breathe);
    }
    if new != 0 {
        log::log!(
            "monitor: more is known of how {new} of {before} pages run, found in {} ms; vCPUs have come to {} stops",
            (x86::rdtsc() - from) * 1000 / second,
            host::cache().stops_passed()
        );
    }
    let mut pause = FIRST;
    if own.stop_at_others() {
        own.pause = (2 * own.pause).min(MOST);
        pause = own.pause;
    }
    DUE.store(x86::rdtsc() + pause * second, Relaxed);
}

impl Own {
    /// Pages get stops until there are enough of them. True if that was the last page.
    fn stop_at_others(&mut self) -> bool {
        while host::cache().stops() < STOPS {
            idle::breathe();
            self.last = host::cache().next_page(self.last.as_ref());
            let Some(key) = self.last else {
                return true;
            };
            self.stop(&key);
        }
        false
    }

    fn stop(&mut self, key: &Key) {
        let words = guest::words(key, &mut self.words);
        let Some((_, known)) = known(key, words) else {
            return;
        };
        let [on, jumped] = &known.all_ways(words);
        host::cache().stop_at_ways(key, words, [on, jumped], &mut idle::breathe);
        self.stopped.push(*key);
    }

    /// Keeps what the units of a page say. Whether something of it is new.
    fn look_at(&mut self, key: &Key) -> bool {
        let words = guest::words(key, &mut self.words);
        let Some((digest, mut notes)) = known(key, words) else {
            return false;
        };
        let is_new = host::cache().ways(key, words, &mut notes, &mut idle::breathe);
        if is_new && let Some(profile) = Profile::new(&notes.encode()) {
            host::kept().profiled(digest, key.ctx, &profile);
        }
        is_new
    }
}

/// The digest of a page, and what was known of how its code runs. `None`: it has gone.
fn known(key: &Key, words: &[u32]) -> Option<(PageDigest, Notes)> {
    let digest = host::cache().digest(key)?;
    let known = host::kept().profile(digest, key.ctx);
    let known = known.and_then(|known| Notes::decode(known.bytes(), words));
    Some((digest, known.unwrap_or_else(|| Notes::new(words))))
}
