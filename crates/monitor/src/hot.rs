//! Which code of the ARM system is run most.
//!
//! While a vCPU runs translated code it has the timer interrupt it now and then, and the ARM word that it is at is a sample. The time between
//! two has a random part, and an interrupt that comes for something else is none: whoever runs in step with a timer, or right behind an
//! interrupt, would be met too often. A vCPU without work then [counts](work) them by [`Page`].
use alloc::boxed::Box;
use alloc::collections::btree_map::{BTreeMap, Entry};
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
    fence,
};

use a64::Flow;
use cache::Key;
use unit::notes::{PIECE, PIECES};
use unit::{Ctx, Words};

use crate::calls::{Calls, Site};
use crate::vcpus::{self, El};
use crate::{better, follow, guest, host, idle, own, patience, percpu, rest, start, x86};

/// One sample is for so much of a second: 2.5 ms, as one takes about 2.5 us.
const PERIOD: u64 = if better::IS_FORCED { 4000 } else { 400 };
/// An interrupt that is later than this part of a second is another's: the vCPU slept meanwhile.
const LATE: u64 = 20_000;
/// After so much of a second without a sample a vCPU [asks for one](go_on): 10 ms.
const SELDOM: u64 = 100;
/// Of a vCPU's, until they are counted.
pub(crate) const ROOM: u64 = 1024;
/// So many wait before a vCPU without work counts them.
const ENOUGH: u64 = if better::IS_FORCED { 2 } else { 32 };
/// Pages that are counted. Those of a desktop's first minutes are 7,000.
const PAGES: usize = 8192;
/// A page with fewer samples isn't worth the work: it has run for some 20 ms so far.
const HOT: u32 = if better::IS_FORCED { 1 } else { 8 };

struct Samples {
    /// When the next one is due.
    due: Cell<u64>,
    /// How many there were when it last [asked](lends) whether it is to do some of the work.
    lent: Cell<u64>,
    /// [Samples](Sample) by number modulo the room, how many were ever written, and counted.
    ring: [[AtomicU64; 5]; ROOM as usize],
    written: AtomicU64,
    counted: AtomicU64,
}
// SAFETY: `due` and `lent` are their vCPU's alone.
unsafe impl Sync for Samples {}
static ALL: [Samples; abi::MAX_CPUS as usize] = [const {
    Samples {
        due: Cell::new(0),
        lent: Cell::new(0),
        ring: [const { [const { AtomicU64::new(0) }; 5] }; ROOM as usize],
        written: AtomicU64::new(0),
        counted: AtomicU64::new(0),
    }
}; abi::MAX_CPUS as usize];

/// Where a vCPU was: a page of code, and there the ARM word.
#[derive(Clone, Copy)]
pub(crate) struct Sample {
    pub(crate) key: Key,
    pub(crate) word: usize,
    /// Where that is in the quick unit. It says when the sample is counted [where the vCPU came in](cache::Cache::entered).
    pub(crate) host: u64,
    /// The innermost pair of its return stack, [which](cache::Cache::call) is looked up when the sample is counted: that takes the
    /// cache's lock.
    pub(crate) call: [u64; 2],
}

impl Sample {
    /// The context is above the frame. In place of the address's lowest bits is the word.
    const CTX_AT: u32 = 52;

    fn pack(self) -> [u64; 5] {
        let Key {
            frame,
            va_page,
            ctx,
        } = self.key;
        [
            frame | u64::from(ctx.0) << Sample::CTX_AT,
            va_page | self.word as u64,
            self.host,
            self.call[0],
            self.call[1],
        ]
    }

    fn unpack([frame, address, host, to, pc]: [u64; 5]) -> Sample {
        let low = runtime::PAGE_WORDS as u64 - 1;
        let key = Key {
            frame: frame & ((1 << Sample::CTX_AT) - 1),
            va_page: address & !low,
            ctx: Ctx((frame >> Sample::CTX_AT) as u32),
        };
        Sample {
            key,
            word: (address & low) as usize,
            host,
            call: [to, pc],
        }
    }
}

