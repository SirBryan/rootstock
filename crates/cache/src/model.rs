//! Several vCPUs run, link and look up units in a small area while others change the bytes and the
//! mappings the units were made from. No CPU executes the code: each vCPU here is a thread that reads
//! a unit's stamp, follows its jump, and checks that what it is in is what it may be in.
extern crate std;

use core::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::vec;

use unit::{Exit, JMP, Reloc, Unit};

use super::*;
use crate::area::load_16;
use crate::chunks::CHUNK;
use crate::queue::BLOCK;
use crate::tests::{At, FLAGS, area};

const VCPUS: usize = 4;
/// Turns of the vCPUs between two drops of a thread that drops for no reason.
const PACE: u64 = 8;
/// More than there are tables for, so that these go from one space to another.
const SPACES: u32 = 4;
const REGIONS: u32 = 2;
/// Who has mappings of their own: the spaces, then the regions.
const OWNERS: usize = (SPACES + REGIONS) as usize;
const TABLES: usize = 3;
/// Of a table for a space's own code, and of a region's.
const ENTRIES: [u32; 2] = [16, 32];
const PAGES: u64 = 8;
/// From this one on they may be a region's, in two parts.
const SHARED: u64 = 4;
const PARTS: u64 = 3;
const FRAMES: u64 = 12;
const WORDS: u32 = 4;
/// Too little for every unit there can be, so memory is used again all the time.
const CODE: usize = 64 * 60;
/// Now this runs out first, now the code area.
const NOTES: usize = 5 * CHUNK + BLOCK + 20 * 700;

/// The address of a page.
fn va(page: u64) -> u64 {
    let part = if page < SHARED {
        0
    } else {
        1 + (page - SHARED) / 2
    };
    (part << SpaceId::PART_BITS) + page * PAGE
}

/// The page with this address.
fn page_of(pc: u64) -> u64 {
    pc % (1 << SpaceId::PART_BITS) / PAGE
}

/// Where a vCPU is.
#[derive(Clone, Copy)]
struct Space {
    /// Two of them have one ASID, with other tables.
    own: u32,
    region: u32,
}

/// Whether a vCPU's part is the region's: how often that was so, and in the lowest bit whether it is now.
#[derive(Default)]
struct Flag {
    now: AtomicU64,
    /// What is over for certain.
    settled: AtomicU64,
}

impl Flag {
    fn is_set(&self) -> bool {
        self.now.load(Ordering::SeqCst) & 1 != 0
    }
}

impl Space {
    fn random(random: &mut Random) -> Space {
        Space {
            own: random.below(SPACES.into()) as u32,
            region: random.below(REGIONS.into()) as u32,
        }
    }

    fn asid(self) -> u16 {
        (self.own / 2) as u16
    }

    fn id(self) -> SpaceId {
        SpaceId::own(self.asid(), (self.own % 2) as u8).within(self.region as u8 + 1)
    }

    /// Whose mapping the pages of a part have, and the space of their code, if it is the region's or not.
    fn of(self, is_shared: bool) -> (usize, SpaceId) {
        if !is_shared {
            (self.own as usize, self.id())
        } else {
            let region = SpaceId::region(self.region as u8 + 1);
            ((SPACES + self.region) as usize, region)
        }
    }
}

/// Of a mapping that is for every ASID, though the page is a program's own.
const FOR_ALL: u64 = 0x80;

/// A page's mapping: how often it changed, and the frame, with or without [`FOR_ALL`].
fn mapping(generation: u64, frame: u64) -> u64 {
    generation << 8 | frame
}

/// What a walk says that began after `since` and found this mapping.
fn walk(since: Moment, map: u64) -> Walk {
    Walk {
        since,
        for_all: map & FOR_ALL != 0,
    }
}

