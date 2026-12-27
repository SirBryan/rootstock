//! The translation file while a machine runs: what it had at the start, and what is translated now, on
//! its way there.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::{self, Vec};
use core::array::from_fn;
use core::cmp::Reverse;
use core::mem::{replace, take};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use regret::{Again, Bound};
use unit::{Ctx, Words};

use super::{Batch, File, Identity, Kind, PROFILES, PageDigest, Profile, Store};
use crate::Image;
use crate::image::block;
use crate::lock::Lock;

/// Where batches go.
pub trait Sink: File {
    /// Whether the batch before is written, or given up, so that the next one may come.
    fn ready(&self) -> bool;

    /// Appends a batch, at the next multiple of [`super::ALIGN`]. Whether that worked, nobody asks.
    fn append(&self, batch: Vec<u8>);

    /// Whether there is memory to spare. If not, nothing stays at hand and nothing new goes to the file.
    fn room(&self) -> bool {
        true
    }
}

/// The bytes of a batch. With what one more record adds it stays below a power of two, as the monitor's heap has only such
/// blocks.
const BATCH: usize = 7 << 17;
/// The bytes that go at once: they take a vCPU a fraction of a millisecond, which is how long an interrupt, or the program that needs
/// another unit, may have to wait for it. Fewer would waste more of the file, as a batch ends at a multiple of [`ALIGN`](super::ALIGN).
const PIECE: usize = 1 << 16;
/// So many pages that have to go are freed at once, by a vCPU that has something to do, and by one that hasn't. A page has some
/// twenty units, each a piece of memory, so that takes microseconds, and a tenth of a millisecond.
const FREED: usize = 4;
const FREED_AT_REST: usize = 64;
/// The two kinds of batches: of units, and of what is known of pages.
const UNITS: usize = 0;
const KNOWN: usize = 1;
/// Units for one word of a page, each made from other words. The digest does not tell them apart if the ARM
/// system had written to the page and code of it ran before the `IC`.
const FOR_A_WORD: usize = 4;

/// The most bytes of memory for each thing that is kept, as blocks of the monitor's heap.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    /// Units at hand. The page that was asked for longest ago goes first. One page takes half of it at most.
    pub at_hand: usize,
    /// Units on their way to the file, 0 if none is ever to go there. Half of it is held back, so that what a run makes of a
    /// page is not strewn over the file: that half is what a crash can cost, if no vCPU [rests](Kept::rest). The other is for
    /// what comes while a batch is written, and what comes then without room is not kept.
    pub waiting: usize,
    /// Which units this run has added to the file. One that is forgotten, and made again after it is no longer at hand, is
    /// added again.
    pub added: usize,
    /// Which pages the file had at the start. If they don't fit, the rest count as not in it, and the file begins anew: see
    /// [`Store`].
    pub index: usize,
    /// What is known of pages, at hand.
    pub profiles: usize,
}

impl Room {
    /// Shares of `bytes`.
    #[must_use]
    pub const fn of(bytes: usize) -> Room {
        Room {
            at_hand: bytes / 2 - bytes / 32,
            waiting: bytes / 8,
            added: bytes / 4,
            index: bytes / 8,
            profiles: bytes / 32,
        }
    }
}

/// Units of an earlier start, and the new ones for the next. All vCPUs share one.
pub struct Kept<'a> {
    file: &'a dyn Sink,
    identity: Identity,
    store: Store,
    /// [`Room::at_hand`].
    at_hand: usize,
    /// So many bytes on their way to the file stay here: [`Room::waiting`].
    held: usize,
    /// The file is to begin anew with what this run adds, and gets what this run uses of the old once more.
    renews: bool,
    /// Before it, a vCPU that [rests](Kept::rest) finds nothing to hand over.
    next_rest: AtomicU64,
    new: Lock<New>,
    /// What had to go of [`New::at_hand`] and [`New::added`].
    going: Going<Place>,
    forgotten: Going<Made>,
    unknown: Going<Profile>,
}

/// Lists for pages that had to go. A half has thousands, and to free them all takes a vCPU some 10 milliseconds, so whoever
/// comes by frees a few.
struct Going<T> {
    any: AtomicBool,
    lists: Lock<Vec<Half<T>>>,
}

impl<T> Going<T> {
    const fn new() -> Going<T> {
        Going {
            any: AtomicBool::new(false),
            lists: Lock::new(Vec::new()),
        }
    }

    /// Takes what somebody finds that is to go. To be asked for before the lock is taken under which it is found.
    const fn gone(&self) -> Gone<'_, T> {
        Gone {
            lists: Vec::new(),
            to: self,
        }
    }

    /// Frees those of some `most` pages. Whether there were any.
    fn free(&self, most: usize) -> bool {
        if !self.any.load(Ordering::Relaxed) {
            return false;
        }
        let mut some = Vec::with_capacity(most);
        let mut lists = self.lists.lock();
        while some.len() < most
            && let Some(half) = lists.last_mut()
        {
            match half.pop_first() {
                Some(page) => some.push(page),
                None => drop(lists.pop()),
            }
        }
        self.any.store(!lists.is_empty(), Ordering::Relaxed);
        drop(lists);
        !some.is_empty()
    }

    /// Frees them all, as memory is short.
    fn free_all(&self) {
        let mut lists = self.lists.lock();
        let all = take(&mut *lists);
        self.any.store(false, Ordering::Relaxed);
        drop(lists);
        drop(all);
    }
}

/// What a vCPU has found that is to go.
struct Gone<'a, T> {
    lists: Vec<Half<T>>,
    to: &'a Going<T>,
}

impl<T> Drop for Gone<'_, T> {
    fn drop(&mut self) {
        self.lists.retain(|half| !half.is_empty());
        if !self.lists.is_empty() {
            let mut lists = self.to.lists.lock();
            lists.append(&mut self.lists);
            self.to.any.store(true, Ordering::Relaxed);
        }
        self.to.free(FREED);
    }
}

/// What came of the units that were asked for, since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Those that were here, made in an earlier run or in this one.
    pub found: u64,
    /// Those that were not, and were made.
    pub made: u64,
    /// Of the latter, those that this run had before: they had to go, or another vCPU made them just then. `None` if there is no
    /// file: then nobody notes what this run has made. A monitor that counts says it by `regret`.
    pub again: Option<u64>,
    /// Of `made`, those that did not go to the file: too many waited, there was no memory for them, or there
    /// were enough for the word, or the file has more of the page than may be at hand.
    pub lost: u64,
    /// How often a page was read from the file.
    pub pages: u64,
    /// How often it was forgotten what this run had added to the file for a page, as that was too much for all.
    pub forgotten: u64,
    /// The bytes that the units at hand take, and those that say what this run has added: no more than these.
    pub at_hand: u64,
    pub added: u64,
}

struct New {
    /// What is on its way to the file: units, and what is known of pages.
    batch: Batch,
    known: Batch,
    /// For the units that this run has added to the file: the words they can be entered at, and what they were made from,
    /// sorted. One that is made again would go to the file each time. What the file had at the start is not here, as a
    /// page that is asked for again is read again: but for the words that [`Kept::outdate`] was told of, each with [`OLD`].
    added: Halves<Made>,
    /// That of the next record: [`Place::age`].
    age: u32,
    /// What was there of `batch` and `known` by their ages at the last mark but one, and at the last with its time: [`Kept::rest`].
    old: [u64; 2],
    mark: (u64, [u64; 2]),
    /// A vCPU is handing a batch over.
    leaving: bool,
    /// The next batch is the one that the file begins anew with: of units, and of what is known.
    begins: [bool; 2],
    /// The pages whose units go to the file once more. They are not in `added`, as they are read from the file like all others,
    /// each time that they are asked for and not at hand.
    again: BTreeSet<Page>,
    /// The units read from the file, and those made in this run.
    at_hand: Halves<Place>,
    /// What is known of pages, by the file or by this run. An empty list: nothing.
    profiles: Halves<Profile>,
    /// Pages of which the file has more than may be at hand. It gets nothing more for them: what is not at hand would be
    /// added again at every start.
    partly: BTreeSet<Page>,
    most_waiting: usize,
    tally: Tally,
}

type Page = (PageDigest, Ctx);
type Half<T> = BTreeMap<Page, Vec<T>>;

/// Lists for pages: of those asked for lately, and before that. When the first half is full, the other goes, and it becomes
/// the other.
struct Halves<T> {
    of: [Half<T>; 2],
    /// The bytes that the first half takes, and those that the other took when it was the first.
    bytes: usize,
    before: usize,
    /// How many both may take.
    most: usize,
    /// The pages that have gone as there was too much.
    gone: u64,
    bound: Bound,
}

/// Something in a list of a page, for an entry of a unit.
trait OfEntry {
    fn made(&self) -> Made;
}

impl OfEntry for Place {
    fn made(&self) -> Made {
        self.made
    }
}

impl OfEntry for Made {
    fn made(&self) -> Made {
        *self
    }
}

/// A page has one.
impl OfEntry for Profile {
    fn made(&self) -> Made {
        (0, 0)
    }
}

/// A hash of an entry of a unit of a page.
fn named((page, ctx): &Page, (word, made): Made) -> u64 {
    let entry = u64::from(word) << 32 | u64::from(made);
    regret::hash(&[page.0, ctx.0.into(), entry])
}