/// How often a page was met, and with how many samples it was looked at last.
struct Page {
    /// In words of a region, once there was one.
    in_region: u32,
    all: u32,
    seen: u32,
    /// When it had enough.
    since: u64,
    /// It is in [`Counted::hot`], and in [`Counted::told`].
    is_hot: bool,
    is_told: bool,
    /// What came of it last, of the words that this is known of, the newest last, and of all others.
    fates: Vec<(Box<Words>, Fate)>,
    fate: Fate,
    /// The regions that have words of it.
    built: Vec<Built>,
    /// The words that samples were at, in order, and how many.
    met: Vec<(u16, u16)>,
    /// The words where the vCPUs that were met came into their units, in order, and how many. Whoever was met in a function that a unit
    /// calls counts for that unit as well: better code that begins there goes through the call.
    doors: Vec<(u16, u16)>,
    /// Words in the middle of units where these vCPUs had come back to from a call though there is a region where the unit is entered, or that
    /// begin a loop in the unit. To have a region there takes [another unit](cache::Cache::split_at).
    inner: Vec<(u16, u16)>,
    /// How many of these were in such functions.
    called: u32,
    /// The samples in each piece that later starts aren't told of yet, and how many they are.
    fresh: Vec<(u8, u16)>,
    fresh_all: u32,
}

/// The words of a page that a region has, a bit each, and where that is entered.
struct Built {
    words: Box<Words>,
    entry: (Key, u32),
}

impl Page {
    fn votes(&self) -> u32 {
        self.all.saturating_add(self.called)
    }

    /// Whether it has enough samples, and twice as many as when it was looked at last.
    fn is_due(&self) -> bool {
        self.votes() >= HOT.max(self.seen.saturating_mul(2))
    }

    /// Whether half of its samples are news for later starts, and more than chance.
    fn has_news(&self) -> bool {
        const FEW: u32 = 4;
        self.fresh_all >= FEW && self.fresh_all.saturating_mul(2) >= self.all
    }

    /// What to say of a sample at a word, of a vCPU that came in at `door`: that a region is entered there, or has the word, and still
    /// is there or no longer, or else what came of the page.
    fn fate_at(&self, word: usize, key: &Key, door: Option<u16>) -> Fate {
        if let Some(door) = door.filter(|&door| host::cache().has_region(key, door.into())) {
            let mut words = Vec::new();
            let between = guest::words(key, &mut words).get(usize::from(door)..word);
            let is_call =
                |&word: &u32| matches!(a64::decode(word).flow(), Flow::Call(_) | Flow::CallReg);
            return if between.is_some_and(|words| words.iter().any(is_call)) {
                Fate::Returned
            } else {
                Fate::Shut
            };
        }
        let mut its = (self.built.iter()).filter(|built| built.words.has(word as u32));
        if its
            .clone()
            .any(|built| host::cache().has_region(&built.entry.0, built.entry.1))
        {
            return Fate::Outside;
        }
        if its.next().is_some() {
            return Fate::Dropped;
        }
        if self.all < HOT {
            return Fate::Cold;
        }
        let known = self
            .fates
            .iter()
            .rev()
            .find(|(words, _)| words.has(word as u32));
        known.map_or(self.fate, |&(_, fate)| fate)
    }
}

