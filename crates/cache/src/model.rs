//! Several vCPUs run, link and look up units in a small area while others change the bytes and the
//! mappings the units were made from. No CPU executes the code: each vCPU here is a thread that reads
//! a unit's stamp, follows its jump, and checks that what it is in is what it may be in.
extern crate std;

use core::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::vec;

use unit::{CALL, Exit, FlagsAt, JMP, MapId, Reloc, SpaceId, Unit};

use super::*;
use crate::area::load_16;
use crate::chunks::CHUNK;
use crate::queue::BLOCK;
use crate::tests::{At, MARKED, area, marks};
use crate::x86::INT3;

const VCPUS: usize = 4;
/// Turns of all vCPUs together. The test ends by them and by nothing that is chance, so it is as long wherever it runs.
const TURNS: u64 = 40_000;
/// Turns of the vCPUs between two drops of a thread that drops for no reason.
const PACE: u64 = 8;
/// So many turns the vCPUs may be ahead of the changes. Where other work has the host's CPUs, each thread runs for a long while alone:
/// the vCPUs went through a thousand turns in which nothing was dropped, and linked 92 units in all ten rounds.
const LEAD: u64 = 64;
/// Two of them have one ASID, with other tables.
const SPACES: usize = 4;
/// Room for lookup tables: for one, and those that vCPUs may still be in.
const TABLES: usize = 3;
const ENTRIES: u32 = 16;
const PAGES: u64 = 8;
/// So many are in one table of the last level.
const IN_TABLE: u64 = 5;
const FRAMES: u64 = 12;
const WORDS: u32 = 4;
/// Too little for every unit there can be, so memory is used again all the time.
const CODE: usize = 64 * 60;
/// Now this runs out first, now the code area. Runs take one more [`CHUNK`]. Five are the counts of these pages.
const NOTES: usize = (6 + 5) * CHUNK + 2 * BLOCK + 512 + 20 * 700;

/// The address of a page.
fn va(page: u64) -> u64 {
    ((page / IN_TABLE) << 25) + page * PAGE
}

/// The page with this address.
fn page_of(pc: u64) -> u64 {
    pc % (1 << 25) / PAGE
}

const fn asid(space: usize) -> u16 {
    (space / 2) as u16
}

const fn id(space: usize) -> SpaceId {
    SpaceId::own(asid(space), (space % 2) as u8)
}

/// A page's mapping: how often it changed, and the frame.
fn mapping(generation: u64, frame: u64) -> u64 {
    generation << 8 | frame
}

/// The guest: what is written now, and what a finished drop has made certain.
struct Guest {
    bytes: [AtomicU32; FRAMES as usize],
    bytes_settled: [AtomicU32; FRAMES as usize],
    maps: [[AtomicU64; PAGES as usize]; SPACES],
    maps_settled: [[AtomicU64; PAGES as usize]; SPACES],
    /// The frame of each generation of a mapping.
    frames: [[Mutex<Vec<u64>>; PAGES as usize]; SPACES],
    /// A vCPU failed.
    stop: AtomicBool,
    /// Turns of all vCPUs in which they had a table.
    turns: AtomicU64,
    /// Changes that are finished.
    changes: AtomicU64,
}

impl Guest {
    fn is_over(&self) -> bool {
        self.turns.load(Ordering::Relaxed) >= TURNS || self.stop.load(Ordering::Relaxed)
    }

    fn is_ahead(&self) -> bool {
        self.turns.load(Ordering::Relaxed) > self.changes.load(Ordering::Relaxed) + LEAD
    }
}

/// xorshift64.
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// For so many turns others may run. Where they are many, one turn is already a while, and the test isn't to last longer by it.
fn loses_its_cpu(turns: u64) {
    let from = Instant::now();
    for _ in 0..turns {
        std::thread::yield_now();
        if from.elapsed() > Duration::from_micros(100) {
            break;
        }
    }
}

/// 8 bytes ARM address, 8 bytes frame, 4 bytes of the frame's version, 4 bytes for how far the exit goes from the page's
/// start, `nop`s, `jmp`.
const STAMP: u32 = 27;
/// Where the unit's word begins, for whoever asks: one of the `nop`s.
const NOPS: u32 = STAMP - 3;
/// What a word is said to be when somebody asks which ways are taken: `cbz x0` to itself.
const BRANCH: u32 = 0xb400_0000;

