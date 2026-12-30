//! Has better code made for all hot words of a page at once, along ways that are [told](crate::walk) without running them.
//!
//! A page that has got hot is [asked](cache::Cache::stop_at_ways) which sides of its branches run. That costs an exception for each side,
//! once. A little later its answer is there, and so its ways are known, through the pages too that it calls: one of which nothing is known
//! is asked as well, and the page has its turn behind it. What is known of a page is kept with it in the translation file.
//!
//! So are the [samples](keep) that it got. A page that an earlier start was often met in has its turn as soon as
//! [one sample](look_at) of this one is there, with the samples and the ways of the earlier starts: it need not get hot once more.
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
use unit::notes::{Jump, Notes, PIECE, PIECES, Target};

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
/// Bytes of a page.
const PAGE: i64 = 4 * PAGE_WORDS as i64;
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
    /// How many were, in this start and by what earlier ones say.
    samples: u32,
}

struct Own {
    asked: BTreeMap<Key, Asked>,
    /// The ways that are known, by [`all_ways`](unit::notes::Notes::all_ways).
    ways: BTreeMap<Key, Box<[Words; 2]>>,
    /// The samples of earlier starts in each piece of a page, of those that have some.
    before: BTreeMap<Key, Vec<(u8, u8)>>,
    /// Paths that begin in a page and that no better code came of, by [`sign`](crate::path::sign), the newest first.
    refused: BTreeMap<Key, Vec<u32>>,
}
struct Place(UnsafeCell<Own>);
// SAFETY: only the work uses it, which one vCPU does at a time.
unsafe impl Sync for Place {}
static OWN: Place = Place(UnsafeCell::new(Own {
    asked: BTreeMap::new(),
    ways: BTreeMap::new(),
    before: BTreeMap::new(),
    refused: BTreeMap::new(),
}));

/// Pages that had their turn for what earlier starts knew of them, regions of the translation file that these had already, and words of
/// theirs that are known to call or to be called.
static KNOWN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn own() -> &'static mut Own {
    // SAFETY: one vCPU at a time does the work, and goes on with it only where it was. Whoever has this lets go of it before it calls
    // anything here.
    unsafe { &mut *OWN.0.get() }
}

/// Gives back the memory of all but the pages that are asked, which have stops in their units still.
pub(crate) fn forget() {
    own().ways.clear();
    own().before.clear();
    own().refused.clear();
}

/// Whether nothing came of this path, in this start or an earlier one.
pub(crate) fn is_refused(key: &Key, sign: u32) -> bool {
    let known = own().refused.get(key);
    known.is_some_and(|known| known.contains(&sign))
}

/// Nothing came of this path that begins in the page.
pub(crate) fn refuse(key: &Key, sign: u32) {
    let refused = &mut own().refused;
    if refused.len() >= MOST {
        refused.clear();
    }
    let its = refused.entry(*key).or_default();
    its.insert(0, sign);
    its.truncate(Notes::REFUSED);
}

/// Has the page, hot `since` then with so many samples, say from now on which ways its branches go.
pub(crate) fn ask(key: &Key, since: u64, samples: u32) {
    ask_for(key, since, 0, Some(samples));
}