/// What became of a page, and so of the samples in it. For the log, which says where to look for more.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Fate {
    /// Fewer samples than it takes.
    Cold,
    /// No room to have its way noted.
    Waits,
    /// Its way was asked for, and is not all there yet.
    Asked,
    /// Units are to end where it is entered, first.
    Split,
    /// The way goes through more pages than are noted.
    ManyPages,
    /// It comes back to no word often enough.
    NoLoop,
    /// Its loop is in one quick unit, and entered nowhere.
    OneUnit,
    First,
    Turn,
    Changing,
    Head,
    Nowhere,
    Slower,
    OtherNo,
    Changed,
    Alone,
    Overtaken,
    NoRoom,
    /// There is a region where one was to be entered.
    Known,
    /// Its other code, behind the region that was made.
    Beside,
    /// In the quick unit where a region is entered.
    Shut,
    /// The same, but behind a call: one that is left by a call comes back to the quick unit.
    Returned,
    /// The words of a region, but the vCPU came in elsewhere.
    Outside,
    /// The same, and the region has gone.
    Dropped,
}
const FATES: usize = 24;
const NAMES: [Fate; FATES] = [
    Fate::Cold,
    Fate::Waits,
    Fate::Asked,
    Fate::Split,
    Fate::ManyPages,
    Fate::NoLoop,
    Fate::OneUnit,
    Fate::First,
    Fate::Turn,
    Fate::Changing,
    Fate::Head,
    Fate::Nowhere,
    Fate::Slower,
    Fate::OtherNo,
    Fate::Changed,
    Fate::Alone,
    Fate::Overtaken,
    Fate::NoRoom,
    Fate::Known,
    Fate::Beside,
    Fate::Shut,
    Fate::Returned,
    Fate::Outside,
    Fate::Dropped,
];
/// How many samples of each level, by what was known when they were counted.
static THEN: [[AtomicU64; FATES]; 2] = [const { [const { AtomicU64::new(0) }; FATES] }; 2];
/// The same as one sees them.
struct Then;
impl core::fmt::Display for Then {
    fn fmt(&self, to: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (el, its) in THEN.iter().enumerate() {
            write!(to, " EL{el}:")?;
            for (fate, count) in NAMES.iter().zip(its) {
                match count.load(Relaxed) {
                    0 => {}
                    count => write!(to, " {fate:?} {count}")?,
                }
            }
        }
        Ok(())
    }
}

/// Says what the samples were in, for the end of a test.
pub(crate) fn tell_then() {
    crate::log::log!("regions: samples in quick code by what was known of them:{Then}");
}

static TOLD_AT: AtomicU64 = AtomicU64::new(0);

/// Notes what came of a way through some words of a page. The work's alone.
pub(crate) fn came_to(key: &Key, words: &Words, fate: Fate) {
    /// Of so many ways of a page that is remembered.
    const MOST: usize = 24;
    // SAFETY: the work alone calls this, and `work` holds no page meanwhile.
    let counted = unsafe { &mut *COUNTED.0.get() };
    if let Some(page) = counted.pages.get_mut(key) {
        page.fate = fate;
        if !better::TELLS {
            return;
        }
        if page.fates.len() == MOST {
            page.fates.remove(0);
        }
        page.fates.push((Box::new(words.clone()), fate));
    }
}

/// Something is known of a page that later starts are to know as well. The work's alone.
pub(crate) fn has_news(key: &Key) {
    // SAFETY: as above.
    let counted = unsafe { &mut *COUNTED.0.get() };
    if let Some(page) = counted.pages.get_mut(key)
        && !page.is_told
    {
        page.is_told = true;
        counted.told.push(*key);
    }
}

/// Words of a page, in order, and how many samples.
pub(crate) type Met = Vec<(u16, u16)>;

/// The words of a page that samples were at, those where their vCPUs had come into its units, and those in the middle of units that were as
/// good. The work's alone.
pub(crate) fn met(key: &Key) -> [Met; 3] {
    // SAFETY: as above.
    let counted = unsafe { &*COUNTED.0.get() };
    let page = counted.pages.get(key);
    page.map_or_else(Default::default, |page| {
        [page.met.clone(), page.doors.clone(), page.inner.clone()]
    })
}

