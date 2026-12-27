//! Has better code made for all hot words of a page at once, along ways that are [told](crate::walk) without running them.
//!
//! A page that has got hot is [asked](cache::Cache::stop_at_ways) which sides of its branches run. That costs an exception for each side,
//! once. A little later its answer is there, and so its ways are known, through the pages too that it calls: one of which nothing is known
//! is asked as well, and the page has its turn behind it. What is known of a page is kept with it in the translation file.
//!
//! So are the [samples](keep) that it got. A page that an earlier start was often met in is [found](look_for_known) soon after it has
//! units in this one, and has its turn then, with the samples and the ways of the earlier starts: it need not get hot once more.
//!
//! All of this is done on the stack of [`idle`].
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::cmp::Reverse;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use cache::Key;
use cache::store::Profile;
use unit::Words;
use unit::notes::{PIECE, PIECES};

use crate::better::{self, BREAK, Way};
use crate::calls::{self, Site};
use crate::hot::{self, Fate, Met};
use crate::walk::{End, Ground, Land, PAGE_WORDS, Usual, Walk};
use crate::{guest, host, idle, log, noted, start, x86};

/// For so much of a second a page is asked. It is hot, so whatever it does often it does meanwhile.
const LONG: u64 = if better::IS_FORCED { 100 } else { 4 };
/// How often a page waits for others that it calls. What those call in turn is not known before they are.
const WAITS: u8 = 3;
/// Words of a page from which on better code is made at one time, those with the most samples first.
const DOORS: usize = 24;
/// Pages whose ways are at hand, of 1 KiB each. There are never so many that are hot, and whoever wants one that went asks the page again.
const MOST: usize = 4096;

/// Of a page that is asked.
struct Asked {
    /// When it became hot, and when it was asked.
    since: u64,
    at: u64,
    waited: u8,
    /// Nobody was met there: a way of another page comes through it.
    is_other: bool,
}

struct Own {
    asked: BTreeMap<Key, Asked>,
    /// The ways that are known, by [`all_ways`](unit::notes::Notes::all_ways).
    ways: BTreeMap<Key, Box<[Words; 2]>>,
    /// The pages that were looked at for what earlier starts knew, and when others are.
    seen: BTreeSet<Key>,
    look: u64,
    /// The samples of earlier starts in each piece of a page, of those that have some.
    before: BTreeMap<Key, Vec<(u8, u8)>>,
}
struct Place(UnsafeCell<Own>);
// SAFETY: only the work uses it, which one vCPU does at a time.
unsafe impl Sync for Place {}
static OWN: Place = Place(UnsafeCell::new(Own {
    asked: BTreeMap::new(),
    ways: BTreeMap::new(),
    seen: BTreeSet::new(),
    look: 0,
    before: BTreeMap::new(),
}));

/// Pages that had their turn for what earlier starts knew of them, and regions of the translation file that these had already.
static KNOWN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn own() -> &'static mut Own {
    // SAFETY: one vCPU at a time does the work, and goes on with it only where it was. Whoever has this lets go of it before it calls
    // anything here.
    unsafe { &mut *OWN.0.get() }
}

/// Gives back the memory of all but the pages that are asked, which have stops in their units still.
pub(crate) fn forget() {
    own().ways.clear();
    own().before.clear();
}

/// Has the page, hot `since` then, say from now on which ways its branches go.
pub(crate) fn ask(key: &Key, since: u64) {
    ask_for(key, since, 0, false);
}

fn ask_for(key: &Key, since: u64, waited: u8, is_other: bool) {
    // A page of 4 KiB has fewer words than the numbers of a region give each.
    if key.frame & 1 != 0 || own().asked.contains_key(key) {
        return;
    }
    let mut words = Vec::new();
    let words = guest::words(key, &mut words);
    if words.is_empty() {
        return;
    }
    let known = ways_of(key, words);
    let [on, jumped] = known.unwrap_or([Words::NONE; 2]);
    host::cache().stop_at_ways(key, words, [&on, &jumped], &mut idle::breathe);
    let asked = Asked {
        since,
        at: x86::rdtsc(),
        waited,
        is_other,
    };
    own().asked.insert(*key, asked);
}