fn ask_for(key: &Key, since: u64, waited: u8, samples: Option<u32>) {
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
        is_other: samples.is_none(),
        samples: samples.unwrap_or(0),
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

/// Has a page that earlier starts were often met in take its turn from now on. `has` gets each region that it has already, by its page,
/// its words there and the one where it is entered. It is called with nothing of this module held, and calls nothing here.
pub(crate) fn look_at(key: &Key, has: &mut impl FnMut(&Key, Box<Words>, u32)) {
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
    if !notes.refused.is_empty() {
        own().refused.insert(*key, notes.refused.clone());
    }
    let samples = (0..PIECES).map(|piece| (piece as u8, notes.samples(piece * PIECE)));
    let samples: Vec<(u8, u8)> = samples.filter(|&(_, samples)| samples != 0).collect();
    let all: u32 = samples.iter().map(|its| u32::from(its.1)).sum();
    if all < ENOUGH {
        return;
    }
    KNOWN[0].fetch_add(1, Relaxed);
    let calls = notes.jumps.len() + notes.callers.len();
    KNOWN[2].fetch_add(calls as u64, Relaxed);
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
        samples: all,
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
    if let Some(refused) = own().refused.get(key) {
        notes.refused.clone_from(refused);
    }
    let [led, called] = hot::calls().of_page(key, &mut words_of);
    for (list, met) in [(&mut notes.jumps, led), (&mut notes.callers, called)] {
        for (word, sites) in met {
            let targets: Vec<(Target, u16)> = (sites.iter().take(Jump::TARGETS))
                .filter_map(|(site, times)| {
                    Some((
                        target_of(key, site)?,
                        u16::try_from(*times).unwrap_or(u16::MAX),
                    ))
                })
                .collect();
            if !targets.is_empty() {
                Jump::met(list, word, &targets);
            }
        }
    }
    if let Some(profile) = Profile::new(&notes.encode()) {
        host::kept().profiled(digest, key.ctx, &profile);
    }
}

/// How the notes of a page name a place, if they can: one in the same context whose digest is known.
fn target_of(from: &Key, Site { key, word }: &Site) -> Option<Target> {
    let bytes = key.va_page.wrapping_sub(from.va_page).cast_signed();
    let page = i32::try_from(bytes / PAGE).ok()?;
    let is_right = key.ctx == from.ctx && bytes % PAGE == 0;
    let digest = is_right.then(|| host::cache().digest(key))??;
    Some(Target {
        page,
        digest: digest.0 as u32,
        word: *word,
    })
}

/// The place that the notes of a page name, if that page has units now.
fn site_of(from: &Key, target: &Target) -> Option<Site> {
    let va_page = (from.va_page).wrapping_add_signed(i64::from(target.page) * PAGE);
    let key = host::cache().page_at(from.ctx, va_page, target.digest)?;
    let word = target.word;
    (usize::from(word) < PAGE_WORDS).then_some(Site { key, word })
}

/// Words that samples were at and those where their vCPUs had come into its units, in order, and how many: those of this start and of
/// earlier ones. Of the latter only the piece is known, and the first unit there stands for it.
fn met(key: &Key) -> [Met; 3] {
    let before = own().before.get(key).cloned().unwrap_or_default();
    let [met, doors, inner] = hot::met(key);
    let [met, doors] = [met, doors].map(|mut met| {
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
    });
    [met, doors, inner]
}

/// When the first of the pages that are asked has been for long enough, if there are any. The work's alone.
pub(crate) fn due() -> Option<u64> {
    if !better::is_on() {
        return None;
    }
    let first = own().asked.values().map(|asked| asked.at).min()?;
    Some(first + start::boot().tsc_hz / LONG)
}

/// Goes on with a page that has been asked for long enough, if there is one.
pub(crate) fn go_on() -> bool {
    let (now, long) = (x86::rdtsc(), start::boot().tsc_hz / LONG);
    let due = (own().asked.iter()).filter(|(_, asked)| now.saturating_sub(asked.at) >= long);
    // Those first that others wait for, and then the one with the most samples: in a login there is time for few.
    let due = due.max_by_key(|(_, asked)| (asked.is_other, asked.samples));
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
#[derive(Default)]
struct Known {
    grounds: BTreeMap<Key, Option<Rc<Ground>>>,
    /// The calls of a page, and the callers of its functions, as [earlier starts](unit::notes::Notes) had them.
    before: BTreeMap<Key, [Vec<Jump>; 2]>,
}

const AT_HAND: usize = 64;

impl Known {
    fn before(&mut self, key: &Key) -> &[Vec<Jump>; 2] {
        if self.before.len() >= AT_HAND && !self.before.contains_key(key) {
            self.before.clear();
        }
        self.before.entry(*key).or_insert_with(|| {
            let Some((_, notes)) = noted::known(key, &words_of(key)) else {
                return Default::default();
            };
            // They come from a file, which may have anything.
            let is_there = |jump: &Jump| usize::from(jump.word) < PAGE_WORDS;
            [notes.jumps, notes.callers].map(|mut list| {
                list.retain(is_there);
                list
            })
        })
    }
}

/// Adds the places of a page's notes to those that this start has met. Whether there are any.
fn add(met: &mut Vec<(Site, u32)>, key: &Key, jump: &Jump) -> bool {
    let mut was_known = false;
    for (target, times) in &jump.to {
        if let Some(site) = site_of(key, target) {
            calls::add(met, site, (*times).into());
            was_known = true;
        }
    }
    was_known
}

/// How often a page's notes, of an earlier start or of this one, knew who calls, or where a call leads, and how often nothing else did. The
/// second hangs on what has been sampled by then.
static NOTED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn answer(is_met: bool, was_known: bool, all: Vec<(Site, u32)>) -> Usual {
    NOTED[0].fetch_add(was_known.into(), Relaxed);
    NOTED[1].fetch_add((was_known && !is_met).into(), Relaxed);
    usual(&calls::Usual::of(all))
}

impl Land for Known {
    fn ground(&mut self, key: &Key) -> Option<Rc<Ground>> {
        if self.grounds.len() >= AT_HAND && !self.grounds.contains_key(key) {
            self.grounds.clear();
        }
        let known = self.grounds.entry(*key);
        known.or_insert_with(|| ground(key).map(Rc::new)).clone()
    }

    fn callers(&mut self, key: &Key, has: &dyn Fn(u32) -> bool) -> Usual {
        let mut met = hot::calls().callers(key, |word| has(word.into()), &mut words_of);
        let is_met = !met.is_empty();
        let mut was_known = false;
        for jump in &self.before(key)[1] {
            let first = Site {
                key: *key,
                word: jump.word,
            };
            let mut its = hot::calls().words_of(first, &mut words_of);
            if its.any(|word| has(word.into())) {
                was_known |= add(&mut met, key, jump);
            }
        }
        answer(is_met, was_known, met)
    }

    fn called(&mut self, key: &Key, word: u16) -> Usual {
        let call = Site { key: *key, word };
        let mut met = hot::calls().targets(&call, &mut words_of);
        let is_met = !met.is_empty();
        let mut before = self.before(key)[0].iter();
        let jump = before.find(|jump| jump.word == word);
        let was_known = jump.is_some_and(|jump| add(&mut met, key, jump));
        answer(is_met, was_known, met)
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
    log::log!(
        "walks: {} times the notes knew who calls, or where a call leads, {} times nothing else",
        NOTED[0].load(Relaxed),
        NOTED[1].load(Relaxed)
    );
    let [long, ret, register, link, page, other] =
        ENDED.each_ref().map(|count| count.load(Relaxed));
    log::log!(
        "walks: goes by samples: {long} long enough, {ret} ended at a return without a call, {register} at a register without a link, {link} at an exit without one, {page} at a page that isn't known, {other} otherwise; {} pages known, {} asked; of earlier starts {} pages were hot, with {} regions of the file and {} words that call or are called",
        own().ways.len(),
        own().asked.len(),
        KNOWN[0].load(Relaxed),
        KNOWN[1].load(Relaxed),
        KNOWN[2].load(Relaxed)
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
/// was met in a quick unit comes to the better code the next time, whichever words another region has. Where they had come to in the middle of
/// a unit there is to be one of its own first, and the page has another turn once there is.
fn make(key: &Key, asked: &Asked) {
    /// So few are chance.
    const FEW: u16 = if better::IS_FORCED { 1 } else { 3 };
    let Some(first) = ground(key).map(Rc::new) else {
        return;
    };
    let mut land = Known::default();
    let [_, doors, inner] = met(key);
    let mut unknown: Vec<Key> = Vec::new();
    let mut is_split = false;
    let cache = host::cache();
    // Those that units end at already are as good as the others.
    let doors = doors.into_iter().map(|its| (its, false));
    let inner = inner.into_iter();
    let inner = inner.map(|its| (its, !cache.is_split(key.frame, its.0)));
    let mut doors: Vec<((u16, u16), bool)> = doors.chain(inner).collect();
    let is_open = |door: u16, is_inner: bool| {
        is_inner || cache.is_start(key, door.into()) && !cache.has_region(key, door.into())
    };
    doors.retain(|&((door, samples), is_inner)| samples >= FEW && is_open(door, is_inner));
    doors.sort_by_key(|&((_, samples), _)| Reverse(samples));
    for ((door, samples), is_inner) in doors.into_iter().take(DOORS) {
        // One may be there twice, or a region has come to it on the way.
        if !is_open(door, is_inner) {
            continue;
        }
        idle::breathe();
        hot::take();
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
            is_inner,
            leads: leads(&walk.grounds),
            words,
        });
        is_split |= fate == Fate::Split;
        hot::came_to(key, &its, fate);
    }
    if is_split {
        ask_for(key, asked.since, asked.waited, Some(asked.samples));
    }
    if unknown.is_empty() {
        return;
    }
    for key in unknown {
        idle::breathe();
        ask_for(&key, asked.since, 0, None);
    }
    ask_for(key, asked.since, asked.waited + 1, Some(asked.samples));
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