/// Notes the words of a region, which is entered at the first one.
pub(crate) fn has_region(pages: &[Key], path: &[u16]) {
    if !better::TELLS {
        return;
    }
    // SAFETY: as above.
    let counted = unsafe { &mut *COUNTED.0.get() };
    let (Some(&first), Some(&entry)) = (pages.first(), path.first()) else {
        return;
    };
    for (number, key) in pages.iter().enumerate() {
        let Some(page) = counted.pages.get_mut(key) else {
            continue;
        };
        let mut words = Box::new(Words::NONE);
        for word in path.iter().map(|word| usize::from(*word)) {
            if word / runtime::PAGE_WORDS == number {
                words.add((word % runtime::PAGE_WORDS) as u32);
            }
        }
        let entry = (first, entry.into());
        page.built
            .retain(|built| host::cache().has_region(&built.entry.0, built.entry.1));
        page.built.push(Built { words, entry });
    }
}

fn tell_fates() {
    // SAFETY: as in `take`.
    let counted = unsafe { &*COUNTED.0.get() };
    let (now, second) = (x86::rdtsc(), start::boot().tsc_hz);
    if !better::TELLS || now < TOLD_AT.load(Relaxed) {
        return;
    }
    let pause = if better::IS_FORCED { 1 } else { 5 };
    TOLD_AT.store(now + pause * second, Relaxed);
    follow::tell();
    let mut words = |key: &Key| {
        let mut words = Vec::new();
        guest::words(key, &mut words);
        words
    };
    let told = calls().told(&mut words, &mut idle::breathe);
    crate::log::log!("calls: {told:?}");
    let mut last = [[0_u64; FATES]; 2];
    let mut pages = [[0_u64; FATES]; 2];
    for (key, page) in &counted.pages {
        idle::breathe();
        let el = usize::from(key.ctx.has(Ctx::EL1));
        let fate = if page.all < HOT {
            Fate::Cold
        } else {
            page.fate
        };
        pages[el][fate as usize] += 1;
        last[el][fate as usize] += u64::from(page.all - page.in_region);
        last[el][Fate::Outside as usize] += u64::from(page.in_region);
    }
    let then = THEN
        .each_ref()
        .map(|its| its.each_ref().map(|count| count.load(Relaxed)));
    let inside = [&better::TOLD.inside, &better::TOLD.inside_el1].map(|count| count.load(Relaxed));
    for el in 0..2 {
        idle::breathe();
        let of = |table: &[[u64; FATES]; 2]| {
            let its: Vec<(Fate, u64)> = NAMES
                .iter()
                .map(|&fate| (fate, table[el][fate as usize]))
                .filter(|one| one.1 > 0)
                .collect();
            its
        };
        let its_inside = if el == 1 {
            inside[1]
        } else {
            inside[0] - inside[1]
        };
        crate::log::log!(
            "fates: at {} ms: EL{el}: inside {its_inside}, by the last fate {:?}, then {:?}, pages {:?}",
            now / (second / 1000),
            of(&last),
            of(&then),
            of(&pages)
        );
    }
    TOLD_AT.store(x86::rdtsc() + pause * second, Relaxed);
}

/// What the work has counted so far. The work's alone.
struct Counted {
    pages: BTreeMap<Key, Box<Page>>,
    /// Those of which nothing was known in this start before their first sample, those that are [due](Page::is_due) and those that
    /// [have news](Page::has_news): each step goes on with one of these, and none goes over all pages.
    new: Vec<Key>,
    hot: Vec<Key>,
    told: Vec<Key>,
}
struct Place(core::cell::UnsafeCell<Counted>);
// SAFETY: only `work` uses it, which one vCPU does at a time.
unsafe impl Sync for Place {}
static COUNTED: Place = Place(core::cell::UnsafeCell::new(Counted {
    pages: BTreeMap::new(),
    new: Vec::new(),
    hot: Vec::new(),
    told: Vec::new(),
}));