/// What is known of a page's ways already, by what it said or by the translation file.
fn ways_of(key: &Key, words: &[u32]) -> Option<[Words; 2]> {
    if let Some(ways) = own().ways.get(key) {
        return Some((**ways).clone());
    }
    let (_, notes) = noted::known(key, words)?;
    let ways = Some(notes.all_ways(words)).filter(|ways| *ways != [Words::NONE; 2])?;
    if own().ways.len() >= MOST {
        own().ways.clear();
    }
    own().ways.insert(*key, Box::new(ways.clone()));
    Some(ways)
}

/// Looks at the pages that have got units since the last time, now and then: those that earlier starts were often met in have their turn
/// from now on. `has` gets each region that a page has already, by its page, its words there and the one where it is entered. It is called
/// with nothing of this module held, and calls nothing here.
pub(crate) fn look_for_known(mut has: impl FnMut(&Key, Box<Words>, u32)) {
    /// The pause behind a look, as a part of a second, and at most: it is longer the fewer pages were new.
    const SHORT: u64 = 8;
    const MOST: u64 = 2;
    let (now, second) = (x86::rdtsc(), start::boot().tsc_hz);
    if now < own().look {
        return;
    }
    let (mut last, mut new) = (None, 0);
    while let Some(key) = host::cache().next_page(last.as_ref()) {
        idle::breathe();
        last = Some(key);
        if own().seen.insert(key) {
            new += 1;
            look_at(&key, &mut has);
        }
    }
    own().look = x86::rdtsc() + (second * MOST / (1 + new)).max(second / SHORT);
}

fn look_at(key: &Key, has: &mut impl FnMut(&Key, Box<Words>, u32)) {
    /// So many samples of earlier starts say that it pays: those of 20 ms.
    const ENOUGH: u32 = 8;
    let mut words = Vec::new();
    let words = guest::words(key, &mut words);
    if key.frame & 1 != 0 || words.is_empty() {
        return;
    }
    let Some((digest, notes)) = noted::known(key, words) else {
        return;
    };
    let samples = (0..PIECES).map(|piece| (piece as u8, notes.samples(piece * PIECE)));
    let samples: Vec<(u8, u8)> = samples.filter(|&(_, samples)| samples != 0).collect();
    if samples.iter().map(|its| u32::from(its.1)).sum::<u32>() < ENOUGH {
        return;
    }
    KNOWN[0].fetch_add(1, Relaxed);
    for (pages, image) in host::kept().regions(digest, key.ctx) {
        let entry = image.entries().next().unwrap_or(0);
        // Those that are entered in this page. The runtime has placed them with its units, if their other pages were there.
        if pages.first() != Some(&(0, digest)) || !host::cache().has_region(key, entry) {
            continue;
        }
        // Or there is no memory to take it apart.
        let Some(unit) = image.unit() else {
            continue;
        };
        KNOWN[1].fetch_add(1, Relaxed);
        let mut its = Box::new(Words::NONE);
        for word in unit.used.into_iter().flatten() {
            if (word as usize) < PAGE_WORDS {
                its.add(word);
            }
        }
        has(key, its, entry);
    }
    own().before.insert(*key, samples);
    let now = x86::rdtsc();
    // Its ways are known, so it gets no stops. The pages that it calls have a little time to come.
    own().asked.entry(*key).or_insert(Asked {
        since: now,
        at: now,
        waited: 0,
        is_other: false,
    });
}

/// Keeps the samples that the pieces of a page have got, for later starts.
pub(crate) fn keep(key: &Key, samples: &[u16; PIECES]) {
    let mut words = Vec::new();
    let words = guest::words(key, &mut words);
    let Some((digest, mut notes)) = noted::known(key, words) else {
        return;
    };
    notes.met(samples);
    if let Some(profile) = Profile::new(&notes.encode()) {
        host::kept().profiled(digest, key.ctx, &profile);
    }
}

