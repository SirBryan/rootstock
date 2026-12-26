//! Several vCPUs run, link and look up units in a small area while others change the bytes and the
//! mappings the units were made from. No CPU executes the code: each vCPU here is a thread that reads
//! a unit's stamp, follows its jump, and checks that what it is in is what it may be in.
extern crate std;

use core::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::vec;

use unit::{EntryPoint, Exit, JMP, Reloc};

use super::*;
use crate::area::load_16;
use crate::chunks::CHUNK;
use crate::queue::BLOCK;
use crate::tests::{At, area};

const VCPUS: usize = 4;
/// More than there are tables for, so that these go from one space to another.
const SPACES: u32 = 4;
const REGIONS: u32 = 2;
/// Who has mappings of their own: the spaces, then the regions.
const OWNERS: usize = (SPACES + REGIONS) as usize;
const TABLES: usize = 3;
const ENTRIES: u32 = 16;
const PAGES: u64 = 8;
/// From this one on they are a region's.
const SHARED: u64 = 4;
const FRAMES: u64 = 12;
const WORDS: u32 = 4;
/// Too little for every unit there can be, so memory is used again all the time.
const CODE: usize = 64 * 40;
/// Now this runs out first, now the code area. An eighth is left free, and the chunks take most of it.
const NOTES: usize = (4 * CHUNK + BLOCK + 20 * 700) * 8 / 7;

/// Where a vCPU is.
#[derive(Clone, Copy)]
struct Space {
    /// Two of them have one ASID, with other tables.
    own: u32,
    region: u32,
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

    /// Whose mapping a page has, and the space of its code.
    fn of(self, page: u64) -> (usize, SpaceId) {
        if page < SHARED {
            (self.own as usize, self.id())
        } else {
            let region = SpaceId::region(self.region as u8 + 1);
            ((SPACES + self.region) as usize, region)
        }
    }
}

/// A page's mapping: how often it changed, and the frame.
fn mapping(generation: u64, frame: u64) -> u64 {
    generation << 8 | frame
}