/// What a page takes in a tree, whose nodes may be half empty.
const NODE: usize = 128;

impl<T: OfEntry> Halves<T> {
    const fn new(bound: Bound, most: usize) -> Halves<T> {
        Halves {
            of: [BTreeMap::new(), BTreeMap::new()],
            bytes: 0,
            before: 0,
            most,
            gone: 0,
            bound,
        }
    }

    /// Tells what goes, if that is counted.
    fn tell<'a>(&self, pages: impl IntoIterator<Item = (&'a Page, &'a Vec<T>)>)
    where
        T: 'a,
    {
        if !regret::ON {
            return;
        }
        for (page, list) in pages {
            for its in list {
                regret::thrown(self.bound, named(page, its.made()));
            }
        }
    }

    /// The list of a page, which it now has been asked for lately. What had to go is put in `gone`, for the caller to drop
    /// when it no longer has the lock. `size` tells the bytes of a list; if it can't, that goes, and so does one that is
    /// too large for a half by itself.
    fn get(
        &mut self,
        page: &Page,
        size: impl Fn(&[T]) -> Option<usize>,
        gone: &mut Vec<Half<T>>,
    ) -> Option<&mut Vec<T>> {
        if let Some((page, list)) = self.of[1].remove_entry(page) {
            let size = size(&list)?;
            if size > self.most / 2 {
                self.gone += 1;
                self.tell([(&page, &list)]);
                gone.push(BTreeMap::from([(page, list)]));
                return None;
            }
            self.grow(size, gone);
            self.of[0].insert(page, list);
        }
        self.of[0].get_mut(page)
    }

    /// Makes room for that many bytes more in the first half.
    fn grow(&mut self, bytes: usize, gone: &mut Vec<Half<T>>) {
        self.bytes += bytes;
        regret::filled(
            self.bound,
            (self.bytes + self.before) as u64,
            self.most as u64,
        );
        if self.bytes > self.most / 2 {
            self.tell(&self.of[1]);
            self.before = self.bytes - bytes;
            self.bytes = bytes;
            let [lately, before] = &mut self.of;
            self.gone += before.len() as u64;
            gone.push(replace(before, take(lately)));
        }
    }

    /// Has all go.
    fn clear(&mut self, gone: &mut Vec<Half<T>>) {
        self.tell(self.of.iter().flatten());
        (self.bytes, self.before) = (0, 0);
        gone.extend(self.of.each_mut().map(take));
    }
}

/// A word of an entry, and the number for the words a unit was made from.
type Made = (u16, u32);

/// Where a unit is. A page's are sorted by the word, with a place for each entry, and those for one word have
/// the newest first: it was made because the others did not do. But first of all is the one that was made with more care.
#[derive(Clone)]
struct Place {
    made: Made,
    /// Of two, the one made later has more.
    age: u32,
    /// It was made with more care, and comes before those that weren't. A word has one at most.
    optimized: bool,
    unit: Image,
}

/// Stands for what a unit was made from: those of the file are of no use that were made from this word.
const OLD: u32 = 0;

/// The age of the first unit that this run makes. Those of the file have less.
const NEW: u32 = 1 << 31;

/// What there is of a page: [`Kept::all`].
pub struct All(vec::IntoIter<Image>);

impl All {
    /// The next few that are made from these words of the page. None: that was all.
    pub fn some(&mut self, words: &[u32]) -> Vec<Image> {
        /// So many, or so many bytes, are for one taking of the cache's lock.
        const UNITS: usize = 32;
        const BYTES: usize = 128 << 10;
        let mut bytes = 0;
        let mut units = Vec::with_capacity(UNITS.min(self.0.len()));
        while units.len() < UNITS
            && bytes < BYTES
            && let Some(unit) = self.0.next()
        {
            if unit.is_of(words) {
                bytes += unit.bytes().len();
                units.push(unit);
            }
        }
        units
    }
}

/// Those for one word.
type Found = [Option<Place>; FOR_A_WORD + 1];

impl New {
    /// The places of a page. None: the file is to be read for it first.
    fn places(&mut self, page: &Page, gone: &mut Vec<Half<Place>>) -> Option<&mut Vec<Place>> {
        self.at_hand.get(page, taken, gone)
    }

    fn find(&mut self, page: &Page, word: u16, gone: &mut Vec<Half<Place>>) -> Option<Found> {
        let places = self.places(page, gone)?;
        let mut places = places[places.partition_point(|place| place.made.0 < word)..].iter();
        Some(from_fn(|_| {
            places.next().filter(|place| place.made.0 == word).cloned()
        }))
    }

    /// Notes what is known of a page, or that nothing is.
    fn know(&mut self, page: &Page, profile: Option<Profile>, gone: &mut Vec<Half<Profile>>) {
        let list: Vec<Profile> = profile.into_iter().collect();
        let bytes = profiles_size(&list).unwrap_or(0);
        // What was there counts until its half goes.
        self.profiles.of[1].remove(page);
        self.profiles.grow(bytes, gone);
        self.profiles.of[0].insert(*page, list);
    }

    /// [`UNITS`], or [`KNOWN`].
    fn batch_of(&mut self, which: usize) -> &mut Batch {
        if which == UNITS {
            &mut self.batch
        } else {
            &mut self.known
        }
    }

    /// Has the units of a page that the file had go there once more, as it begins anew. If there is no room for them, it is tried
    /// again when the page is read again, or they are made again at the next start.
    fn add_again(&mut self, page: &Page, places: &[Place]) {
        if self.batch.size() >= self.most_waiting || !self.again.insert(*page) {
            return;
        }
        let mut places: Vec<&Place> = places.iter().collect();
        // The newest last, as they were added.
        places.sort_by_key(|place| place.age);
        places.dedup_by_key(|place| place.age);
        for place in places {
            if place.optimized {
                self.batch.add_optimized(page.0, page.1, &place.unit);
            } else {
                self.batch.add(page.0, page.1, &place.unit);
            }
        }
    }
}