struct Known(core::cell::UnsafeCell<Calls>);
// SAFETY: as above.
unsafe impl Sync for Known {}
static CALLS: Known = Known(core::cell::UnsafeCell::new(Calls::new()));

/// Who calls whom. The work's alone, and whoever has it lets go of it before he calls anything here.
pub(crate) fn calls() -> &'static mut Calls {
    // SAFETY: one vCPU at a time does the work, and goes on with it only where it was.
    unsafe { &mut *CALLS.0.get() }
}

/// An interrupt came while the vCPU was in translated code, and at `rip` if it came there, with its return stack at `rsp`.
///
/// # Safety
/// That of [`cache::Cache::origin`].
pub(crate) unsafe fn interrupted(rip: Option<u64>, rsp: u64) {
    if !better::is_on() {
        return;
    }
    let mine = &ALL[percpu::me().number as usize];
    let (now, second) = (x86::rdtsc(), start::boot().tsc_hz);
    if let Some(late) = now.checked_sub(mine.due.get()) {
        let rip = rip.filter(|_| better::IS_FORCED || late < second / LATE);
        // SAFETY: the caller's word.
        let origin = rip.and_then(|rip| unsafe { host::cache().origin(rip) });
        if let Some(origin) = origin {
            // What runs in better code already is not looked at once more.
            if origin.region.is_some() {
                better::TOLD.inside.fetch_add(1, Relaxed);
                if origin.key.ctx.has(Ctx::EL1) {
                    better::TOLD.inside_el1.fetch_add(1, Relaxed);
                }
            } else {
                better::TOLD.quick.fetch_add(1, Relaxed);
                let el1 = origin.key.ctx.has(Ctx::EL1);
                let el = if el1 { El::El1 } else { El::El0 };
                let call = vcpus::pair(percpu::me().number, el, rsp, 0);
                write(Sample {
                    key: origin.key,
                    word: (origin.pc - origin.key.va_page) as usize / 4,
                    // It came there, or there would be no origin.
                    host: rip.unwrap_or(0),
                    call: call.unwrap_or_default(),
                });
            }
        }
        mine.due.set(next(now, second));
        better::tell(now, second);
    }
    rest::deadline_by(&patience::Own, mine.due.get());
}

/// Whether a vCPU that has just been met, and so has something to do, is to do some of the [`work`] itself: once in so many samples.
/// With 200 us at a time that is 2 % of the time in which vCPUs run ARM code, and none if some vCPU rests now and then, as there is
/// no work left then.
pub(crate) fn lends() -> bool {
    const ONCE_IN: u64 = 4;
    let mine = &ALL[percpu::me().number as usize];
    let is_new = mine.lent.get() != mine.written.load(Relaxed);
    if !is_new || !has_work() || !better::has_room() {
        return false;
    }
    mine.lent.set(mine.written.load(Relaxed));
    mine.lent.get().is_multiple_of(ONCE_IN)
}

/// Whether this vCPU's next sample is.
pub(crate) fn is_due() -> bool {
    let due = ALL[percpu::me().number as usize].due.get();
    due != 0 && x86::rdtsc() >= due
}

fn next(now: u64, second: u64) -> u64 {
    // Half of it to one and a half.
    let part = now.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54;
    now + second / PERIOD * (512 + part) / 1024
}

/// This vCPU begins with an ARM system. Where there is none, the timer is its test's alone.
pub(crate) fn begin() {
    let mine = &ALL[percpu::me().number as usize];
    if better::is_on() && mine.due.get() == 0 {
        mine.due.set(1);
    }
    go_on();
}

/// This vCPU has work again. While it had none, the timer was the ARM system's alone, and so it has stayed: to set it is a way out
/// of the machine, and there are more ends of rests than anybody wants samples.
pub(crate) fn go_on() {
    let mine = &ALL[percpu::me().number as usize];
    let (now, second) = (x86::rdtsc(), start::boot().tsc_hz);
    if mine.due.get() != 0 && now.saturating_sub(mine.due.get()) > second / SELDOM {
        mine.due.set(next(now, second));
        rest::deadline_by(&patience::Own, mine.due.get());
    }
}