/// Words that samples were at and those where their vCPUs had come into its units, in order, and how many: those of this start and of
/// earlier ones. Of the latter only the piece is known, and the first unit there stands for it.
fn met(key: &Key) -> [Met; 2] {
    let before = own().before.get(key).cloned().unwrap_or_default();
    hot::met(key).map(|mut met| {
        met.extend(before.iter().map(|&(piece, samples)| {
            let first = u16::from(piece) * PIECE as u16;
            let mut its = first..first + PIECE as u16;
            let start = its.find(|&word| host::cache().is_start(key, word.into()));
            (start.unwrap_or(first), u16::from(samples))
        }));
        met.sort_unstable_by_key(|its| its.0);
        met.dedup_by(|this, before| {
            let is_same = this.0 == before.0;
            if is_same {
                before.1 = before.1.saturating_add(this.1);
            }
            is_same
        });
        met
    })
}

/// Goes on with a page that has been asked for long enough, if there is one.
pub(crate) fn go_on() -> bool {
    let (now, long) = (x86::rdtsc(), start::boot().tsc_hz / LONG);
    let mut all = own().asked.iter();
    // Those first that others wait for.
    let due = all
        .clone()
        .find(|(_, asked)| asked.is_other && now.saturating_sub(asked.at) >= long);
    let due = due.or_else(|| all.find(|(_, asked)| now.saturating_sub(asked.at) >= long));
    let Some(key) = due.map(|(key, _)| *key) else {
        return false;
    };
    let Some(asked) = own().asked.remove(&key) else {
        return false;
    };
    learn(&key);
    if !asked.is_other && better::has_room() {
        make(&key, &asked);
    }
    true
}

/// Takes what a page says of its ways.
fn learn(key: &Key) {
    let Some(mut ways) = noted::look_at(key) else {
        return;
    };
    host::cache().go_by(key, &mut idle::breathe);
    // Without a file what was known before is known here alone.
    if let Some(before) = own().ways.get(key) {
        for (ways, before) in ways.iter_mut().zip(&**before) {
            for (piece, before) in ways.0.iter_mut().zip(&before.0) {
                *piece |= before;
            }
        }
    }
    own().ways.insert(*key, Box::new(ways));
}

/// What a walk needs of a page. `None`: nothing is known of its ways.
fn ground(key: &Key) -> Option<Ground> {
    let mut words = Vec::new();
    if guest::words(key, &mut words).is_empty() {
        return None;
    }
    let ways = ways_of(key, &words)?;
    Some(Ground {
        key: *key,
        words,
        ways,
        leads: host::cache().leads(key, &mut idle::breathe),
        met: met(key)[0].clone(),
    })
}

/// What the walks for one page have asked for. Of so many pages it is at hand.
struct Known(BTreeMap<Key, Option<Rc<Ground>>>);
const AT_HAND: usize = 64;

impl Land for Known {
    fn ground(&mut self, key: &Key) -> Option<Rc<Ground>> {
        if self.0.len() >= AT_HAND && !self.0.contains_key(key) {
            self.0.clear();
        }
        let known = self.0.entry(*key);
        known.or_insert_with(|| ground(key).map(Rc::new)).clone()
    }

    fn callers(&mut self, key: &Key, has: &dyn Fn(u32) -> bool) -> Usual {
        usual(&hot::calls().callers(key, |word| has(word.into())))
    }

    fn called(&mut self, key: &Key, word: u16) -> Usual {
        let call = Site { key: *key, word };
        usual(&hot::calls().targets(&call, &mut words_of))
    }
}

fn words_of(key: &Key) -> Vec<u32> {
    let mut words = Vec::new();
    // Outside of the RAM they are 0, which is no code.
    guest::words(key, &mut words);
    words
}

fn usual(its: &calls::Usual) -> Usual {
    its.sites
        .map(|site| site.map(|(site, samples)| (site.key, site.word, samples)))
}

/// How the goes of all walks ended, each as often as there were samples at the word that it is for.
static ENDED: [AtomicU64; End::ALL] = [const { AtomicU64::new(0) }; End::ALL];

/// Where the goes ended, with the ARM word there. For the log.
struct Ends(UnsafeCell<BTreeMap<(End, u64, u32), u64>>);
// SAFETY: only the work uses it, which one vCPU does at a time.
unsafe impl Sync for Ends {}
static ENDS: Ends = Ends(UnsafeCell::new(BTreeMap::new()));