impl<'a> Kept<'a> {
    /// Reads the file's indexes.
    #[must_use]
    pub fn open(file: &'a dyn Sink, identity: Identity, room: Room) -> Kept<'a> {
        let store = Store::open(file, &identity, room.index);
        let renews = !store.is_whole();
        Kept {
            file,
            store,
            identity,
            at_hand: room.at_hand,
            held: BATCH.max(room.waiting / 2),
            renews,
            next_rest: AtomicU64::new(0),
            new: Lock::new(New {
                batch: Batch::default(),
                known: Batch::default(),
                added: Halves::new(Bound::Added, room.added),
                age: NEW,
                old: [0; 2],
                mark: (0, [0; 2]),
                leaving: false,
                begins: [renews; 2],
                again: BTreeSet::new(),
                at_hand: Halves::new(Bound::AtHand, room.at_hand),
                profiles: Halves::new(Bound::Profiles, room.profiles),
                partly: BTreeSet::new(),
                most_waiting: room.waiting,
                tally: Tally {
                    again: (room.waiting != 0).then_some(0),
                    ..Tally::default()
                },
            }),
            going: Going::new(),
            forgotten: Going::new(),
            unknown: Going::new(),
        }
    }

    /// What came of it so far.
    #[must_use]
    pub fn tally(&self) -> Tally {
        let new = self.new.lock();
        Tally {
            forgotten: new.added.gone,
            at_hand: (new.at_hand.bytes + new.at_hand.before) as u64,
            added: (new.added.bytes + new.added.before) as u64,
            ..new.tally
        }
    }

    /// A unit with an entry at `word` of this page, made from these very words of it, in this run or in
    /// an earlier one: the one that was made with more care, if there is one.
    pub fn unit(&self, page: PageDigest, ctx: Ctx, word: u32, words: &[u32]) -> Option<Image> {
        let (key, short) = ((page, ctx), u16::try_from(word).ok()?);
        let mut gone = self.going.gone();
        let mut found = self.new.lock().find(&key, short, &mut gone.lists);
        if found.is_none() {
            self.read(key);
            found = self.new.lock().find(&key, short, &mut gone.lists);
        }
        let mut old = None;
        let mut places = found?.into_iter().flatten();
        let place = places.find(|place| {
            let is_right = place.unit.is_of(words);
            if place.optimized && !is_right {
                old = Some(place.unit.clone());
            }
            is_right
        });
        let mut new = self.new.lock();
        if let Some(old) = old
            && let Some(places) = new.places(&key, &mut gone.lists)
        {
            // It costs a comparison each time, and has more words than others that may have changed.
            places.retain(|place| !place.unit.is(&old));
        }
        let place = place?;
        new.tally.found += 1;
        Some(place.unit)
    }

    /// What earlier runs of a page have shown, in this start or before it. It reads the file only if the page's units aren't at hand
    /// either.
    pub fn profile(&self, page: PageDigest, ctx: Ctx) -> Option<Profile> {
        let (key, mut gone) = ((page, ctx), self.unknown.gone());
        let known = |new: &mut New, gone: &mut Vec<_>| {
            let list = new.profiles.get(&key, profiles_size, gone)?;
            Some(list.first().cloned())
        };
        if let Some(known) = known(&mut self.new.lock(), &mut gone.lists) {
            return known;
        }
        let profile = self.read_profile(&key);
        let mut new = self.new.lock();
        // Another vCPU may have been quicker.
        known(&mut new, &mut gone.lists).unwrap_or_else(|| {
            new.know(&key, profile.clone(), &mut gone.lists);
            profile
        })
    }

    /// Keeps what is known of a page now, in place of what was: it is for whoever writes it to put both together. It leaves for the
    /// file as units do.
    pub fn profiled(&self, page: PageDigest, ctx: Ctx, profile: &Profile) {
        let (key, mut gone) = ((page, ctx), self.unknown.gone());
        if !self.has_room() {
            return;
        }
        let mut new = self.new.lock();
        new.know(&key, Some(profile.clone()), &mut gone.lists);
        // They are small, and few pages have one that changes much.
        if new.known.size() < new.most_waiting / 4 {
            new.known.add_profile(page, ctx, profile.clone());
        }
    }

    fn read_profile(&self, key: &Page) -> Option<Profile> {
        let last = self.store.of_page(*key).last();
        let record = last.filter(|record| record.is_profile())?;
        Profile::new(&self.store.read(self.file, record)?)
    }

    /// Adds to `to` the words of a page that units of it can be entered at, of this run or an earlier one.
    pub fn known(&self, page: PageDigest, ctx: Ctx, to: &mut Words) {
        let (key, mut gone) = ((page, ctx), self.going.gone());
        let mut new = self.new.lock();
        if new.places(&key, &mut gone.lists).is_none() {
            drop(new);
            self.read(key);
            new = self.new.lock();
        }
        if let Some(places) = new.places(&key, &mut gone.lists) {
            places.iter().for_each(|place| to.add(place.made.0.into()));
        }
    }

    /// The units of a page that this run has made, but `one`, and but for those that have a newer one at each of their entries. The
    /// newest come first. Those of the file aren't among them: there, what was made at about the same time is one unit already, and
    /// another of the page is often for a program that nobody starts today.
    pub fn all(&self, page: PageDigest, ctx: Ctx, one: Option<&Image>) -> All {
        let key = (page, ctx);
        let mut gone = self.going.gone();
        if self.new.lock().places(&key, &mut gone.lists).is_none() {
            self.read(key);
        }
        let mut firsts: Vec<Place> = Vec::new();
        {
            let mut new = self.new.lock();
            let places = new
                .places(&key, &mut gone.lists)
                .map_or(&[][..], |places| places);
            // Mostly the file has them all.
            let is_some = places.iter().any(|place| place.age >= NEW);
            let places = if is_some { places } else { &[] };
            let words = places.chunk_by(|a, b| a.made.0 == b.made.0);
            if firsts.try_reserve_exact(words.clone().count()).is_ok() {
                let first = words.filter_map(|word| word.first());
                firsts.extend(first.filter(|place| place.age >= NEW).cloned());
            }
        }
        firsts.sort_unstable_by_key(|place| Reverse(place.age));
        firsts.dedup_by_key(|place| place.age);
        let mut units: Vec<Image> = firsts.into_iter().map(|place| place.unit).collect();
        units.retain(|unit| one.is_none_or(|one| !unit.is(one)));
        All(units.into_iter())
    }

    /// Whether there is memory for what is allocated for a moment. If not, the units at hand go first, which can be
    /// had again: ask before something is made, as it can't be refused then.
    #[must_use]
    pub fn has_room(&self) -> bool {
        self.file.room() || {
            let mut gone = self.going.gone();
            self.new.lock().at_hand.clear(&mut gone.lists);
            drop(gone);
            self.going.free_all();
            self.unknown.free_all();
            self.forgotten.free_all();
            self.file.room()
        }
    }

    /// Has the units of a page at hand that the file has: none, if there is no memory for them, and the newest, if there
    /// are too many.
    fn read(&self, key: (PageDigest, Ctx)) {
        let (mut gone, mut unknown) = (self.going.gone(), self.unknown.gone());
        let places = self.places(&key);
        let profile = self.read_profile(&key);
        let counted = places.and_then(|(places, all)| Some((taken(&places)?, places, all)));
        let (bytes, mut places, all) = match counted {
            Some((bytes, ..)) if bytes > self.at_hand / 2 => (0, Vec::new(), false),
            counted => counted.unwrap_or((0, Vec::new(), true)),
        };
        let renews = self.renews && self.file.room();
        let mut new = self.new.lock();
        for added in new.added.of.iter().filter_map(|half| half.get(&key)) {
            for &(old, _) in added.iter().filter(|made| made.1 == OLD) {
                places.retain(|place| !place.unit.uses(old.into()));
            }
        }
        // Another vCPU may have done the same, and added to it.
        if new.places(&key, &mut gone.lists).is_none() {
            if !all {
                new.partly.insert(key);
            }
            new.at_hand.grow(bytes, &mut gone.lists);
            new.tally.pages += u64::from(!places.is_empty());
            if renews {
                new.add_again(&key, &places);
            }
            new.at_hand.of[0].insert(key, places);
        }
        let known = new
            .profiles
            .get(&key, profiles_size, &mut unknown.lists)
            .is_some();
        if !known {
            if let Some(profile) = profile.as_ref().filter(|_| renews) {
                new.known.add_profile(key.0, key.1, profile.clone());
            }
            new.know(&key, profile, &mut unknown.lists);
        }
        drop(new);
        if renews {
            self.hand_over(UNITS, self.held, u64::MAX, PIECE);
        }
    }

    /// Where the units of a page are that the file has, and whether that is all of them. `None`: there is no memory for
    /// them. A page may have tens of thousands of entries, so a list of them is no small one.
    fn places(&self, key: &(PageDigest, Ctx)) -> Option<(Vec<Place>, bool)> {
        let (mut found, mut count) = (Vec::new(), 0);
        let (mut bytes, mut all) = (0, true);
        // The last in the file is the newest, and in a record.
        for record in self.store.of_page(*key).iter().rev() {
            let optimized = match record.kind() {
                Some(Kind::Quick) => false,
                Some(Kind::Optimized) => true,
                Some(Kind::Profile) | None => continue,
            };
            let Some(record) = self.store.read(self.file, record) else {
                continue;
            };
            // Half of what a page may take, as there are lists too, and this run has units of its own.
            bytes += block(record.as_slice());
            if count > 0 && bytes > self.at_hand / 4 {
                all = false;
                break;
            }
            let mut units: Vec<Image> = Image::all_of(&Arc::new(record)).collect();
            while let Some(unit) = units.pop() {
                count += 1;
                let places = places_of(&unit, NEW - count, optimized);
                found.try_reserve(places.len()).ok()?;
                found.extend(places);
            }
        }
        found.sort_by_key(|place: &Place| (place.made.0, !place.optimized));
        let mut places: Vec<Place> = Vec::new();
        places.try_reserve_exact(found.len()).ok()?;
        for place in found {
            let word = |other: &&Place| other.made.0 == place.made.0;
            let is_like = |other: &&Place| other.optimized == place.optimized;
            let mut newer = places.iter().rev().take_while(word).filter(is_like);
            if place.optimized && newer.next().is_some() {
                continue;
            }
            if newer.clone().count() < FOR_A_WORD && newer.all(|newer| newer.made != place.made) {
                places.push(place);
            }
        }
        Some((places, all))
    }

    /// Keeps a unit that was asked for at `word` of a page: at hand, and for the file if that has none
    /// for it yet. Says whether it was at hand before and had to go.
    pub fn add(&self, page: PageDigest, ctx: Ctx, word: u32, unit: &Image) -> Again {
        let since = regret::now();
        let Ok(word) = u16::try_from(word) else {
            return Again::NONE;
        };
        // The asked for one first: where there are too many, it is the one that counts.
        let places = places_of(unit, 0, false);
        let first = (word, places.clone().next().map_or(0, |place| place.made.1));
        let mut entries = Vec::with_capacity(places.len());
        entries.push(first);
        entries.extend(places.map(|place| place.made).filter(|made| *made != first));
        let room = self.has_room();
        let key = (page, ctx);
        let was_at_hand = regret::needed(Bound::AtHand, named(&key, first));
        let (mut gone, mut forgotten) = (self.going.gone(), self.forgotten.gone());
        {
            let mut new = self.new.lock();
            let new = &mut *new;
            new.tally.made += 1;
            if !room {
                new.tally.lost += 1;
                return was_at_hand;
            }
            // What is at hand is what the file had, and what this run has added since, but for what was lost.
            let (mut known, mut enough) = (false, false);
            let age = new.age;
            new.age = age.saturating_add(1);
            if let Some(places) = new.places(&key, &mut gone.lists) {
                let its = places.iter().filter(|place| place.made.0 == word);
                let its = its.filter(|place| !place.optimized);
                (known, enough) = (
                    its.clone().any(|place| place.made == first),
                    its.count() >= FOR_A_WORD,
                );
                for &made in &entries {
                    let unit = unit.clone();
                    let place = Place {
                        made,
                        age,
                        optimized: false,
                        unit,
                    };
                    put_first(places, place);
                }
                let places = entries.len() * size_of::<Place>();
                new.at_hand
                    .grow(block(unit.bytes()) + 2 * places, &mut gone.lists);
            }
            if new.most_waiting == 0 {
                return was_at_hand;
            }
            let mut added = new.added.get(&key, noted_size, &mut forgotten.lists);
            let is_there = |added: &mut Vec<Made>| added.binary_search(&first).is_ok();
            if known || added.as_mut().is_some_and(|added| is_there(added)) {
                new.tally.again = new.tally.again.map(|times| times + 1);
                return was_at_hand;
            }
            regret::needed(Bound::Added, named(&key, first)).took(since);
            let has_room =
                !enough && !new.partly.contains(&key) && new.batch.size() < new.most_waiting;
            let kept = has_room
                && match added {
                    Some(added) => note(added, &entries),
                    None => {
                        let mut added = Vec::new();
                        let noted = note(&mut added, &entries);
                        new.added.of[0].insert(key, added);
                        noted
                    }
                }
                && new.batch.add(page, ctx, unit);
            if has_room {
                // Up to twice as much, as the list doubles.
                new.added
                    .grow(NODE + 2 * size_of_val(&entries[..]), &mut forgotten.lists);
            }
            if !kept {
                new.tally.lost += 1;
                return was_at_hand;
            }
            if new.leaving || new.batch.size() < self.held {
                return was_at_hand;
            }
        }
        self.hand_over(UNITS, self.held, u64::MAX, PIECE);
        was_at_hand
    }

    /// Keeps a unit that was made with more care for the entries it has: at hand, and for the file. From now on it is the one that
    /// [`Kept::unit`] finds, until one of the words changes that it was made from.
    pub fn add_optimized(&self, page: PageDigest, ctx: Ctx, unit: &Image) {
        let key = (page, ctx);
        let mut gone = self.going.gone();
        if !self.has_room() {
            return;
        }
        if self.new.lock().places(&key, &mut gone.lists).is_none() {
            self.read(key);
        }
        {
            let mut new = self.new.lock();
            let new = &mut *new;
            let age = new.age;
            new.age = age.saturating_add(1);
            if let Some(places) = new.places(&key, &mut gone.lists) {
                let its = places_of(unit, age, true);
                let bytes = block(unit.bytes()) + 2 * its.len() * size_of::<Place>();
                its.for_each(|place| put_first(places, place));
                new.at_hand.grow(bytes, &mut gone.lists);
            }
            let has_room = !new.partly.contains(&key) && new.batch.size() < new.most_waiting;
            if !has_room || !new.batch.add_optimized(page, ctx, unit) {
                new.tally.lost += u64::from(new.most_waiting != 0);
                return;
            }
            if new.leaving || new.batch.size() < self.held {
                return;
            }
        }
        self.hand_over(UNITS, self.held, u64::MAX, PIECE);
    }

    /// Forgets the units made from this word of a page, among others: others are to be made, which the file
    /// gets too. The next start then takes these.
    pub fn outdate(&self, page: PageDigest, ctx: Ctx, word: u32) {
        let key = (page, ctx);
        let mut gone = self.going.gone();
        let read = self.new.lock().places(&key, &mut gone.lists).is_some();
        if !read {
            self.read(key);
        }
        let mut new = self.new.lock();
        let New { at_hand, added, .. } = &mut *new;
        let Some(places) = at_hand.of[0].get_mut(&key) else {
            return;
        };
        let old = |place: &mut Place| place.unit.uses(word);
        let old: Vec<Place> = places.extract_if(.., old).collect();
        for added in added.of.iter_mut().filter_map(|half| half.get_mut(&key)) {
            added.retain(|made| old.iter().all(|place| place.made != *made));
        }
        // The file's would come back once the page had to go.
        let mut forgotten = self.forgotten.gone();
        if let Ok(word) = u16::try_from(word) {
            if new
                .added
                .get(&key, noted_size, &mut forgotten.lists)
                .is_none()
            {
                new.added.of[0].insert(key, Vec::new());
            }
            if let Some(added) = new.added.of[0].get_mut(&key) {
                note(added, &[(word, OLD)]);
            }
            new.added
                .grow(NODE + 2 * size_of::<Made>(), &mut forgotten.lists);
        }
        drop(new);
        drop(old);
    }

    /// Hands over what is there, as a machine that ends does. False: the batch before is not written
    /// yet, so ask again.
    pub fn save(&self) -> bool {
        for which in [UNITS, KNOWN] {
            while self.hand_over(which, 0, u64::MAX, BATCH) {}
        }
        let new = self.new.lock();
        new.batch.is_empty() && new.known.is_empty()
    }

    /// For a vCPU that has nothing to do: hands over a little of the pages that got nothing for `age`, so that a machine that
    /// is ended without a word leaves nearly all of them in the file. `now` is a time in the unit of `age`. Whether it did.
    /// It frees a little of what had to go before.
    pub fn rest(&self, now: u64, age: u64) -> bool {
        if self.going.free(FREED_AT_REST)
            || self.forgotten.free(FREED_AT_REST)
            || self.unknown.free(FREED_AT_REST)
        {
            return true;
        }
        // Whoever sleeps often asks often, and mostly there is nothing: that costs one look.
        if now < self.next_rest.load(Ordering::Relaxed) {
            return false;
        }
        let (which, old) = {
            let mut new = self.new.lock();
            if now.saturating_sub(new.mark.0) >= age {
                new.old = new.mark.1;
                new.mark = (now, [new.batch.ages, new.known.ages]);
            }
            let (old, begins) = (new.old, new.begins);
            let is_due =
                |which: &usize| !begins[*which] && new.batch_of(*which).has_from(old[*which]);
            let Some(which) = [UNITS, KNOWN].into_iter().find(is_due) else {
                self.next_rest.store(new.mark.0 + age, Ordering::Relaxed);
                return false;
            };
            (which, old[which])
        };
        self.hand_over(which, 0, old, PIECE)
    }

    /// Hands a batch of some `most` bytes over if there are `least` and the one before is done with: of the pages that got nothing
    /// after `age`. Whether it did.
    fn hand_over(&self, which: usize, least: usize, age: u64, most: usize) -> bool {
        let (batch, begins) = {
            let mut new = self.new.lock();
            let batch = new.batch_of(which);
            let due = batch.has_from(age) && batch.size() >= least;
            if !due || new.leaving || !self.file.ready() {
                return false;
            }
            new.leaving = true;
            // A file that begins anew does so with a whole batch, or a machine that ends soon would leave next to nothing in it.
            let begins = new.begins[which];
            let most = if begins { BATCH } else { most };
            (new.batch_of(which).split(most, age), begins)
        };
        let identity = [self.identity, PROFILES][which];
        let start = self.store.start();
        // To make one unit of a page's and the sums take long, so others have the lock meanwhile. It takes memory that can't
        // be refused, too.
        let bytes = (self.file.room()).then(|| batch.bytes(&identity, start, begins));
        let bytes = bytes.flatten();
        let has_begun = bytes.is_some();
        if let Some(bytes) = bytes {
            self.file.append(bytes);
        }
        let mut new = self.new.lock();
        new.leaving = false;
        new.begins[which] &= !has_begun;
        true
    }
}

/// Where a unit is found.
fn places_of(
    unit: &Image,
    age: u32,
    optimized: bool,
) -> impl ExactSizeIterator<Item = Place> + Clone {
    let from = unit.view().notes().source.number();
    // No page has 65,536 words.
    unit.view().entries().map(move |entry| Place {
        made: (entry.word as u16, from),
        age,
        optimized,
        unit: unit.clone(),
    })
}

/// The bytes that a page's units take at hand: the records that they are in, and their places. `None`: there is no memory to tell.
fn taken(places: &[Place]) -> Option<usize> {
    let mut records = Vec::new();
    records.try_reserve_exact(places.len()).ok()?;
    records.extend(places.iter().map(|place| place.unit.record()));
    records.sort_unstable_by_key(|record| Arc::as_ptr(record).addr());
    records.dedup_by(|a, b| Arc::ptr_eq(a, b));
    let records: usize = records.iter().map(|record| block(record.as_slice())).sum();
    Some(NODE + records + block(places))
}

/// The bytes that what is known of a page takes, if that is there.
fn profiles_size(list: &[Profile]) -> Option<usize> {
    // The list, and the two counts.
    let its = |profile: &Profile| 32 + block(profile.bytes());
    Some(NODE + list.first().map_or(0, its))
}

/// The bytes that a page's entries take which this run has added.
fn noted_size(list: &[Made]) -> Option<usize> {
    Some(NODE + 2 * block(list))
}

/// Notes that these entries of a page go to the file. False, if it is not to have the first: there are enough for its
/// word, or there is no memory to note it.
fn note(added: &mut Vec<Made>, entries: &[Made]) -> bool {
    let Some((&first, others)) = entries.split_first() else {
        return false;
    };
    let noted = insert(added, first);
    if noted {
        for &made in others {
            insert(added, made);
        }
    }
    noted
}

/// Puts one at its place. False: it is there, there are enough for its word, or there is no memory for it.
fn insert(had: &mut Vec<Made>, made: Made) -> bool {
    let Err(at) = had.binary_search(&made) else {
        return false;
    };
    let first = had.partition_point(|had| had.0 < made.0);
    let last = had.partition_point(|had| had.0 <= made.0);
    let room = last - first < FOR_A_WORD && had.try_reserve(1).is_ok();
    if room {
        had.insert(at, made);
    }
    room
}

/// Puts a place before the others like it for its word, unless there are enough, it is there, or there is no memory for it. One that
/// was made with more care takes the place of the last.
fn put_first(places: &mut Vec<Place>, place: Place) {
    let word = place.made.0;
    let mut first = places.partition_point(|place| place.made.0 < word);
    let last = places.partition_point(|place| place.made.0 <= word);
    if places[first..last].first().is_some_and(|its| its.optimized) {
        if place.optimized {
            places[first] = place;
            return;
        }
        first += 1;
    } else if place.optimized {
        if places.try_reserve(1).is_ok() {
            places.insert(first, place);
        }
        return;
    }
    let others = &places[first..last];
    let new = others.len() < FOR_A_WORD && others.iter().all(|other| other.made != place.made);
    if new && places.try_reserve(1).is_ok() {
        places.insert(first, place);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use alloc::vec;
    use core::iter::{from_fn, once};
    use core::ops::Range;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    use super::super::tests::{IDENTITY, WORDS, full};
    use super::super::{ALIGN, Bytes, Record};
    use super::*;
    use unit::{EntryPoint, FlagsAt, MapId, Row, Unit};

    /// A file in memory. What is appended shows at the next start.
    #[derive(Default)]
    struct Disk {
        start: Vec<u8>,
        added: Mutex<Vec<Vec<u8>>>,
        busy: AtomicBool,
        no_room: AtomicBool,
    }

    impl File for Disk {
        fn size(&self) -> usize {
            self.start.len()
        }
        fn read(&self, at: usize, to: &mut [u8]) -> bool {
            Bytes(&self.start).read(at, to)
        }
    }

    impl Sink for Disk {
        fn ready(&self) -> bool {
            !self.busy.load(Ordering::Relaxed)
        }
        fn append(&self, batch: Vec<u8>) {
            self.added.lock().unwrap().push(batch);
        }
        fn room(&self) -> bool {
            !self.no_room.load(Ordering::Relaxed)
        }
    }

    impl Disk {
        fn restarted(self) -> Disk {
            let mut start = self.start;
            start.extend(self.added.into_inner().unwrap().concat());
            Disk {
                start,
                ..Disk::default()
            }
        }
    }

    /// With the units themselves.
    impl Kept<'_> {
        fn put(&self, page: PageDigest, ctx: Ctx, word: u32, unit: &Unit, words: &[u32]) {
            self.add(page, ctx, word, &Image::new(unit, words).unwrap());
        }

        fn get(&self, page: PageDigest, ctx: Ctx, word: u32, words: &[u32]) -> Option<Unit> {
            self.unit(page, ctx, word, words).map(|unit| unit.unit())
        }
    }

    fn units_of(disk: &Disk) -> usize {
        let store = Store::open(disk, &IDENTITY, usize::MAX);
        let mut pages: Vec<_> = store.records.iter().map(Record::key).collect();
        pages.dedup();
        let records = pages.into_iter().flat_map(|(page, ctx)| {
            let records = store.units(disk, page, ctx);
            records.map(|record| Image::all_of(&Arc::new(record)).count())
        });
        records.sum()
    }

    const PAGE: PageDigest = PageDigest(1);
    const AT_HAND: usize = 12 * BATCH;
    const WAITING: usize = 4 * BATCH;
    const ROOM: Room = Room {
        at_hand: AT_HAND,
        waiting: WAITING,
        added: AT_HAND,
        index: AT_HAND,
        profiles: AT_HAND,
    };

    #[test]
    fn what_one_run_adds_the_next_one_finds() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.put(PAGE, Ctx(0), 3, &full(0), &WORDS);
        let mut other = full(4);
        other.entries.retain_mut(|entry| {
            entry.word += 1;
            entry.word == 10
        });
        kept.put(PAGE, Ctx(0), 10, &other, &WORDS);
        for word in [3, 9, 10] {
            kept.put(PAGE, Ctx(0), word, &full(8), &WORDS);
        }
        assert!(kept.save() && kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let unit = |word, words: &[u32]| kept.get(PAGE, Ctx(0), word, words);
        // As one.
        let all = unit(3, &WORDS).unwrap();
        assert!(all.entries.iter().map(|entry| entry.word).eq([3, 9, 10]));
        assert_eq!(all.exits.len(), 2);
        assert_eq!(
            (unit(9, &WORDS), unit(10, &WORDS)),
            (Some(all.clone()), Some(all))
        );
        assert_eq!(unit(4, &WORDS), None, "it has no entry there");
        assert_eq!(kept.get(PAGE, Ctx(1), 3, &WORDS), None);
        let mut words = WORDS;
        words[5] += 1;
        assert_eq!(unit(3, &words), None);
        assert!(kept.save() && disk.added.lock().unwrap().is_empty());
    }

    #[test]
    fn a_unit_is_found_in_the_run_that_made_it() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let unit = |word, words: &[u32]| kept.get(PAGE, Ctx(0), word, words);
        assert_eq!(unit(3, &WORDS), None);
        kept.put(PAGE, Ctx(0), 3, &full(0), &WORDS);
        for _ in 0..2 {
            assert_eq!(unit(3, &WORDS), Some(full(0)));
            assert_eq!(unit(9, &WORDS), Some(full(0)), "another entry of it");
            assert!(kept.save());
        }
    }