/// Leaves a sample of this vCPU's for whoever counts it.
pub(crate) fn write(sample: Sample) {
    let mine = &ALL[percpu::me().number as usize];
    let written = mine.written.load(Relaxed);
    let place = &mine.ring[(written % ROOM) as usize];
    for (word, value) in place.iter().zip(sample.pack()) {
        word.store(value, Relaxed);
    }
    mine.written.store(written + 1, Release);
    if waiting(mine) >= ENOUGH && !has_work() {
        HAS_WORK.store(true, Relaxed);
        own::call();
    }
}

/// How many samples of this vCPU's aren't counted yet.
#[cfg(feature = "selftest")]
pub(crate) fn waits() -> u64 {
    waiting(&ALL[percpu::me().number as usize])
}

/// How many of a page have been, for a test in which no vCPU works now.
#[cfg(feature = "selftest")]
pub(crate) fn counted(key: &Key) -> u64 {
    // SAFETY: `work` isn't on, by the test.
    let counted = unsafe { &*COUNTED.0.get() };
    counted.pages.get(key).map_or(0, |page| page.all.into())
}

fn waiting(of: &Samples) -> u64 {
    of.written.load(Acquire) - of.counted.load(Relaxed)
}

/// Some vCPU has [`ENOUGH`]. All look here before they sleep, and it is written seldom.
static HAS_WORK: AtomicBool = AtomicBool::new(false);

/// Whether there is something to [`work`] at.
pub(crate) fn has_work() -> bool {
    HAS_WORK.load(Relaxed)
}

/// One step: counts the samples that wait, and then goes on with what is due by them, at most one page of better code. On the stack of
/// [`idle`] alone.
pub(crate) fn work() {
    take();
    // The caches have a better use for what is left, and what is hot now will be met again.
    if !better::has_room() {
        forget();
    }
    let mut did = false;
    if better::is_on() {
        did = look();
        did |= better::place_later();
        did |= keep();
        did |= ask();
        // Behind the others, which take little: what is asked meanwhile has its answer sooner, and later starts know what this one knew
        // though it never has time for all.
        did |= follow::go_on();
    }
    tell_fates();
    if did {
        return;
    }
    // Not before: whoever is without work goes on with this only as long as there is some. One that has just written enough and
    // saw that there was some says so with its next sample, some milliseconds later. The monitor's own vCPU sleeps as long.
    HAS_WORK.store(false, Relaxed);
    if ALL.iter().any(|of| waiting(of) >= ENOUGH) {
        HAS_WORK.store(true, Relaxed);
    }
}

/// Samples that others were written over before they were counted.
static LOST: AtomicU64 = AtomicU64::new(0);

/// How many there were, with those that nobody has looked for yet.
pub(crate) fn lost() -> u64 {
    let more = ALL.iter().map(|of| waiting(of).saturating_sub(ROOM));
    LOST.load(Relaxed) + more.sum::<u64>()
}

/// Counts the samples that wait. Whatever takes long calls it now and then, as there is room for 2.5 s of a vCPU: no page is held here
/// meanwhile, and nothing of [`calls`].
pub(crate) fn take() {
    // SAFETY: one vCPU at a time does this, and goes on with it only where it was.
    let counted = unsafe { &mut *COUNTED.0.get() };
    for of in &ALL {
        let mut n = of.counted.load(Relaxed);
        loop {
            let written = of.written.load(Acquire);
            let first = written.saturating_sub(ROOM);
            if first > n {
                LOST.fetch_add(first - n, Relaxed);
                n = first;
            }
            if n >= written {
                break;
            }
            idle::breathe();
            let place = &of.ring[(n % ROOM) as usize];
            let sample = place.each_ref().map(|word| word.load(Relaxed));
            fence(Acquire);
            // Its vCPU goes on meanwhile, and may be writing the next one over this.
            if of.written.load(Relaxed) < n + ROOM {
                count(counted, Sample::unpack(sample));
            } else {
                LOST.fetch_add(1, Relaxed);
            }
            n += 1;
            of.counted.store(n, Relaxed);
        }
    }
}