fn translate(word: u32, target: i64, from: u64, version: u32) -> Unit {
    let mut code = vec![0; 8];
    code.extend(from.to_le_bytes());
    code.extend(version.to_le_bytes());
    code.extend((target as i32).to_le_bytes());
    code.extend([0x90; 3]);
    code.extend([JMP, 0, 0, 0, 0]);
    Unit {
        code,
        used: core::iter::once(word..word + 1).collect(),
        entries: vec![EntryPoint { word, host: 0 }],
        side: vec![Row {
            host: NOPS,
            word,
            len: 1,
            flags: FlagsAt::Saved,
            map: MapId::PLAN,
            commit: 0,
            enter: false,
        }],
        exits: vec![Exit {
            host: STAMP,
            target,
        }],
        relocs: vec![Reloc::GuestPc {
            at: 0,
            add: i64::from(word) * 4,
        }],
        ..Unit::default()
    }
}

struct Vcpu<'a> {
    cache: &'a Cache,
    guest: &'a Guest,
    marks: &'static MarkSet,
    at: At,
    number: usize,
    /// Whether there are several programs.
    is_marking: bool,
    space: usize,
    /// The frames that a walk of its own has led to, by the page, in each space.
    found: [[u64; PAGES as usize]; SPACES],
    random: Random,
    linked: u64,
    followed: u64,
    looked_up: u64,
    kept: u64,
}