    #[test]
    fn all_that_a_run_made_of_a_page_are_the_newest_for_each_word_that_fit() {
        /// With an entry at each of its words.
        fn unit(words: Range<u32>, code: u8) -> Unit {
            let entry = |word| EntryPoint { word, host: 0 };
            Unit {
                code: vec![code],
                entries: words.clone().map(entry).collect(),
                side: vec![Row {
                    host: 0,
                    word: words.start,
                    len: 1,
                    flags: FlagsAt::Saved,
                    map: MapId::PLAN,
                    commit: 0,
                    enter: false,
                }],
                used: once(words).collect(),
                ..Unit::default()
            }
        }
        let words: Vec<u32> = (0..100).collect();
        let mut other = words.clone();
        other[1] = 0;
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        assert_eq!(kept.get(PAGE, Ctx(0), 0, &words), None);
        // The first has another at each of its words, and one of the second's is left.
        let [first, second, third] = [unit(1..2, 1), unit(1..3, 2), unit(0..2, 3)];
        let single = |word| unit(word..word + 1, 4);
        for unit in [&first, &second, &third] {
            kept.put(PAGE, Ctx(0), unit.entries[0].word, unit, &words);
        }
        for word in 3..80 {
            kept.put(PAGE, Ctx(0), word, &single(word), &words);
        }
        let expected: Vec<Unit> = (3..80).rev().map(single).chain([third, second]).collect();
        let mut all = kept.all(PAGE, Ctx(0), None);
        let parts = from_fn(|| Some(all.some(&words)).filter(|some| !some.is_empty()));
        let parts: Vec<Vec<Image>> = parts.collect();
        assert!(parts.iter().all(|part| part.len() <= 32));
        let all = parts.concat();
        assert!(all.iter().map(Image::unit).eq(expected.iter().cloned()));
        let mut others = kept.all(PAGE, Ctx(0), Some(&all[1]));
        assert!(
            others.some(&words)[..3]
                .iter()
                .map(Image::unit)
                .eq([79, 77, 76].map(single))
        );
        let fit = kept.all(PAGE, Ctx(0), None).some(&other);
        let fit = fit.iter().map(Image::unit);
        assert!(
            fit.eq(expected[..32].iter().cloned()),
            "the others are further on"
        );
        let mut all = kept.all(PAGE, Ctx(0), None);
        let fit = from_fn(|| Some(all.some(&other)).filter(|some| !some.is_empty()));
        assert_eq!(fit.map(|part| part.len()).sum::<usize>(), 77);
        assert!(
            kept.all(PageDigest(2), Ctx(0), None)
                .some(&words)
                .is_empty()
        );

        // The next start has them as one.
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let one = kept.unit(PAGE, Ctx(0), 0, &words).unwrap();
        assert!(one.entries().eq(0..80));
        assert!(kept.unit(PAGE, Ctx(0), 0, &other).is_none());
        // Those come by themselves when they are asked for, and with them only what is new.
        assert!(kept.all(PAGE, Ctx(0), None).some(&words).is_empty());
        kept.put(PAGE, Ctx(0), 90, &single(90), &words);
        let all = kept.all(PAGE, Ctx(0), Some(&one)).some(&words);
        assert!(all.iter().map(Image::unit).eq([single(90)]));
    }