/// The guest: what is written now, and what a finished drop has made certain.
struct Guest {
    bytes: [AtomicU32; FRAMES as usize],
    bytes_settled: [AtomicU32; FRAMES as usize],
    maps: [[AtomicU64; PAGES as usize]; OWNERS],
    maps_settled: [[AtomicU64; PAGES as usize]; OWNERS],
    /// The frame of each generation of a mapping.
    frames: [[Mutex<Vec<u64>>; PAGES as usize]; OWNERS],
    /// Of each vCPU and part.
    flags: [[Flag; PARTS as usize]; VCPUS],
    stop: AtomicBool,
    /// Turns of all vCPUs.
    turns: AtomicU64,
    /// vCPUs that have run enough, or failed.
    enough: AtomicUsize,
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

/// 8 bytes ARM address, 8 bytes frame and the region it is of, 4 bytes of the frame's version, 4 bytes for how far the exit goes from the page's
/// start, `nop`s, `jmp`.
const STAMP: u32 = 27;

/// Whether the unit of this word goes to [`Stub::Lookup`] by itself once its jump may not be linked.
fn asks_itself(word: u32) -> bool {
    word % 2 == 1
}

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
        exits: vec![Exit {
            host: STAMP,
            target,
            in_rax: asks_itself(word),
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
    at: At,
    number: usize,
    space: Space,
    random: Random,
    linked: u64,
    followed: u64,
    looked_up: u64,
    kept: u64,
    /// Jumps that went to [`Stub::Lookup`].
    asked: u64,
}

impl Vcpu<'_> {
    fn quiet(&self) {
        self.cache.quiet(self.number);
    }

    /// Whether this vCPU may enter its region's code at any address, as one of a unit that was made for another may be.
    fn may(&self, pc: u64) -> bool {
        u64::from(SpaceId::part(pc)) < PARTS && self.flag(pc).is_set()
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

    fn flag(&self, pc: u64) -> &Flag {
        &self.guest.flags[self.number][(pc >> SpaceId::PART_BITS) as usize]
    }

    fn random_pc(&mut self) -> u64 {
        va(self.random.below(PAGES)) + self.random.below(WORDS.into()) * 4
    }

    /// Finds or makes the code of `pc`. It is quiet when it has to wait for room.
    fn get(&mut self, pc: u64) -> Found {
        let (page, word) = (page_of(pc), (pc % PAGE / 4) as u32);
        loop {
            let since = self.cache.now();
            let (owner, space) = self.space.of(self.flag(pc).is_set());
            let map = self.guest.maps[owner][page as usize].load(Ordering::SeqCst);
            let (frame, walk) = (map % FOR_ALL, walk(since, map));
            let version = self.guest.bytes[frame as usize].load(Ordering::SeqCst);
            let key = Key {
                frame,
                va_page: va(page),
                ctx: Ctx(0),
                space,
            };
            if let Some(found) = self.cache.find(&key, word, walk) {
                return found;
            }
            self.cache
                .compare(key.frame, since, &[version; WORDS as usize]);
            if let Some(found) = self.cache.find(&key, word, walk) {
                self.kept += 1;
                return found;
            }
            if self.random.below(4) == 0 {
                std::thread::yield_now();
            }
            let next = self.random_pc();
            let target = next.wrapping_sub(key.va_page).cast_signed();
            // A space's own goes from one space to another.
            let owner = if owner < SPACES as usize {
                OWNERS
            } else {
                owner
            };
            let from = (owner as u64) << 8 | frame;
            let unit = translate(word, target, from, version);
            let unit = Image::new(&unit, &[version; WORDS as usize]).unwrap();
            match self.cache.place(key, walk, None, &unit, &self.at) {
                Ok(_) | Err(PlaceError::Overtaken) => {}
                Err(PlaceError::Full) => {
                    self.cache.make_room(Ctx(0));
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
            for _ in 0..8 {
                std::thread::yield_now();
            }
        }
        let page = page_of(pc) as usize;
        let owners = [false, true].map(|is_shared| self.space.of(is_shared).0);
        let floors = owners.map(|owner| {
            let settled = &self.guest.maps_settled[owner][page];
            settled.load(Ordering::SeqCst)
        });
        let flag = self.flag(pc);
        let was_shared = flag.settled.load(Ordering::SeqCst);
        let versions = self
            .guest
            .bytes_settled
            .each_ref()
            .map(|v| v.load(Ordering::SeqCst));
        // SAFETY: a unit's stamp. If the cache is right nobody writes it while this vCPU is here.
        let (at, from, version) = unsafe { (host as *const (u64, u64, u32)).read_volatile() };
        assert_eq!(at, pc, "another unit's code");
        let frame = from & 0xff;
        let owner = (from >> 8) as usize;
        let is_shared = owner == owners[1];
        let owner = if owner == OWNERS { owners[0] } else { owner };
        assert!(is_shared || owner == owners[0], "another region's code");
        if is_shared {
            let now = flag.now.load(Ordering::SeqCst);
            assert!(was_shared < now | 1, "the part is no more the region's");
        }
        let frames = self.guest.frames[owner][page].lock().unwrap();
        let now = &frames[floors[usize::from(is_shared)] as usize..];
        assert!(now.contains(&frame), "an old mapping's code");
        assert!(version >= versions[frame as usize], "old bytes' code");
        // SAFETY: the jump's displacement, which the cache writes with atomic stores.
        let distance = unsafe { &*((host + u64::from(STAMP) + 1) as *const AtomicU32) };
        let distance = distance.load(Ordering::Acquire).cast_signed();
        (host + u64::from(STAMP) + 5).wrapping_add_signed(distance.into())
    }

    /// The unit behind what is at `at`, if that is a gate. `None` if it is shut.
    fn pass(&self, at: u64) -> Option<u64> {
        // SAFETY: a gate's bytes, or a unit's, all written before anything led here.
        let bytes = unsafe { (at as *const [u8; 13]).read_volatile() };
        let [0x80, 0xbd, f0, f1, f2, f3, 0, 0x0f, 0x85, to @ ..] = bytes else {
            return Some(at);
        };
        let part = u32::from_le_bytes([f0, f1, f2, f3]) - FLAGS;
        let flag = &self.guest.flags[self.number][part as usize];
        let distance = u32::from_le_bytes(to).cast_signed();
        flag.is_set()
            .then(|| (at + 13).wrapping_add_signed(distance.into()))
    }

    fn go(&mut self) {
        let mut enough = false;
        for turn in 0.. {
            if !enough
                && self.linked >= 100
                && self.followed >= 100
                && self.looked_up >= 25
                && self.kept.min(self.asked) >= 10
            {
                enough = true;
                self.guest.enough.fetch_add(1, Ordering::Relaxed);
            }
            self.guest.turns.fetch_add(1, Ordering::Relaxed);
            if turn % 64 == 0 && self.guest.stop.load(Ordering::Relaxed) {
                break;
            }
            self.space = Space::random(&mut self.random);
            self.quiet();
            // Another program: its tables may lead to other parts of the region's.
            for part in 1..PARTS {
                let to = self.random.below(4) != 0;
                let flag = &self.guest.flags[self.number][part as usize];
                let next = (flag.now.load(Ordering::SeqCst) | 1) + 1;
                flag.now.store(next + u64::from(to), Ordering::SeqCst);
                if !to {
                    flag.settled.fetch_max(next + 1, Ordering::SeqCst);
                }
            }
            let Some(tables) = self.cache.tables(self.number, self.space.id(), Ctx(0)) else {
                self.cache.drop_tables();
                self.quiet();
                std::thread::yield_now();
                continue;
            };
            if self.random.below(4) == 0 {
                // The host takes the CPU away for a while, with a table that is not to become another space's.
                for _ in 0..self.random.below(32) {
                    std::thread::yield_now();
                }
            }
            let mut pc = self.random_pc();
            // As translated code does, or as the runtime does for it.
            let by_itself = self.random.below(2) == 0;
            let known = tables.iter().find_map(|&table| {
                if !by_itself {
                    // Another of the program's units may ask for the same.
                    if self.random.below(2) == 0 {
                        self.cache.enter_shared(tables, pc);
                    }
                    return self.cache.look_up(table, pc);
                }
                let entry = (table.at + (pc << 2 & table.mask)) as *mut Entry;
                // SAFETY: inside the table by its mask.
                let entry = unsafe { load_16(NonNull::new(entry).unwrap()) };
                (entry.pc == pc).then_some(entry.host)
            });
            let mut host = match known.and_then(|at| self.pass(at)) {
                Some(host) => {
                    self.looked_up += 1;
                    host
                }
                None => {
                    // SAFETY: it was quiet at the start of the turn, and will be at the next.
                    let known = unsafe { self.cache.follow_in(tables, pc, |pc| self.may(pc)) };
                    let found = known.unwrap_or_else(|| {
                        let found = self.get(pc);
                        let [own, shared] = tables;
                        let entered = self.cache.enter(shared, found);
                        if !entered || self.random.below(2) == 0 {
                            self.cache.enter(own, found);
                        }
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
                if [self.at.0, self.at.gates().map_or(0, |gates| gates.lookup)].contains(&next) {
                    assert!(asks_itself((pc % PAGE / 4) as u32), "it has no address");
                    self.asked += 1;
                    break;
                }
                // SAFETY: a stub's bytes, written before the unit could be found, or a unit's.
                let stub = unsafe { (next as *const [u8; 5]).read_volatile() };
                // No unit begins with such an address.
                if stub[0] == 0xb8 {
                    self.come_out();
                    inside = false;
                    assert!(next - host < 64, "another unit's stub");
                    let exit = ExitId(u32::from_le_bytes(stub[1..].try_into().unwrap()));
                    // SAFETY: it read the exit from the unit it is in.
                    let (to, awake) =
                        unsafe { self.cache.follow(exit, |pc| self.may(pc)) }.unwrap();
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
                    let page = pc & !(PAGE - 1);
                    let (owner, space) = self.space.of(self.flag(pc).is_set());
                    let map = &self.guest.maps[owner][page_of(pc) as usize];
                    let map = map.load(Ordering::SeqCst);
                    let key = Key {
                        frame: map % FOR_ALL,
                        va_page: page,
                        ctx: Ctx(0),
                        space,
                    };
                    // Making it might be quiet, after which the exit has no meaning.
                    let walk = walk(since, map);
                    match self.cache.find(&key, (pc % PAGE / 4) as u32, walk) {
                        Some(to) => {
                            self.linked += u64::from(self.cache.link(exit, to));
                            host = to.host;
                        }
                        None => host = self.get(pc).host,
                    }
                } else {
                    // The jump goes to a unit, or a gate: take its word for the address, and hold it to that.
                    let Some(next) = self.pass(next) else {
                        break;
                    };
                    // SAFETY: a unit's stamp, as in `run`.
                    let there = unsafe { (next as *const u64).read_volatile() };
                    // SAFETY: the same.
                    let goes = unsafe { ((host + 20) as *const i32).read_volatile() };
                    pc = (pc & !(PAGE - 1)).wrapping_add_signed(goes.into());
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
    }
}

/// Changes bytes and mappings the way the guest's kernel does: write, drop, wait for the `dsb`.
/// It goes on until every vCPU has run enough beside it.
fn change(cache: &Cache, guest: &Guest, changes: u32) {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let finish = |moment| {
        while !cache.let_go(moment) {
            std::thread::yield_now();
        }
    };
    for done in 0.. {
        if done >= changes && guest.enough.load(Ordering::Relaxed) >= VCPUS {
            return;
        }
        if random.below(4) == 0 {
            let vcpu = &guest.flags[random.below(VCPUS as u64) as usize];
            let flag = &vcpu[1 + random.below(PARTS - 1) as usize];
            let now = flag.now.load(Ordering::SeqCst);
            // Unless the vCPU itself is about to change it.
            let taken = now & 1 != 0
                && flag
                    .now
                    .compare_exchange(now, now & !1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok();
            if taken {
                finish(cache.moment());
                flag.settled.fetch_max(now, Ordering::SeqCst);
            }
        } else if random.below(2) == 0 {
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
            let (space, page) = (Space::random(&mut random), random.below(PAGES));
            let is_shared = page >= SHARED && random.below(2) == 0;
            let (owner, code) = space.of(is_shared);
            let map = &guest.maps[owner][page as usize];
            let before = map.load(Ordering::SeqCst);
            let generation = (before >> 8) + 1;
            let frame = random.below(FRAMES);
            let frames = &guest.frames[owner][page as usize];
            frames.lock().unwrap().push(frame);
            let for_all = if !is_shared && random.below(4) == 0 {
                FOR_ALL
            } else {
                0
            };
            map.store(mapping(generation, frame | for_all), Ordering::SeqCst);
            let at = va(page)..=va(page) + 3;
            let asid = SpaceId::all_of(space.asid());
            finish(match random.below(8) {
                // What is a region's goes by its name alone.
                _ if is_shared => cache.drop_mapping(Some(code..=code), at),
                // For what is for all any ASID will do, one that no program has too.
                4..8 if before & FOR_ALL != 0 => {
                    let other = random.below((SPACES / 2 + 1).into()) as u16;
                    cache.drop_mapping(Some(SpaceId::all_of(other)), at)
                }
                1 => cache.drop_mapping(None, at),
                // Page by page, with the vCPUs going on between two of them.
                2 => cache.drop_mapping(None, 0..=u64::MAX),
                // As a kernel does it, which knows the ASID only.
                3 => cache.drop_mapping(Some(asid), at),
                0 => cache.drop_spaces(asid),
                4 => cache.drop_spaces(space.id().in_any()),
                _ => cache.drop_mapping(Some(space.id().in_any()), at),
            });
            let settled = &guest.maps_settled[owner][page as usize];
            settled.store(generation, Ordering::SeqCst);
        }
    }
}

#[test]
fn no_vcpu_runs_what_was_dropped() {
    let level = || Level {
        code: area(CODE),
        tables: area(
            (TABLES * ENTRIES[0] as usize + REGIONS as usize * ENTRIES[1] as usize)
                * size_of::<Entry>(),
        ),
    };
    let (user, kernel) = (level(), level());
    // Where no unit is.
    let link = user.code.run(0) - 0x1000;
    let cache = Cache::new(user, kernel, VCPUS, ENTRIES).taking(NOTES);
    let map = || core::array::from_fn(|page| AtomicU64::new(mapping(0, page as u64)));
    let guest = Guest {
        bytes: Default::default(),
        bytes_settled: Default::default(),
        maps: core::array::from_fn(|_| map()),
        maps_settled: Default::default(),
        frames: core::array::from_fn(|_| {
            core::array::from_fn(|page| Mutex::new(vec![page as u64]))
        }),
        flags: Default::default(),
        stop: AtomicBool::new(false),
        turns: AtomicU64::new(0),
        enough: AtomicUsize::new(0),
    };
    std::thread::scope(|scope| {
        let vcpus: [_; VCPUS] = core::array::from_fn(|number| {
            let (cache, guest) = (&cache, &guest);
            scope.spawn(move || {
                let random = Random(number as u64 + 1);
                let (linked, followed, looked_up) = (0, 0, 0);
                let space = Space { own: 0, region: 0 };
                let at = At(link);
                let mut vcpu = Vcpu {
                    cache,
                    guest,
                    at,
                    number,
                    space,
                    random,
                    linked,
                    followed,
                    looked_up,
                    kept: 0,
                    asked: 0,
                };
                // A failed vCPU must not leave the others waiting for its `quiet`.
                let went = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| vcpu.go()));
                cache.come_out(number);
                cache.away(number);
                if went.is_err() {
                    guest.enough.store(VCPUS, Ordering::Relaxed);
                }
                went
            })
        });
        // Others drop the same at once, for no reason. They keep to the vCPUs' pace: where those have few CPUs, nothing
        // would stay in a table long enough to be found there.
        for seed in 1..=2 {
            let (cache, guest) = (&cache, &guest);
            scope.spawn(move || {
                let mut random = Random(seed << 32);
                let mut next = 0;
                while !guest.stop.load(Ordering::Relaxed) {
                    let turns = guest.turns.load(Ordering::Relaxed);
                    if turns < next {
                        std::thread::yield_now();
                        continue;
                    }
                    next = turns + PACE;
                    let _: Moment = match random.below(4) {
                        0 => cache.drop_frame(random.below(FRAMES)),
                        n => cache.drop_spaces(SpaceId::all_of((n % 2) as u16)),
                    };
                    std::thread::yield_now();
                }
            });
        }
        change(&cache, &guest, 3_000);
        let taken_over = cache.tally().taken_over;
        guest.stop.store(true, Ordering::Relaxed);
        for vcpu in vcpus {
            vcpu.join().unwrap().unwrap();
        }
        assert!(taken_over > 100, "{taken_over} pages were taken over");
    });
}