impl Vcpu<'_> {
    fn quiet(&self) {
        self.cache.quiet(self.number);
    }

    /// A walk to a page's frame.
    fn walk(&mut self, page: u64) -> u64 {
        let map = self.guest.maps[self.space][page as usize].load(Ordering::SeqCst);
        self.found[self.space][page as usize] |= 1 << (map & 0xff);
        map & 0xff
    }

    /// Whether it may run what it has found since it was quiet.
    fn go_in(&self) -> bool {
        self.cache.go_in(self.number);
        std::sync::atomic::fence(Ordering::SeqCst);
        self.cache.missed(self.number).is_none()
    }

    fn come_out(&self) {
        self.cache.come_out(self.number);
    }

    fn find(&mut self, key: &Key, word: u32, since: Moment) -> Option<Found> {
        let cache = self.cache;
        cache.find(self.number, key, word, since, |pages| {
            for page in pages {
                let is_there = self.walk(page_of(page.key.va_page)) == page.key.frame;
                page.found = is_there.then_some(Mapping::PAGE);
            }
        })
    }

    fn random_pc(&mut self) -> u64 {
        va(self.random.below(PAGES)) + self.random.below(WORDS.into()) * 4
    }

    /// Finds or makes the code of `pc`. It is quiet when it has to wait for room.
    fn get(&mut self, pc: u64) -> Found {
        let (page, word) = (page_of(pc), (pc % PAGE / 4) as u32);
        let mut tries = 0;
        loop {
            let since = self.cache.now();
            let frame = self.walk(page);
            let version = self.guest.bytes[frame as usize].load(Ordering::SeqCst);
            let key = Key {
                frame,
                va_page: va(page),
                ctx: Ctx(0),
            };
            if let Some(found) = self.find(&key, word, since) {
                return found;
            }
            self.cache
                .compare(key.frame, since, &[version; WORDS as usize]);
            if let Some(found) = self.find(&key, word, since) {
                self.kept += 1;
                return found;
            }
            if self.random.below(4) == 0 {
                std::thread::yield_now();
            }
            let next = self.random_pc();
            let target = next.wrapping_sub(key.va_page).cast_signed();
            let unit = translate(word, target, frame, version);
            let unit = Image::new(&unit, &[version; WORDS as usize]).unwrap();
            match self.cache.place(key, since, None, &unit, &self.at) {
                Ok(_) | Err(PlaceError::Overtaken) => {}
                Err(PlaceError::Full) => {
                    self.cache.make_room(Ctx(0), tries);
                    tries += 1;
                    self.quiet();
                    std::thread::yield_now();
                }
                Err(error) => panic!("{error:?}"),
            }
        }
    }

    /// Runs the unit at `host`, which must be the code of `pc`. Returns where its jump goes, by ARM
    /// address if that is known, and host address.
    fn run(&mut self, host: u64, pc: u64) -> u64 {
        if self.random.below(16) == 0 {
            // The host takes the CPU away for a while, with the unit's address in its hands.
            loses_its_cpu(8);
        }
        let page = page_of(pc) as usize;
        let settled = &self.guest.maps_settled[self.space][page];
        let floor = settled.load(Ordering::SeqCst);
        let versions = self
            .guest
            .bytes_settled
            .each_ref()
            .map(|v| v.load(Ordering::SeqCst));
        // SAFETY: a unit's stamp. If the cache is right nobody writes it while this vCPU is here.
        let (at, frame, version) = unsafe { (host as *const (u64, u64, u32)).read_volatile() };
        assert_eq!(at, pc, "another unit's code");
        // Without the lock where it fails, or all others would fail at that.
        let is_now = {
            let frames = self.guest.frames[self.space][page].lock().unwrap();
            frames[floor as usize..].contains(&frame)
        };
        assert!(is_now, "an old mapping's code");
        let has_found = self.found[self.space][page] >> frame & 1 != 0;
        assert!(has_found || !self.is_marking, "what others have found");
        assert!(version >= versions[frame as usize], "old bytes' code");
        #[cfg(feature = "checks")]
        if self.random.below(4) == 0 {
            let words = [version; WORDS as usize];
            let looked = self.cache.look_over(host, &self.at, |_| &words);
            assert!(matches!(looked, Some((_, _, None))), "{looked:x?}");
            let turn = self.random.below(64) as usize;
            assert_eq!(self.cache.look_over_table(Ctx(0), turn), None);
        }
        let nop = host + u64::from(NOPS);
        // SAFETY: an instruction's first byte, which the cache writes with atomic stores.
        let byte = unsafe { &*(nop as *const AtomicU8) }.load(Ordering::Acquire);
        assert!(matches!(byte, 0x90 | INT3), "{byte:#x} is neither");
        // SAFETY: this vCPU is in the unit.
        let goes_on = byte != INT3 || unsafe { self.cache.pass(nop) };
        assert!(goes_on, "nobody put an int3 there");
        // SAFETY: the jump's displacement, which the cache writes with atomic stores.
        let distance = unsafe { &*((host + u64::from(STAMP) + 1) as *const AtomicU32) };
        let distance = distance.load(Ordering::Acquire).cast_signed();
        (host + u64::from(STAMP) + 5).wrapping_add_signed(distance.into())
    }

    /// The unit behind what is at `at`, if that is a gate in front of the code of `pc`. `None` if it is shut.
    fn pass(&self, at: u64, pc: u64) -> Option<u64> {
        // SAFETY: a gate's bytes, or a unit's, all written before anything led here.
        let bytes = unsafe { (at as *const [u8; 13]).read_volatile() };
        let [
            0x80,
            0xbd,
            f0,
            f1,
            f2,
            f3,
            0,
            0x0f,
            jump @ (0x84 | 0x85),
            to @ ..,
        ] = bytes
        else {
            return Some(at);
        };
        let (behind, distance) = (at + 13, u32::from_le_bytes(to).cast_signed());
        let to = behind.wrapping_add_signed(distance.into());
        // One in front of a unit is open to what follows.
        let (open, shut) = if jump == 0x84 {
            (behind, to)
        } else {
            (to, behind)
        };
        // SAFETY: the same.
        let its = unsafe { ((shut + 2) as *const u64).read_unaligned() };
        assert_eq!(its, pc, "a gate to elsewhere");
        let byte = u32::from_le_bytes([f0, f1, f2, f3]);
        let number = byte - MARKED;
        let is_open = self.marks[number as usize].load(Ordering::SeqCst) != 0;
        is_open.then_some(open)
    }

    /// Returns how often it linked, followed an exit, looked up, and kept what a comparison found the same.
    fn go(&mut self) -> [u64; 4] {
        let mut last = va(0);
        while !self.guest.is_over() {
            if self.guest.is_ahead() {
                // Nobody waits for it meanwhile, so the changes catch up at once.
                self.cache.away(self.number);
                std::thread::yield_now();
                continue;
            }
            self.quiet();
            // Every other turn goes on where the last one began, as what a vCPU has found is mostly gone by the time that it comes
            // to the same place by chance.
            let goes_on = self.random.below(2) == 0;
            if self.is_marking && !goes_on {
                self.space = self.random.below(SPACES as u64) as usize;
            }
            self.cache.go_to(self.number, id(self.space));
            self.quiet();
            if self.random.below(16) == 0 {
                // A `TLBI` of its own, for the program or for all.
                let all = SpaceId::own(0, 0)..=SpaceId::GLOBAL;
                let its = id(self.space);
                let spaces = [its..=its, all][self.random.below(2) as usize].clone();
                // What one for a range takes may all come back at the next gate.
                let ranges = [0..=u64::MAX, 0..=va(PAGES)];
                let range = ranges[self.random.below(2) as usize].clone();
                self.cache.forget(Some(self.number), spaces, range);
            }
            if self.random.below(64) == 0 {
                self.cache.drop_table(Ctx(0));
                self.quiet();
            }
            let Some(table) = self.cache.table(Ctx(0)) else {
                self.cache.drop_table(Ctx(0));
                self.quiet();
                std::thread::yield_now();
                continue;
            };
            // Only now: while the memory of tables waits for a vCPU that has lost its CPU, others come by here thousands of times.
            self.guest.turns.fetch_add(1, Ordering::Relaxed);
            if self.random.below(4) == 0 {
                // The host takes the CPU away for a while, with a table that is not to become another space's.
                loses_its_cpu(self.random.below(32));
            }
            let mut pc = if goes_on { last } else { self.random_pc() };
            last = pc;
            // As translated code does, or as the runtime does for it.
            let by_itself = self.random.below(2) == 0;
            let known = if by_itself {
                let entry = (table.at + (pc << 2 & table.mask)) as *mut Entry;
                // SAFETY: inside the table by its mask.
                let entry = unsafe { load_16(NonNull::new(entry).unwrap()) };
                (entry.pc == pc).then_some(entry.host)
            } else {
                self.cache.look_up(table, pc)
            };
            let mut host = match known.and_then(|at| self.pass(at, pc)) {
                Some(host) => {
                    self.looked_up += 1;
                    host
                }
                None => {
                    // SAFETY: it was quiet at the start of the turn, and will be at the next.
                    let known = unsafe { self.cache.follow_in(self.number, table, pc) };
                    let found = known.unwrap_or_else(|| {
                        let found = self.get(pc);
                        self.cache.enter(table, found);
                        found
                    });
                    found.host
                }
            };
            let mut inside = false;
            for _ in 0..self.random.below(12) {
                while !inside {
                    inside = self.go_in();
                    if !inside {
                        self.come_out();
                        self.quiet();
                        host = self.get(pc).host;
                    }
                }
                let next = self.run(host, pc);
                // SAFETY: a stub's bytes, written before the unit could be found, or a unit's.
                let stub = unsafe { (next as *const u8).read_volatile() };
                // No unit begins with such an address.
                if stub == CALL {
                    self.come_out();
                    inside = false;
                    assert!(next - host < 64, "another unit's stub");
                    let exit = ExitId(next + 5);
                    // SAFETY: it read the exit from the unit it is in.
                    let (to, awake) = unsafe { self.cache.follow(self.number, exit) }.unwrap();
                    pc = to;
                    if let Some(to) = awake {
                        self.followed += 1;
                        host = to.host;
                        continue;
                    }
                    let page = page_of(pc);
                    if page >= PAGES
                        || pc % PAGE >= u64::from(WORDS) * 4
                        || pc - pc % PAGE != va(page)
                    {
                        // The unit was made for another address.
                        break;
                    }
                    let since = self.cache.now();
                    let key = Key {
                        frame: self.walk(page),
                        va_page: pc & !(PAGE - 1),
                        ctx: Ctx(0),
                    };
                    // Making it might be quiet, after which the exit has no meaning.
                    match self.find(&key, (pc % PAGE / 4) as u32, since) {
                        Some(to) => {
                            self.linked += u64::from(self.cache.link(exit, to));
                            host = to.host;
                        }
                        None => host = self.get(pc).host,
                    }
                } else {
                    // The jump goes to a unit, or a gate: take its word for the address, and hold it to that.
                    // SAFETY: a unit's stamp, as in `run`.
                    let goes = unsafe { ((host + 20) as *const i32).read_volatile() };
                    pc = (pc & !(PAGE - 1)).wrapping_add_signed(goes.into());
                    let Some(next) = self.pass(next, pc) else {
                        break;
                    };
                    // SAFETY: the same.
                    let there = unsafe { (next as *const u64).read_volatile() };
                    assert_eq!(there, pc, "a link that goes elsewhere");
                    assert!(
                        page_of(pc) < PAGES && pc % PAGE < u64::from(WORDS) * 4,
                        "no unit"
                    );
                    host = next;
                }
            }
            self.come_out();
        }
        self.cache.away(self.number);
        [self.linked, self.followed, self.looked_up, self.kept]
    }
}