/// Looks what earlier starts knew of the pages that had their first sample in this one.
fn look() -> bool {
    // SAFETY: as in `take`.
    let counted = unsafe { &mut *COUNTED.0.get() };
    let Some(key) = counted.new.pop() else {
        return false;
    };
    follow::look_at(&key, &mut |key, words, entry| {
        let entry = (*key, entry);
        if better::TELLS {
            page_of(counted, key).built.push(Built { words, entry });
        }
    });
    true
}

/// Asks where the vCPUs go that come to the page with the most samples, of those that are due.
fn ask() -> bool {
    // SAFETY: as in `take`.
    let counted = unsafe { &mut *COUNTED.0.get() };
    let votes = |key: &Key| counted.pages.get(key).map_or(0, |page| page.votes());
    let most = (0..counted.hot.len()).max_by_key(|&at| votes(&counted.hot[at]));
    let Some(key) = most.map(|at| counted.hot.swap_remove(at)) else {
        return false;
    };
    if let Some(page) = counted.pages.get_mut(&key) {
        page.is_hot = false;
        if better::has_room() {
            page.seen = page.votes();
            page.fate = Fate::Asked;
            follow::ask(&key, page.since, page.seen);
        }
    }
    true
}

/// Gives back the memory of all that is known here of what runs often. Only what comes of the pages that are asked is still taken.
fn forget() {
    // SAFETY: as in `work`, which has nothing of it yet.
    let counted = unsafe { &mut *COUNTED.0.get() };
    counted.pages.clear();
    for list in [&mut counted.new, &mut counted.hot, &mut counted.told] {
        list.clear();
    }
    *calls() = Calls::new();
    follow::forget();
    better::forget();
}

fn page_of<'a>(counted: &'a mut Counted, key: &Key) -> &'a mut Page {
    let none = || {
        Box::new(Page {
            in_region: 0,
            all: 0,
            seen: 0,
            since: 0,
            is_hot: false,
            is_told: false,
            fates: Vec::new(),
            fate: Fate::Waits,
            built: Vec::new(),
            met: Vec::new(),
            doors: Vec::new(),
            inner: Vec::new(),
            called: 0,
            fresh: Vec::new(),
            fresh_all: 0,
        })
    };
    match counted.pages.entry(*key) {
        Entry::Occupied(its) => its.into_mut(),
        Entry::Vacant(its) => {
            counted.new.push(*key);
            its.insert(none())
        }
    }
}

/// Has later starts know where the samples of a page were, of one that has news.
fn keep() -> bool {
    // SAFETY: as in `take`.
    let counted = unsafe { &mut *COUNTED.0.get() };
    let Some(key) = counted.told.pop() else {
        return false;
    };
    if let Some(page) = counted.pages.get_mut(&key) {
        page.is_told = false;
        let mut samples = [0; PIECES];
        for (piece, count) in page.fresh.drain(..) {
            samples[usize::from(piece)] = count;
        }
        page.fresh_all = 0;
        follow::keep(&key, &samples);
    }
    true
}

/// One more of a word.
fn add(to: &mut Met, word: u16) {
    match to.binary_search_by_key(&word, |its| its.0) {
        Ok(at) => to[at].1 = to[at].1.saturating_add(1),
        Err(at) => to.insert(at, (word, 1)),
    }
}