/// The guest: what is written now, and what a finished drop has made certain.
struct Guest {
    bytes: [AtomicU32; FRAMES as usize],
    bytes_settled: [AtomicU32; FRAMES as usize],
    maps: [[AtomicU64; PAGES as usize]; OWNERS],
    maps_settled: [[AtomicU64; PAGES as usize]; OWNERS],
    /// The frame of each generation of a mapping.
    frames: [[Mutex<Vec<u64>>; PAGES as usize]; OWNERS],
    stop: AtomicBool,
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

/// 8 bytes ARM address, 8 bytes frame and owner, 4 bytes of the frame's version, `nop`s, `jmp`.
const STAMP: u32 = 27;

fn translate(word: u32, target: i64, from: u64, version: u32) -> Unit {
    let mut code = vec![0; 8];
    code.extend(from.to_le_bytes());
    code.extend(version.to_le_bytes());
    code.extend([0x90; 7]);
    code.extend([JMP, 0, 0, 0, 0]);
    Unit {
        code,
        used: core::iter::once(word..word + 1).collect(),
        entries: vec![EntryPoint { word, host: 0 }],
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
    at: At,
    number: usize,
    space: Space,
    random: Random,
    linked: u64,
    looked_up: u64,
    kept: u64,
}

impl Vcpu<'_> {
    fn quiet(&self) {
        self.cache.quiet(self.number);
    }

    /// Finds or makes the code of `pc`. It is quiet when it has to wait for room.
    fn get(&mut self, pc: u64) -> Found {
        let (page, word) = (pc / PAGE, (pc % PAGE / 4) as u32);
        loop {
            let since = self.cache.now();
            let (owner, space) = self.space.of(page);
            let map = self.guest.maps[owner][page as usize].load(Ordering::SeqCst);
            let frame = map & 0xff;
            let version = self.guest.bytes[frame as usize].load(Ordering::SeqCst);
            let key = Key {
                frame,
                va_page: page * PAGE,
                ctx: Ctx(0),
                space,
            };
            if let Some(found) = self.cache.find(&key, word, since) {
                return found;
            }
            self.cache
                .compare(key.frame, since, &[version; WORDS as usize]);
            if let Some(found) = self.cache.find(&key, word, since) {
                self.kept += 1;
                return found;
            }
            if self.random.below(4) == 0 {
                std::thread::yield_now();
            }
            let next = self.random.below(PAGES) * PAGE + self.random.below(WORDS.into()) * 4;
            let target = next.wrapping_sub(key.va_page).cast_signed();
            let from = (owner as u64) << 8 | frame;
            let unit = translate(word, target, from, version);
            match self.cache.place(
                key,
                since,
                &[version; WORDS as usize],
                None,
                &unit,
                &self.at,
            ) {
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
        let page = (pc / PAGE) as usize;
        let (owner, _) = self.space.of(page as u64);
        let map_floor = self.guest.maps_settled[owner][page].load(Ordering::SeqCst);
        let versions = self
            .guest
            .bytes_settled
            .each_ref()
            .map(|v| v.load(Ordering::SeqCst));
        // SAFETY: a unit's stamp. If the cache is right nobody writes it while this vCPU is here.
        let (at, from, version) = unsafe { (host as *const (u64, u64, u32)).read_volatile() };
        assert_eq!(at, pc, "another unit's code");
        let frame = from & 0xff;
        assert_eq!(from >> 8, owner as u64, "another space's code");
        let frames = self.guest.frames[owner][page].lock().unwrap();
        let now = &frames[map_floor as usize..];
        assert!(now.contains(&frame), "an old mapping's code");
        assert!(version >= versions[frame as usize], "old bytes' code");
        // SAFETY: the jump's displacement, which the cache writes with atomic stores.
        let distance = unsafe { &*((host + u64::from(STAMP) + 1) as *const AtomicU32) };
        let distance = distance.load(Ordering::Acquire).cast_signed();
        (host + u64::from(STAMP) + 5).wrapping_add_signed(distance.into())
    }

    fn go(&mut self) {
        let mut enough = false;
        for turn in 0.. {
            if !enough && self.linked >= 100 && self.looked_up >= 100 && self.kept >= 10 {
                enough = true;
                self.guest.enough.fetch_add(1, Ordering::Relaxed);
            }
            if turn % 64 == 0 && self.guest.stop.load(Ordering::Relaxed) {
                break;
            }
            self.space = Space::random(&mut self.random);
            self.quiet();
            let Some(table) = self.cache.table(self.number, self.space.id(), Ctx(0)) else {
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
            let mut pc = self.random.below(PAGES) * PAGE + self.random.below(WORDS.into()) * 4;
            let entry = (table.at + (pc << 2 & table.mask)) as *mut Entry;
            // SAFETY: inside the table by its mask.
            let entry = unsafe { load_16(NonNull::new(entry).unwrap()) };
            // As translated code does, or as the runtime does for it.
            let known = if self.random.below(2) == 0 {
                (entry.pc == pc).then_some(entry.host)
            } else {
                self.cache.look_up(table, pc)
            };
            let mut host = match known {
                Some(host) => {
                    self.looked_up += 1;
                    host
                }
                None => {
                    let found = self.get(pc);
                    self.cache.enter(table, found);
                    found.host
                }
            };
            for _ in 0..self.random.below(12) {
                let next = self.run(host, pc);
                // SAFETY: a stub's bytes, written before the unit could be found, or a unit's.
                let stub = unsafe { (next as *const [u8; 5]).read_volatile() };
                let is_stub = next == host + u64::from(STAMP) + 5;
                if is_stub {
                    assert_eq!(stub[0], 0xb8);
                    let exit = ExitId(u32::from_le_bytes(stub[1..].try_into().unwrap()));
                    pc = self.cache.target(exit).unwrap();
                    let since = self.cache.now();
                    let page = pc & !(PAGE - 1);
                    let (owner, space) = self.space.of(page / PAGE);
                    let map = &self.guest.maps[owner][(page / PAGE) as usize];
                    let frame = map.load(Ordering::SeqCst) & 0xff;
                    let key = Key {
                        frame,
                        va_page: page,
                        ctx: Ctx(0),
                        space,
                    };
                    // Making it might be quiet, after which the exit has no meaning.
                    match self.cache.find(&key, (pc % PAGE / 4) as u32, since) {
                        Some(to) => {
                            self.linked += u64::from(self.cache.link(exit, to));
                            host = to.host;
                        }
                        None => host = self.get(pc).host,
                    }
                } else {
                    // The jump goes to a unit: take its word for the address, and hold it to that.
                    // SAFETY: a unit's stamp, as in `run`.
                    pc = unsafe { (next as *const u64).read_volatile() };
                    assert!(
                        pc / PAGE < PAGES && pc % PAGE < u64::from(WORDS) * 4,
                        "no unit"
                    );
                    host = next;
                }
            }
        }
        self.cache.away(self.number);
    }
}

/// Changes bytes and mappings the way the guest's kernel does: write, drop, wait for the `dsb`.
/// It goes on until every vCPU has run enough beside it.
fn change(cache: &Cache, guest: &Guest, changes: u32) {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let finish = |moment| {
        while !cache.passed(moment) {
            std::thread::yield_now();
        }
    };
    for done in 0.. {
        if done >= changes && guest.enough.load(Ordering::Relaxed) >= VCPUS {
            return;
        }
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
            let (space, page) = (Space::random(&mut random), random.below(PAGES));
            let (owner, code) = space.of(page);
            let map = &guest.maps[owner][page as usize];
            let generation = (map.load(Ordering::SeqCst) >> 8) + 1;
            let frame = random.below(FRAMES);
            let frames = &guest.frames[owner][page as usize];
            frames.lock().unwrap().push(frame);
            map.store(mapping(generation, frame), Ordering::SeqCst);
            let at = page * PAGE..=page * PAGE + 3;
            let asid = SpaceId::all_of(space.asid());
            finish(match random.below(8) {
                // What is a region's goes by its name alone.
                _ if page >= SHARED => cache.drop_mapping(Some(code..=code), at),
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
        tables: area(TABLES * ENTRIES as usize * size_of::<Entry>()),
    };
    let (user, kernel) = (level(), level());
    let link = user.code.run(0);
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
        stop: AtomicBool::new(false),
        enough: AtomicUsize::new(0),
    };
    std::thread::scope(|scope| {
        let vcpus: [_; VCPUS] = core::array::from_fn(|number| {
            let (cache, guest) = (&cache, &guest);
            scope.spawn(move || {
                let random = Random(number as u64 + 1);
                let (linked, looked_up) = (0, 0);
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
                    looked_up,
                    kept: 0,
                };
                // A failed vCPU must not leave the others waiting for its `quiet`.
                let went = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| vcpu.go()));
                cache.away(number);
                if went.is_err() {
                    guest.enough.store(VCPUS, Ordering::Relaxed);
                }
                went
            })
        });
        // Others drop the same at once, for no reason.
        for seed in 1..=2 {
            let (cache, guest) = (&cache, &guest);
            scope.spawn(move || {
                let mut random = Random(seed << 32);
                while !guest.stop.load(Ordering::Relaxed) {
                    let _: Moment = match random.below(4) {
                        0 => cache.drop_frame(random.below(FRAMES)),
                        n => cache.drop_spaces(SpaceId::all_of((n % 2) as u16)),
                    };
                    std::thread::yield_now();
                }
            });
        }
        change(&cache, &guest, 3_000);
        guest.stop.store(true, Ordering::Relaxed);
        for vcpu in vcpus {
            vcpu.join().unwrap().unwrap();
        }
    });
}