    /// As it is where a page was written to and its digest is from before.
    #[test]
    fn units_of_one_digest_made_from_other_words_are_all_kept_up_to_a_few() {
        let mut disk = Disk::default();
        let with = |n: u32| {
            let mut words = WORDS;
            words[5] += n;
            words
        };
        for run in 0..3 {
            let kept = Kept::open(&disk, IDENTITY, ROOM);
            for n in 0..8 {
                let (words, few) = (with(n), n < FOR_A_WORD as u32);
                let found = kept.get(PAGE, Ctx(0), 3, &words);
                assert_eq!(found.is_some(), run > 0 && few, "{n} in run {run}");
                if found.is_none() {
                    kept.put(PAGE, Ctx(0), 3, &full(i64::from(n) * -4), &words);
                }
                let found = kept.get(PAGE, Ctx(0), 9, &words);
                assert_eq!(found, few.then(|| full(i64::from(n) * -4)));
            }
            assert!(kept.save());
            drop(kept);
            assert_eq!(disk.added.lock().unwrap().len(), usize::from(run == 0));
            disk = disk.restarted();
        }
    }

    /// As where an access of theirs turned out to be done by hand each time.
    #[test]
    fn units_that_are_outdated_give_way_to_newer_ones_also_at_the_next_start() {
        let mut disk = Disk::default();
        // They use words 3 to 10, and are entered at 3 and 9. One has used another word too.
        let (first, mut last) = (full(0), full(4 * 20));
        last.used.push(12..13);
        for run in 0..3 {
            let kept = Kept::open(&disk, IDENTITY, ROOM);
            let find = |word| kept.get(PAGE, Ctx(0), word, &WORDS);
            if run == 0 {
                assert_eq!(find(3), None);
                kept.put(PAGE, Ctx(0), 3, &first, &WORDS);
                for word in [2, 11, 12] {
                    kept.outdate(PAGE, Ctx(0), word);
                    assert_eq!(find(3), Some(first.clone()), "not made from {word}");
                }
                for n in 1..9 {
                    kept.outdate(PAGE, Ctx(0), 4);
                    assert_eq!((find(3), find(9)), (None, None));
                    let next = if n == 8 { last.clone() } else { full(n * 4) };
                    kept.put(PAGE, Ctx(0), 3, &next, &WORDS);
                    assert_eq!(find(9), Some(next));
                }
            }
            assert_eq!(find(3), Some(last.clone()), "in run {run}");
            kept.put(PAGE, Ctx(0), 3, &last, &WORDS);
            assert!(kept.save());
            drop(kept);
            assert_eq!(disk.added.lock().unwrap().len(), usize::from(run == 0));
            disk = disk.restarted();
        }
        // What an earlier start has made is outdated as well.
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.outdate(PAGE, Ctx(0), 4);
        assert_eq!(kept.get(PAGE, Ctx(0), 3, &WORDS), None);
    }