/// The last word in front of one in a unit where a region would have caught whoever ran there, but for the unit's own entry `door`: the head
/// of the loop that it is in, or if there is a region at the entry the word behind a call. `None`: there is none.
///
/// It goes by the words as they stand, and may be wrong about what is in the unit.
fn inner(key: &Key, door: u16, word: u16) -> Option<u16> {
    /// So far behind the word is looked for the branch of its loop.
    const NEAR: u16 = 256;
    let flow = |word: u16| guest::word(key, word).map(|word| a64::decode(word).flow());
    let is_call = |word: &u16| matches!(flow(*word), Some(Flow::Call(_) | Flow::CallReg));
    let call = (door..word).rev().find(is_call).map(|call| call + 1);
    let to = |at: u16| match flow(at) {
        Some(Flow::Jump(bytes) | Flow::Cond(bytes)) if bytes <= 0 => {
            u16::try_from(i64::from(at) + bytes / 4).ok()
        }
        _ => None,
    };
    let end = word.saturating_add(NEAR).min(runtime::PAGE_WORDS as u16);
    let heads = (word..end).filter_map(to);
    let head = heads.filter(|head| (door..=word).contains(head)).max();
    let has_region = || host::cache().has_region(key, door.into());
    if head.is_some() || call.is_some() && has_region() {
        head.max(call)
    } else {
        None
    }
}

fn count(counted: &mut Counted, sample: Sample) {
    let Sample {
        key,
        word,
        host,
        call,
    } = sample;
    if counted.pages.len() >= PAGES && !counted.pages.contains_key(&key) {
        return;
    }
    // Numbers that are 0 are none, and a test that has no cache writes such samples.
    if call != [0; 2]
        && let Some((page, at)) = host::cache().call(call)
        && let Some(is) = guest::word(&page, at)
    {
        let call = Site {
            key: page,
            word: at,
        };
        let is_at = Site {
            key,
            word: word as u16,
        };
        calls().met(is_at, call, is, &mut idle::breathe);
        // The byte in front of where the call comes back to is the call's.
        if let Some((caller, door)) = host::cache().entered(sample.call[0] - 1) {
            let inner = inner(&caller, door, at);
            let page = page_of(counted, &caller);
            add(&mut page.doors, door);
            if let Some(inner) = inner {
                add(&mut page.inner, inner);
            }
            page.called = page.called.saturating_add(1);
            if page.since == 0 {
                page.since = x86::rdtsc();
            }
            if !page.is_hot && page.is_due() {
                page.is_hot = true;
                counted.hot.push(caller);
            }
        }
    }
    let page = page_of(counted, &key);
    page.all = page.all.saturating_add(1);
    if page.all == HOT {
        page.since = x86::rdtsc();
    }
    add(&mut page.met, word as u16);
    // The unit may have gone since, or another be there.
    let door = (host != 0).then(|| host::cache().entered(host)).flatten();
    let door = door.filter(|its| its.0 == key);
    let door = door.map(|(_, door)| door);
    if let Some(door) = door {
        add(&mut page.doors, door);
        if let Some(inner) = inner(&key, door, word as u16) {
            add(&mut page.inner, inner);
        }
    }
    let piece = (word / PIECE) as u8;
    match page.fresh.iter_mut().find(|its| its.0 == piece) {
        Some(its) => its.1 = its.1.saturating_add(1),
        None => page.fresh.push((piece, 1)),
    }
    page.fresh_all += 1;
    if better::TELLS {
        let fate = page.fate_at(word, &key, door);
        if let Fate::Shut | Fate::Returned | Fate::Outside | Fate::Dropped = fate {
            page.in_region += 1;
        }
        THEN[usize::from(key.ctx.has(Ctx::EL1))][fate as usize].fetch_add(1, Relaxed);
    }
    let [is_hot, is_told] = [
        !page.is_hot && page.is_due(),
        !page.is_told && page.has_news(),
    ];
    page.is_hot |= is_hot;
    page.is_told |= is_told;
    if is_hot {
        counted.hot.push(key);
    }
    if is_told {
        counted.told.push(key);
    }
}