/// Changes bytes and mappings the way the guest's kernel does: write, drop, wait for the `dsb`.
/// It keeps to the vCPUs' pace, one change for each turn, as long as they run.
fn change(cache: &Cache, guest: &Guest) {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let finish = |moment| {
        while !cache.let_go(moment) {
            std::thread::yield_now();
        }
    };
    let mut done = 0;
    while !guest.is_over() {
        guest.changes.store(done, Ordering::Relaxed);
        if done > guest.turns.load(Ordering::Relaxed) {
            std::thread::yield_now();
            continue;
        }
        done += 1;
        if random.below(2) == 0 {
            let frame = random.below(FRAMES) as usize;
            // Every other time the same bytes are written again.
            let new = random.below(2) as u32;
            let version = guest.bytes[frame].fetch_add(new, Ordering::SeqCst) + new;
            if random.below(4) == 0 {
                finish(cache.drop_changed(|key, _, to| {
                    to.fill(guest.bytes[key.frame as usize].load(Ordering::SeqCst));
                    true
                }));
            } else {
                finish(cache.drop_frame(frame as u64));
            }
            guest.bytes_settled[frame].store(version, Ordering::SeqCst);
        } else {
            let space = random.below(SPACES as u64) as usize;
            let page = random.below(PAGES);
            let map = &guest.maps[space][page as usize];
            let generation = (map.load(Ordering::SeqCst) >> 8) + 1;
            // Mostly what others have there as well, or one that is somewhere else.
            let frame = [page, page, random.below(FRAMES)][random.below(3) as usize];
            let frames = &guest.frames[space][page as usize];
            frames.lock().unwrap().push(frame);
            map.store(mapping(generation, frame), Ordering::SeqCst);
            let at = va(page)..=va(page) + 3;
            // As a kernel does it, which knows the ASID only.
            let asid = SpaceId::all_of(asid(space));
            finish(match random.below(8) {
                0 => cache.forget(None, asid, 0..=u64::MAX),
                1 => cache.unmark(None, at),
                2 => cache.unmark(None, 0..=u64::MAX),
                3 => cache.forget(None, id(space)..=id(space), 0..=u64::MAX),
                _ => cache.unmark(Some(&asid), at),
            });
            let settled = &guest.maps_settled[space][page as usize];
            settled.store(generation, Ordering::SeqCst);
        }
    }
}