    #[test]
    fn what_is_at_hand_is_bounded_and_what_is_asked_for_again_stays() {
        let bounded = |kept: &Kept<'_>| {
            let new = kept.new.lock();
            let bytes = |half: &Half<Place>| -> usize {
                let places = half.values().filter_map(|places| places.first());
                places.map(|place| place.unit.record().len()).sum()
            };
            let [lately, before] = new.at_hand.of.each_ref().map(bytes);
            let counted = new.at_hand.bytes;
            assert!(lately <= counted && counted <= AT_HAND / 2, "{lately}");
            assert!(before <= AT_HAND / 2, "{before}");
        };
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.put(PAGE, Ctx(0), 3, &full(0), &WORDS);
        let mut large = full(4);
        large.code.resize(BATCH, 0x90);
        for page in 2..40 {
            kept.put(PageDigest(page), Ctx(0), 3, &large, &WORDS);
        }
        assert!(kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        for page in 2..40 {
            assert_eq!(kept.get(PAGE, Ctx(0), 3, &WORDS), Some(full(0)));
            assert!(kept.get(PageDigest(page), Ctx(0), 3, &WORDS).is_some());
            bounded(&kept);
        }
        assert_eq!(kept.tally().pages, 39);
        // What had to go is read again, and what comes back from the half before counts as well.
        for page in (2..40).chain(30..40).chain(28..38) {
            assert!(kept.get(PageDigest(page), Ctx(0), 3, &WORDS).is_some());
            bounded(&kept);
        }
        assert!(kept.tally().pages >= 39 + 38);
    }

    /// However many units a page has, they stay within their room, and the file doesn't grow at each start.
    #[test]
    fn a_page_with_more_units_than_may_be_at_hand_has_the_newest_there() {
        // Four units of 32 KiB in a half, as each takes a block of 64, and two of those that the file has.
        let room = Room {
            at_hand: 128 * ALIGN,
            ..ROOM
        };
        let (mut disk, mut size) = (Disk::default(), None);
        // Each in a record of its own, or all in one, which is too large then.
        for (alone, start) in [true, false]
            .into_iter()
            .flat_map(|alone| (0..4).map(move |n| (alone, n)))
        {
            if start == 0 {
                (disk, size) = (Disk::default(), None);
            }
            let kept = Kept::open(&disk, IDENTITY, room);
            for word in 3..11 {
                let mut unit = full(0);
                unit.entries.truncate(1);
                unit.entries[0].word = word;
                unit.code.resize(8 * ALIGN, 0x90);
                let had = kept.get(PAGE, Ctx(0), word, &WORDS);
                let has = alone && start > 0 && word >= 9;
                assert_eq!(had.is_some(), has, "{alone}, {start}, {word}");
                if had.is_none() {
                    kept.put(PAGE, Ctx(0), word, &unit, &WORDS);
                }
                assert!(!alone || kept.save());
                let new = kept.new.lock();
                for half in &new.at_hand.of {
                    let taken: usize = half.values().filter_map(|places| taken(places)).sum();
                    assert!(taken <= room.at_hand / 2 + 17 * ALIGN, "{taken}");
                }
            }
            assert!(kept.save());
            disk = disk.restarted();
            assert_eq!(*size.get_or_insert(disk.size()), disk.size());
        }
    }

    #[test]
    fn the_tally_tells_what_was_made_again_and_what_was_lost() {
        let disk = Disk::default();
        // A page has to go when two others came after it.
        let room = Room {
            at_hand: 6 * ALIGN,
            waiting: 2 * ALIGN,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        let mut unit = full(0);
        unit.code.resize(2 * ALIGN, 0x90);
        for page in [1, 2, 3, 1, 2, 3] {
            assert_eq!(kept.get(PageDigest(page), Ctx(0), 3, &WORDS), None);
            kept.put(PageDigest(page), Ctx(0), 3, &unit, &WORDS);
            assert!(kept.save());
        }
        disk.busy.store(true, Ordering::Relaxed);
        for page in [4, 5] {
            kept.put(PageDigest(page), Ctx(0), 3, &unit, &WORDS);
        }
        let tally = kept.tally();
        assert_eq!((tally.found, tally.made), (0, 8));
        assert_eq!((tally.again, tally.lost), (Some(3), 1));
    }

    #[test]
    fn nothing_is_handed_over_while_the_batch_before_is_written() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        disk.busy.store(true, Ordering::Relaxed);
        let mut large = full(0);
        large.code.resize(BATCH / 2, 0x90);
        for page in 0..40 {
            kept.put(PageDigest(page), Ctx(0), 3, &large, &WORDS);
        }
        assert!(!kept.save());
        assert!(kept.new.lock().batch.size() < WAITING + BATCH);
        disk.busy.store(false, Ordering::Relaxed);
        assert!(kept.save());
        // In parts, none of which needs much memory at once.
        for part in &*disk.added.lock().unwrap() {
            assert!(part.len() < 2 * BATCH && part.len().is_multiple_of(ALIGN));
        }
        assert_eq!(units_of(&disk.restarted()), WAITING / (BATCH / 2));
    }

    #[test]
    fn a_unit_made_with_more_care_is_found_before_others_until_its_words_change() {
        let mut disk = Disk::default();
        let careful = Image::new(&full(8), &WORDS).unwrap();
        for run in 0..3 {
            let kept = Kept::open(&disk, IDENTITY, ROOM);
            let find = |word, words| kept.get(PAGE, Ctx(0), word, words);
            if run == 0 {
                kept.put(PAGE, Ctx(0), 3, &full(0), &WORDS);
                kept.add_optimized(PAGE, Ctx(0), &careful);
                kept.put(PAGE, Ctx(0), 3, &full(4), &WORDS);
            }
            for word in [3, 9] {
                assert_eq!(find(word, &WORDS), Some(full(8)), "in run {run}");
            }
            assert!(kept.save() && kept.save());
            if run == 2 {
                kept.outdate(PAGE, Ctx(0), 4);
                assert_eq!(find(3, &WORDS), None);
            }
            drop(kept);
            assert_eq!(disk.added.lock().unwrap().len(), usize::from(run == 0));
            disk = disk.restarted();
        }
    }

