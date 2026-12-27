//! Which ways the conditional branches of pages take is asked while a vCPU has nothing to do, and [kept](cache::store::Kept::profiled) in
//! the translation file with the page, for whoever makes something of its code: in this start or a later one.
//!
//! A page's units say it by [stops](Cache::stop_at_ways). They get them at one time, and at a later one somebody looks what has become of
//! them. So it is asked of code that runs again, and what runs once pays nothing.
//!
//! The pages have their turn, some at a time. Once all have had it, it begins again, after longer and longer pauses. A machine that is busy,
//! or off soon, never gets to the end of one, so each [begins at another page](cache::Round).
//! With what is new of a page its quick units in the file are made [once more](runtime::renew), so that what never runs is out of the way
//! at the next start. Those of this run stay as they are.
//!
//! None of it is needed, so it stands back where the heap is nearly full. An allocation that fails ends the monitor.
//!
//! It is all on the stack of [`idle`], which [breathes](idle::breathe) in front of whatever takes long, with no lock held.
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use by_hand::Translator;
#[cfg(doc)]
use cache::Cache;
use cache::store::{PageDigest, Profile};
use cache::{Key, Round};
use runtime::renew::{Page, Renewed, is_worth, renew};
use unit::Words;
use unit::notes::Notes;

use crate::{guest, host, idle, log, start, store, x86};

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
    /// Made when it is first needed.
    translator: Option<Translator>,
    words: Vec<u32>,
    tagged: Vec<u16>,
    /// The pages that have stops.
    stopped: Vec<Key>,
    turn: Round,
    /// In seconds.
    pause: u64,
}
struct Place(UnsafeCell<Own>);
// SAFETY: only the work uses it, which one vCPU does at a time.
unsafe impl Sync for Place {}
static OWN: Place = Place(UnsafeCell::new(Own {
    translator: None,
    words: Vec::new(),
    tagged: Vec::new(),
    stopped: Vec::new(),
    turn: Round::new(),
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
    SINCE.from.store(x86::rdtsc(), Relaxed);
    for key in core::mem::take(&mut own.stopped) {
        idle::breathe();
        let came = own.look_at(&key).and_then(|(_, came)| came);
        let add = |to: &AtomicU64, is: bool| to.fetch_add(is.into(), Relaxed);
        add(&SINCE.looked, true);
        add(&SINCE.new, came.is_some());
        add(&SINCE.anew, matches!(came, Some(Renewed::Units(_))));
        add(&SINCE.full, came == Some(Renewed::Full));
        host::cache().go_by(&key, &mut idle::breathe);
    }
    tell();
    let mut pause = FIRST;
    if own.stop_at_others() {
        own.pause = (2 * own.pause).min(MOST);
        pause = own.pause;
    }
    DUE.store(x86::rdtsc() + pause * start::boot().tsc_hz, Relaxed);
}

/// What came of the pages that were looked at since it was told last.
struct Since {
    from: AtomicU64,
    looked: AtomicU64,
    new: AtomicU64,
    anew: AtomicU64,
    full: AtomicU64,
}
static SINCE: Since = Since {
    from: AtomicU64::new(0),
    looked: AtomicU64::new(0),
    new: AtomicU64::new(0),
    anew: AtomicU64::new(0),
    full: AtomicU64::new(0),
};

/// Tells it: once all have been looked at, and when the machine ends, as that may come earlier and what is known by then is in the file.
pub(crate) fn tell() {
    let Since {
        looked,
        new,
        anew,
        full,
        ..
    } = &SINCE;
    let [looked, new, anew, full] = [looked, new, anew, full].map(|of| of.swap(0, Relaxed));
    if new != 0 {
        log::log!(
            "monitor: more is known of how {new} of {looked} pages run, units of {anew} made anew, no room for {full}, in {} ms; vCPUs have come to {} stops",
            (x86::rdtsc() - SINCE.from.load(Relaxed)) * 1000 / start::boot().tsc_hz,
            host::cache().stops_passed()
        );
    }
}

/// The same for one page, for the work alone: all that is known of its ways now. `None`: it has gone.
pub(crate) fn look_at(key: &Key) -> Option<[Words; 2]> {
    // SAFETY: as above.
    let own = unsafe { &mut *OWN.0.get() };
    own.look_at(key).map(|(ways, _)| ways)
}

impl Own {
    /// Pages get stops until there are enough of them. True if that was the last page, or the heap has no room for this.
    fn stop_at_others(&mut self) -> bool {
        while host::cache().stops() < STOPS {
            idle::breathe();
            if !store::has_room_to_spare() {
                return true;
            }
            let Some(key) = host::cache().next_in_turn(&mut self.turn, x86::rdtsc()) else {
                return true;
            };
            self.stop(&key);
        }
        false
    }

    fn stop(&mut self, key: &Key) {
        // One that isn't in the list would have its stops for good.
        if self.stopped.try_reserve(1).is_err() {
            return;
        }
        let words = guest::words(key, &mut self.words);
        let Some((_, known)) = known(key, words) else {
            return;
        };
        let [on, jumped] = &known.all_ways(words);
        if host::cache().stop_at_ways(key, words, [on, jumped], &mut idle::breathe) {
            self.stopped.push(*key);
        }
    }

    /// Keeps what they say, and makes the units of the page anew by that where it is worth it. `None`: nothing of it is new. With it all that is known of
    /// its ways now. `None`: the page has gone, or the heap has no room for this.
    fn look_at(&mut self, key: &Key) -> Option<([Words; 2], Option<Renewed>)> {
        if !store::has_room_to_spare() {
            return None;
        }
        let words = guest::words(key, &mut self.words);
        let (digest, mut notes) = known(key, words)?;
        let (cache, kept, before) = (host::cache(), host::kept(), notes.known());
        let is_new = cache.ways(key, words, &mut notes, &mut idle::breathe);
        let ways = notes.all_ways(words);
        if !is_new {
            return Some((ways, None));
        }
        idle::breathe();
        let came = if is_worth(before, notes.known()) {
            cache.tagged(key.frame, &mut self.tagged);
            let mut splits = Words::NONE;
            cache.splits(key.frame, &mut splits);
            let page = Page {
                words,
                va_page: key.va_page,
                ctx: key.ctx,
                tagged: &self.tagged,
                splits: &splits,
                ways: &ways,
            };
            let translator = self.translator.get_or_insert_with(host::translator);
            renew(kept, digest, &page, translator, &mut idle::breathe)
        } else {
            Renewed::Same
        };
        // Without room for the units it is new the next time too.
        if came != Renewed::Full
            && let Some(profile) = Profile::new(&notes.encode())
        {
            kept.profiled(digest, key.ctx, &profile);
        }
        Some((ways, Some(came)))
    }
}

/// The digest of a page, and what was known of how its code runs. `None`: it has gone.
pub(crate) fn known(key: &Key, words: &[u32]) -> Option<(PageDigest, Notes)> {
    let digest = host::cache().digest(key)?;
    let known = host::kept().profile(digest, key.ctx);
    let known = known.and_then(|known| Notes::decode(known.bytes(), words));
    Some((digest, known.unwrap_or_else(|| Notes::new(words))))
}