#[test]
fn no_vcpu_runs_what_was_dropped() {
    run(false);
}

#[test]
fn no_vcpu_runs_what_was_dropped_where_each_has_marks() {
    run(true);
}

/// Rounds until enough has happened that a fault would have shown. One is mostly enough. Where other work has the host's CPUs, the threads
/// take turns in long pieces, and less of one's work falls into another's.
fn run(is_marking: bool) {
    const ROUNDS: u64 = 10;
    let (mut did, mut taken_over, mut passed) = ([0; 4], 0, 0);
    for number in 0..ROUNDS {
        let (more, [taken, stops]) = round(is_marking, number);
        did = core::array::from_fn(|what| did[what] + more[what]);
        taken_over += taken;
        passed += stops;
        let [linked, followed, looked_up, kept] = did;
        // Each is a third of what it usually is, or less. Without marks a page is taken over only in the short time that it is
        // asleep, which is chance.
        if linked > 2_000
            && followed > 4_000
            && looked_up > 30
            && kept > 100
            && passed > 200
            && (!is_marking || taken_over > 200)
        {
            return;
        }
    }
    panic!(
        "too little happened in {ROUNDS} rounds: {did:?}, {taken_over} pages were taken over, {passed} stops passed"
    );
}

/// How often the vCPUs linked, followed an exit, looked up, and kept what a comparison found the same, the pages taken over
/// and the stops that they came to.
fn round(is_marking: bool, number: u64) -> ([u64; 4], [u64; 2]) {
    let seeds = number << 16;
    let level = || Level {
        code: area(CODE),
        tables: area(TABLES * ENTRIES as usize * size_of::<Entry>()),
    };
    let (user, kernel) = (level(), level());
    let link = user.code.run(0);
    let notes = NOTES + if is_marking { CHUNK } else { 0 };
    // There may be fewer CPUs than threads. One that only spins keeps the CPU from whoever has the lock.
    let cache = Cache::new(user, kernel, VCPUS, ENTRIES).waiting_by(Waits {
        name: || 1,
        pause: |_| std::thread::yield_now(),
    });
    let mut cache = cache.taking(notes);
    let marks: [_; VCPUS] = core::array::from_fn(|_| marks());
    if is_marking {
        cache = cache.marking(marks.into());
    }
    let map = || core::array::from_fn(|page| AtomicU64::new(mapping(0, page as u64)));
    let guest = Guest {
        bytes: Default::default(),
        bytes_settled: Default::default(),
        maps: core::array::from_fn(|_| map()),
        maps_settled: Default::default(),
        frames: core::array::from_fn(|_| {
            core::array::from_fn(|page| Mutex::new(vec![page as u64]))
        }),
        stop: AtomicBool::new(false),
        turns: AtomicU64::new(0),
        changes: AtomicU64::new(0),
    };
    std::thread::scope(|scope| {
        let vcpus: [_; VCPUS] = core::array::from_fn(|number| {
            let (cache, guest) = (&cache, &guest);
            scope.spawn(move || {
                let random = Random(seeds + number as u64 + 1);
                let (linked, followed, looked_up) = (0, 0, 0);
                let at = At(link);
                let mut vcpu = Vcpu {
                    cache,
                    guest,
                    marks: marks[number],
                    at,
                    number,
                    is_marking,
                    space: 0,
                    found: Default::default(),
                    random,
                    linked,
                    followed,
                    looked_up,
                    kept: 0,
                };
                // A failed vCPU must not leave the others waiting for its `quiet`.
                let went = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| vcpu.go()));
                cache.come_out(number);
                cache.away(number);
                if went.is_err() {
                    guest.stop.store(true, Ordering::Relaxed);
                }
                went
            })
        });
        // Others drop the same at once, for no reason. They keep to the vCPUs' pace: where those have few CPUs, nothing
        // would stay in a table long enough to be found there.
        for seed in 1..=2 {
            let (cache, guest) = (&cache, &guest);
            scope.spawn(move || {
                let mut random = Random((seeds + seed) << 32);
                let mut next = 0;
                while !guest.is_over() {
                    let turns = guest.turns.load(Ordering::Relaxed);
                    if turns < next {
                        std::thread::yield_now();
                        continue;
                    }
                    next = turns + PACE;
                    let _: Moment = match random.below(4) {
                        0 => cache.drop_frame(random.below(FRAMES)),
                        n => cache.forget(None, SpaceId::all_of((n % 2) as u16), 0..=u64::MAX),
                    };
                    std::thread::yield_now();
                }
            });
        }
        // And one looks which ways are taken.
        let (looks, seen) = (&cache, &guest);
        scope.spawn(move || {
            let (mut last, mut turns) = (None, 0);
            while !seen.is_over() {
                last = looks.next_page(last.as_ref());
                if let Some(key) = &last {
                    looks.go_by(key, &mut || ());
                    let words = [BRANCH; WORDS as usize];
                    looks.stop_at_ways(key, &words, [&Words::NONE; 2], &mut || ());
                }
                turns += 1;
                if turns > seen.turns.load(Ordering::Relaxed) {
                    std::thread::yield_now();
                }
            }
        });
        change(&cache, &guest);
        let did = vcpus.map(|vcpu| vcpu.join().unwrap().unwrap());
        let all = core::array::from_fn(|what| did.iter().map(|did| did[what]).sum());
        (all, [cache.tally().taken_over, cache.stops_passed() as u64])
    })
}