    #[test]
    fn a_unit_made_with_more_care_from_words_that_changed_leaves_its_place_to_others() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let mut changed = WORDS;
        changed[4] ^= 1;
        kept.add_optimized(PAGE, Ctx(0), &Image::new(&full(8), &WORDS).unwrap());
        assert_eq!(kept.get(PAGE, Ctx(0), 3, &WORDS), Some(full(8)));
        assert_eq!(kept.get(PAGE, Ctx(0), 3, &changed), None);
        kept.put(PAGE, Ctx(0), 3, &full(0), &changed);
        assert_eq!(kept.get(PAGE, Ctx(0), 3, &changed), Some(full(0)));
        // The next one takes the place of the last.
        for target in [12, 16] {
            kept.add_optimized(PAGE, Ctx(0), &Image::new(&full(target), &changed).unwrap());
            assert_eq!(kept.get(PAGE, Ctx(0), 3, &changed), Some(full(target)));
        }
    }

    #[test]
    fn what_is_known_of_a_page_is_there_for_the_next_monitor_and_the_last_counts() {
        const OTHER: PageDigest = PageDigest(2);
        let profile = |byte: u8, len| Profile::new(&vec![byte; len]).unwrap();
        assert_eq!(Profile::new(&[0; Profile::MOST + 1]), None);
        let mut disk = Disk::default();
        let mut size = 0;
        for run in 0..4 {
            // Units of another translator are of no use.
            let identity = Identity {
                translator: run,
                ..IDENTITY
            };
            let kept = Kept::open(&disk, identity, ROOM);
            let known = |page, ctx| kept.profile(page, ctx);
            let last = (run > 0).then(|| profile(run as u8, 512 - run as usize + 1));
            assert_eq!(known(PAGE, Ctx(0)), last, "in run {run}");
            assert_eq!(known(PAGE, Ctx::EL1), None);
            assert_eq!(known(OTHER, Ctx(0)), None);
            assert_eq!(kept.get(PAGE, Ctx(0), 3, &WORDS), None);
            // Some come in between, and one of them is written by a vCPU at rest.
            for byte in [100, 101, run as u8 + 1] {
                let new = profile(byte, 512 - run as usize);
                kept.profiled(PAGE, Ctx(0), &new);
                assert_eq!(known(PAGE, Ctx(0)), Some(new));
                if byte == 100 {
                    let now = u64::from(run) + 1;
                    let wrote = (0..4)
                        .filter(|n| kept.rest(now * 1000 + n * 10, 10))
                        .count();
                    assert_eq!(wrote, 1);
                }
            }
            kept.put(PAGE, Ctx(0), 3, &full(0), &WORDS);
            assert!(kept.save() && kept.save());
            drop(kept);
            // Two with what is known, and one with a unit.
            assert_eq!(disk.added.lock().unwrap().len(), 3);
            disk = disk.restarted();
            size = disk.start.len();
        }
        let store = Store::open(&disk, &IDENTITY, usize::MAX);
        assert_eq!(store.of_page((PAGE, Ctx(0))).len(), 1 + 1, "{size}");
        assert_eq!(store.start(), 5);
    }

    #[test]
    fn what_is_known_of_pages_goes_on_into_a_file_that_begins_anew() {
        let page = |n| PageDigest(n);
        let profile = Profile::new(&[7; 100]).unwrap();
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        for n in 0..100 {
            kept.put(page(n), Ctx(0), 3, &full(0), &WORDS);
            kept.profiled(page(n), Ctx(0), &profile);
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let room = Room {
            index: 150 * size_of::<Record>(),
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        // Only what comes in this run goes on, as far as the index went.
        let has = |kept: &Kept<'_>, n| {
            let unit = kept.get(page(n), Ctx(0), 3, &WORDS).is_some();
            (unit, kept.profile(page(n), Ctx(0)).is_some())
        };
        assert!((0..50).all(|n| has(&kept, n).0));
        let known = (0..50).filter(|&n| has(&kept, n).1).count();
        assert!(known > 0);
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, room);
        assert!((0..50).all(|n| has(&kept, n).0));
        assert_eq!((0..100).filter(|&n| has(&kept, n).1).count(), known);
    }

    /// The program waits for as long as that takes.
    #[test]
    fn a_vcpu_with_work_hands_over_and_frees_a_little_at_a_time() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let mut unit = full(0);
        unit.code.resize(PIECE / 4, 0x90);
        // What a page has is at hand once it was asked for.
        let make = |page| {
            let page = PageDigest(page);
            assert!(kept.get(page, Ctx(0), 3, &WORDS).is_none());
            kept.put(page, Ctx(0), 3, &unit, &WORDS);
        };
        let left = || {
            let lists = kept.going.lists.lock();
            lists.iter().map(BTreeMap::len).sum::<usize>()
        };
        let (mut before, mut most) = (0, 0);
        for page in 0..2_000 {
            make(page);
            let now = left();
            // The two calls each free some, and a read in between.
            assert!(now + 4 * FREED >= before, "{before} {now}");
            (before, most) = (now, most.max(now));
        }
        // A half has more than are freed at once.
        assert!(most > 16 * FREED, "{most}");
        for part in &*disk.added.lock().unwrap() {
            assert!(part.len() <= 2 * PIECE, "{}", part.len());
        }
        while left() > 0 {
            assert!(kept.rest(0, 1));
        }

        // Where memory is short all goes at once.
        for page in 2_000..4_000 {
            make(page);
            if left() > 0 {
                break;
            }
        }
        assert!(left() > 0);
        disk.no_room.store(true, Ordering::Relaxed);
        assert!(!kept.has_room());
        assert_eq!(left(), 0);
    }

    #[test]
    fn a_page_that_gets_units_all_the_time_is_in_the_file_as_few_records() {
        const ROUNDS: u64 = 200;
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let words: Vec<u32> = (0..ROUNDS as u32).collect();
        for round in 0..ROUNDS as u32 {
            let unit = Unit {
                code: vec![0x90],
                entries: vec![EntryPoint {
                    word: round,
                    host: 0,
                }],
                used: once(round..round + 1).collect(),
                ..Unit::default()
            };
            kept.put(PageDigest(0), Ctx(0), round, &unit, &words);
            let mut other = full(0);
            other.code.resize(BATCH / 10, 0x90);
            let page = PageDigest(1 + u64::from(round));
            kept.put(page, Ctx(0), 3, &other, &WORDS);
        }
        while !kept.save() {}
        let disk = disk.restarted();
        assert!(disk.start.len() > 15 * BATCH);
        let store = Store::open(&disk, &IDENTITY, usize::MAX);
        assert_eq!(store.units(&disk, PageDigest(0), Ctx(0)).count(), 1);
    }

    /// Without one, a machine that is ended without a word loses all that waits.
    #[test]
    fn a_vcpu_that_rests_has_the_pages_leave_that_got_nothing_for_long() {
        const AGE: u64 = 100;
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let put = |page| kept.put(PageDigest(page), Ctx(0), 3, &full(0), &WORDS);
        (0..20).for_each(put);
        assert!(!kept.rest(AGE - 1, AGE));
        // How old they are is only known from here on.
        assert!(!kept.rest(AGE, AGE));
        put(20);
        assert!(!kept.rest(2 * AGE - 1, AGE));
        assert!(kept.rest(2 * AGE, AGE) && !kept.rest(2 * AGE, AGE));
        assert_eq!(kept.new.lock().batch.pages_with.len(), 1);
        assert!(kept.rest(3 * AGE, AGE) && !kept.rest(9 * AGE, AGE));
        assert_eq!(units_of(&disk.restarted()), 21);

        // No more than a piece at once, and nothing while the one before is written.
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let mut large = full(0);
        large.code.resize(PIECE / 2, 0x90);
        for page in 0..7 {
            kept.put(PageDigest(page), Ctx(0), 3, &large, &WORDS);
        }
        assert!(!kept.rest(AGE, AGE));
        disk.busy.store(true, Ordering::Relaxed);
        assert!(!kept.rest(2 * AGE, AGE));
        disk.busy.store(false, Ordering::Relaxed);
        assert_eq!((0..9).filter(|_| kept.rest(2 * AGE, AGE)).count(), 4);
        assert_eq!(units_of(&disk.restarted()), 7);
    }

    #[test]
    fn a_vcpu_that_rests_does_not_begin_the_file_anew() {
        const AGE: u64 = 100;
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        for page in 0..100 {
            kept.put(PageDigest(page), Ctx(0), 3, &full(0), &WORDS);
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let room = Room {
            index: 1024,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        kept.put(PageDigest(200), Ctx(0), 3, &full(0), &WORDS);
        assert!((1..5).all(|n| !kept.rest(n * AGE, AGE)));
        assert!(kept.save() && kept.save());
        kept.put(PageDigest(201), Ctx(0), 3, &full(0), &WORDS);
        assert!((5..9).any(|n| kept.rest(n * AGE, AGE)), "it has begun");
        drop(kept);
        assert_eq!(units_of(&disk.restarted()), 2);
    }

    /// The page does not go back to the old unit whenever it is read again, and the new one is in the file once.
    #[test]
    fn a_unit_of_the_file_that_was_outdated_and_made_anew_is_not_served_again() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.put(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let room = Room {
            at_hand: ALIGN,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        let find = || kept.get(PAGE, Ctx(0), 3, &WORDS);
        assert_eq!(find(), Some(full(0)));
        kept.outdate(PAGE, Ctx(0), 4);
        for turn in 0..3 {
            assert_eq!(find(), None, "in turn {turn}");
            kept.put(PAGE, Ctx(0), 3, &full(4), &WORDS);
            assert_eq!(find(), Some(full(4)));
            // Others take its place at hand.
            for page in 2..20 {
                assert_eq!(kept.get(PageDigest(page), Ctx(0), 3, &WORDS), None);
                kept.put(PageDigest(page), Ctx(0), 3, &full(turn * 4), &WORDS);
            }
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        assert_eq!(kept.get(PAGE, Ctx(0), 3, &WORDS), Some(full(4)));
        assert_eq!(units_of(&disk), 2 + 18);
    }

    /// What this run has added is forgotten once it is too much, and is added again if it is made again. The next start
    /// takes one of them.
    #[test]
    fn a_unit_that_was_forgotten_and_made_again_is_in_the_file_twice_and_found_once() {
        const PAGES: u64 = 200;
        let disk = Disk::default();
        // Nothing stays at hand for long, so what is made again is told by what was added alone.
        let room = Room {
            at_hand: ALIGN,
            added: 80 * NODE,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        let make = |page: u64| {
            assert_eq!(kept.get(PageDigest(page), Ctx(0), 3, &WORDS), None);
            kept.put(PageDigest(page), Ctx(0), 3, &full(0), &WORDS);
        };
        (0..20).for_each(make);
        make(0);
        assert_eq!((kept.tally().again, kept.tally().forgotten), (Some(1), 0));
        (20..PAGES).for_each(make);
        assert!(kept.save());
        make(0);
        let tally = kept.tally();
        assert!(tally.forgotten > 0);
        assert_eq!(
            tally.again,
            Some(1),
            "it was forgotten that page 0 had been added"
        );
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        assert_eq!(units_of(&disk), PAGES as usize + 1);
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        assert_eq!(kept.get(PageDigest(0), Ctx(0), 3, &WORDS), Some(full(0)));
        assert_eq!(
            kept.new.lock().at_hand.of[0][&(PageDigest(0), Ctx(0))].len(),
            2,
            "its two entries, once"
        );
    }

    /// Without a file nobody notes what this run has made, and a monitor that counts still says what it had to make again.
    #[test]
    fn a_unit_that_had_to_go_is_known_as_such_without_a_file() {
        let disk = Disk::default();
        let room = Room {
            at_hand: ALIGN,
            waiting: 0,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        let make = |page: u64| {
            assert!(kept.unit(PageDigest(page), Ctx(0), 3, &WORDS).is_none());
            let unit = Image::new(&full(0), &WORDS).unwrap();
            kept.add(PageDigest(page), Ctx(0), 3, &unit).is_known()
        };
        assert!(!(1000..1100).any(make), "none of them was there");
        assert_eq!(make(1000), regret::ON);
        assert!(kept.unit(PageDigest(1000), Ctx(0), 3, &WORDS).is_some());
        assert_eq!(kept.tally().again, None);
    }

    /// A page's list of what was added stays one list when it moves from one half to the other.
    #[test]
    fn what_was_added_for_a_page_is_known_while_the_halves_change() {
        let disk = Disk::default();
        let room = Room {
            at_hand: ALIGN,
            added: 40 * NODE,
            ..ROOM
        };
        let kept = Kept::open(&disk, IDENTITY, room);
        for page in 1..100 {
            for _ in 0..2 {
                // The first page is asked for all the time.
                for page in [0, page] {
                    kept.put(PageDigest(page), Ctx(0), 3, &full(0), &WORDS);
                }
            }
        }
        let tally = kept.tally();
        assert!(tally.forgotten > 0);
        assert_eq!((tally.made, tally.again), (4 * 99, Some(4 * 99 - 100)));
    }

    #[test]
    fn a_file_whose_index_has_no_room_begins_anew_with_what_is_still_used() {
        let room = Room {
            index: 1024,
            ..ROOM
        };
        let page = |n| PageDigest(n);
        let has = |kept: &Kept<'_>, n| kept.get(page(n), Ctx(0), 3, &WORDS).is_some();
        let mut disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, room);
        for n in 0..100 {
            kept.put(page(n), Ctx(0), 3, &full(0), &WORDS);
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        disk = disk.restarted();
        let fit = Kept::open(&disk, IDENTITY, room);
        let fit = (0..100).filter(|&n| has(&fit, n)).count() as u64;
        assert!((10..50).contains(&fit), "{fit}");
        // This start uses a few of those, some of them twice, and makes one of the others and one that is new.
        let kept = Kept::open(&disk, IDENTITY, room);
        for n in [0, 1, 2, 3, 4, 1, 2] {
            assert!(has(&kept, n), "{n}");
        }
        for n in [99, 200] {
            assert!(!has(&kept, n));
            kept.put(page(n), Ctx(0), 3, &full(0), &WORDS);
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        disk = disk.restarted();
        for start in 0..3 {
            // Those that come later leave what they find.
            let kept = Kept::open(&disk, IDENTITY, room);
            let left: Vec<u64> = (0..300).filter(|&n| has(&kept, n)).collect();
            let mut expected = vec![0, 1, 2, 3, 4, 99, 200];
            expected.extend(200 + 1..=200 + start);
            assert_eq!(left, expected);
            assert_eq!(units_of(&disk), left.len());
            kept.put(page(201 + start), Ctx(0), 3, &full(0), &WORDS);
            assert!(kept.save() && kept.save());
            drop(kept);
            disk = disk.restarted();
        }
    }

    /// Which units this run has added is forgotten when there is too much of it, and pages at hand go too.
    #[test]
    fn a_file_that_begins_anew_gets_a_page_once_however_often_it_is_read() {
        let room = |at_hand, index| Room {
            at_hand,
            added: 8192,
            index,
            ..ROOM
        };
        let has = |kept: &Kept<'_>, n| {
            let unit = kept.get(PageDigest(n), Ctx(0), 3, &WORDS);
            unit.is_some()
        };
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, room(AT_HAND, AT_HAND));
        for n in 0..100 {
            kept.put(PageDigest(n), Ctx(0), 3, &full(0), &WORDS);
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, room(8192, 99 * size_of::<Record>()));
        let mut used = 0;
        for _ in 0..5 {
            used = (0..100).filter(|&n| has(&kept, n)).count();
            assert_eq!(used, 99);
            assert!(kept.save() && kept.save());
        }
        assert!(kept.tally().pages > 2 * 99, "each was read more than once");
        drop(kept);
        assert_eq!(units_of(&disk.restarted()), used);
    }

    /// If memory is short just then, the next batch says so.
    #[test]
    fn a_file_begins_anew_though_the_first_batch_finds_no_memory() {
        let room = Room {
            index: 1024,
            ..ROOM
        };
        let mut disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, room);
        for n in 0..100 {
            kept.put(PageDigest(n), Ctx(0), 3, &full(0), &WORDS);
        }
        assert!(kept.save() && kept.save());
        drop(kept);
        disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, room);
        kept.put(PageDigest(200), Ctx(0), 3, &full(0), &WORDS);
        disk.no_room.store(true, Ordering::Relaxed);
        assert!(kept.save());
        assert!(disk.added.lock().unwrap().is_empty());
        disk.no_room.store(false, Ordering::Relaxed);
        kept.put(PageDigest(201), Ctx(0), 3, &full(0), &WORDS);
        assert!(kept.save() && kept.save());
        drop(kept);
        assert_eq!(units_of(&disk.restarted()), 1);
    }

    #[test]
    fn a_batch_has_so_few_pages_that_its_index_is_less_than_64_kib() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        let page = PageDigest;
        for n in 0..3000 {
            kept.put(page(n), Ctx(0), 3, &full(0), &WORDS);
        }
        while !kept.save() {}
        let batches = disk.added.lock().unwrap().len();
        assert!(batches >= 3000_usize.div_ceil(super::super::MOST_RECORDS));
        const {
            assert!(
                super::super::HEADER + super::super::MOST_RECORDS * super::super::INDEX_ROW
                    < 64 << 10
            )
        };
        assert_eq!(units_of(&disk.restarted()), 3000);
    }

    #[test]
    fn units_are_at_hand_without_a_file_too() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, Room { waiting: 0, ..ROOM });
        assert_eq!(kept.get(PAGE, Ctx(0), 3, &WORDS), None);
        kept.put(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert_eq!(kept.get(PAGE, Ctx(0), 9, &WORDS), Some(full(0)));
        assert!(kept.save() && disk.added.lock().unwrap().is_empty());
    }

    #[test]
    fn without_memory_to_spare_nothing_new_is_kept_and_the_file_still_serves() {
        let disk = Disk::default();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        kept.put(PAGE, Ctx(0), 3, &full(0), &WORDS);
        assert!(kept.save());
        let disk = disk.restarted();
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        disk.no_room.store(true, Ordering::Relaxed);
        for page in 1..10 {
            let unit = kept.get(PageDigest(page), Ctx(0), 3, &WORDS);
            assert_eq!(unit, (page == 1).then(|| full(0)));
            kept.put(PageDigest(page), Ctx(0), 9, &full(4), &WORDS);
            let new = kept.new.lock();
            assert!(new.at_hand.of.iter().all(BTreeMap::is_empty) && new.batch.is_empty());
        }
        assert_eq!(kept.tally().lost, 9);
    }

    #[test]
    fn many_vcpus_lose_no_unit() {
        let disk = Disk::default();
        // They may be faster than the batches are written, so there is room for all.
        let waiting = 400 * BATCH / 50;
        let kept = Kept::open(&disk, IDENTITY, Room { waiting, ..ROOM });
        let mut unit = full(0);
        unit.code.resize(BATCH / 50, 0x90);
        std::thread::scope(|scope| {
            for cpu in 0..4 {
                let (kept, unit) = (&kept, &unit);
                scope.spawn(move || {
                    for page in 0..100 {
                        kept.put(PageDigest(page), Ctx(cpu), 3, unit, &WORDS);
                    }
                });
            }
        });
        assert!(kept.save());
        let disk = disk.restarted();
        assert!(disk.start.len() > 4 * BATCH);
        let kept = Kept::open(&disk, IDENTITY, ROOM);
        for (cpu, page) in (0..4).flat_map(|cpu| (0..100).map(move |page| (cpu, page))) {
            let found = kept.get(PageDigest(page), Ctx(cpu), 3, &WORDS);
            assert!(found.is_some(), "page {page} of {cpu}");
        }
    }
}