fn note_end(walk: &Walk<'_>, samples: u16) {
    let (end, (page, word)) = walk.last;
    let ground = &walk.grounds[page];
    let its = ground.words.get(usize::from(word)).copied().unwrap_or(0);
    // SAFETY: as said there.
    let ends = unsafe { &mut *ENDS.0.get() };
    if end != End::Long && ends.len() < 4096 {
        *ends
            .entry((end, ground.key.pc(word.into()), its))
            .or_default() += u64::from(samples);
    }
}

/// The same for the log.
pub(crate) fn tell() {
    let [long, ret, register, link, page, other] =
        ENDED.each_ref().map(|count| count.load(Relaxed));
    log::log!(
        "walks: goes by samples: {long} long enough, {ret} ended at a return without a call, {register} at a register without a link, {link} at an exit without one, {page} at a page that isn't known, {other} otherwise; {} pages known, {} asked; of earlier starts {} pages were hot, with {} regions of the file",
        own().ways.len(),
        own().asked.len(),
        KNOWN[0].load(Relaxed),
        KNOWN[1].load(Relaxed)
    );
    // SAFETY: as said there.
    let ends = unsafe { &*ENDS.0.get() };
    let mut most: Vec<_> = ends.iter().map(|(its, samples)| (*samples, *its)).collect();
    most.sort_unstable_by_key(|its| Reverse(*its));
    most.truncate(24);
    for some in most.chunks(8) {
        log::log!("walks: most ended at {some:x?}");
    }
}

/// Makes better code from each word of a page on where the vCPUs that were met came into its units, unless there is some already. So whoever
/// was met in a quick unit comes to the better code the next time, whichever words another region has.
fn make(key: &Key, asked: &Asked) {
    /// So few are chance.
    const FEW: u16 = if better::IS_FORCED { 1 } else { 3 };
    let Some(first) = ground(key).map(Rc::new) else {
        return;
    };
    let mut land = Known(BTreeMap::new());
    let mut doors = met(key)[1].clone();
    doors.sort_by_key(|&(_, count)| Reverse(count));
    let mut unknown: Vec<Key> = Vec::new();
    let cache = host::cache();
    let is_open =
        |door: &u16| cache.is_start(key, (*door).into()) && !cache.has_region(key, (*door).into());
    let doors = doors.into_iter().filter(|(door, _)| is_open(door));
    for (door, samples) in doors.take_while(|its| its.1 >= FEW).take(DOORS) {
        idle::breathe();
        let mut walk = Walk::new(first.clone(), &mut land);
        let words = walk.goes((0, door), BREAK);
        if better::TELLS {
            note_end(&walk, samples);
        }
        for (all, ended) in ENDED.iter().zip(walk.ended) {
            all.fetch_add(u64::from(ended) * u64::from(samples), Relaxed);
        }
        let mut its = Words::NONE;
        for &word in words.iter().filter(|word| usize::from(**word) < PAGE_WORDS) {
            its.add(word.into());
        }
        if !walk.unknown.is_empty() && asked.waited < WAITS {
            unknown.append(&mut walk.unknown);
            hot::came_to(key, &its, Fate::Asked);
            continue;
        }
        let fate = better::make(Way {
            since: asked.since,
            pages: walk.grounds.iter().map(|ground| ground.key).collect(),
            door,
            leads: leads(&walk.grounds),
            words,
        });
        hot::came_to(key, &its, fate);
    }
    if unknown.is_empty() {
        return;
    }
    for key in unknown {
        idle::breathe();
        ask_for(&key, asked.since, 0, true);
    }
    ask_for(key, asked.since, asked.waited + 1, false);
}

/// Which words of these pages are linked to which, by the numbers that a way has.
fn leads(grounds: &[Rc<Ground>]) -> BTreeSet<(u16, u16)> {
    let mut all = BTreeSet::new();
    for (page, ground) in grounds.iter().enumerate() {
        for lead in &ground.leads {
            if let Some(to) = grounds.iter().position(|ground| ground.key == lead.to) {
                let number = |page: usize, word: u16| (page * PAGE_WORDS) as u16 + word;
                all.insert((number(page, lead.from), number(to, lead.word)));
            }
        }
    }
    all
}
