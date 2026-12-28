//! What units cost all others in a full cache, above all those that need more room in one piece than there is.
use super::*;

/// For the code of EL0: a hundred times less than a machine's.
const AREA: usize = 16 << 20;
/// For each page, at words that lie as far from each other.
const UNITS: u64 = 17;
const APART: u32 = 24;
const CPUS: usize = 8;

struct Random(u64);

impl Random {
    fn below(&mut self, most: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % most
    }

    fn word(&mut self) -> u32 {
        self.below(UNITS) as u32 * APART
    }

    /// The bytes of a unit, as most are.
    fn len(&mut self) -> usize {
        200 << self.below(4) | self.below(200) as usize
    }
}

/// A page of code, with others between it and the next.
const fn page(n: u64) -> Key {
    key(n + 1, (n + 1) << 19)
}

/// Each page is one program's.
fn own(pages: &mut [Asked]) {
    for page in pages {
        page.found = Some(Mapping::PAGE);
    }
}

/// A call for a unit, and what was done for it.
struct Call {
    /// The bytes that it needed.
    len: u64,
    /// How often there was no room.
    tries: u32,
    /// The longest call of the cache.
    longest: Duration,
}

struct Full {
    b: Bench,
    pages: AtomicU64,
}

impl Full {
    /// Full for so long that as many units have gone as there is room for. A vCPU without work makes room ahead, as there mostly is one.
    fn new() -> Full {
        let [user, kernel] = [(); 2].map(|()| Level {
            code: area(AREA),
            tables: area(4096),
        });
        let at = At(user.code.run(0));
        let marks = (0..CPUS).map(|_| marks()).collect();
        let cache = Cache::new(user, kernel, CPUS, 16).marking(marks);
        let full = Full {
            b: Bench { cache, at },
            pages: AtomicU64::new(1),
        };
        let mut random = full.come(0);
        while full.gone() < 20_000 {
            full.call(0, &mut random);
            while full.b.cache.make_room_ahead() {
                full.b.cache.quiet(0);
            }
        }
        // As when the last programs have ended.
        let all = SpaceId(0)..=SpaceId(u32::from(u16::MAX));
        full.b.cache.forget(None, all, EVERYWHERE);
        full.b.cache.quiet(0);
        full
    }

    fn come(&self, cpu: usize) -> Random {
        self.b.cache.quiet(cpu);
        self.b.cache.go_to(cpu, SpaceId(5));
        Random(0x9e37_79b9_7f4a_7c15 ^ (cpu as u64) << 40)
    }

    /// The units that have gone for the code of others. A whole tally goes through all there is.
    fn gone(&self) -> u64 {
        self.b.cache.inner.lock().gone[Why::Code as usize]
    }

    /// One of the pages that are there or were, as each word of a page is wanted at another time, or a new one.
    fn page(&self, random: &mut Random) -> Key {
        let pages = &self.pages;
        page(match random.below(UNITS) {
            0 => pages.fetch_add(1, Ordering::Relaxed),
            _ => random.below(pages.load(Ordering::Relaxed)),
        })
    }

    /// A vCPU comes to some word, and there may be a unit already.
    fn call(&self, cpu: usize, random: &mut Random) -> Option<Call> {
        let cache = &self.b.cache;
        let (key, word) = (self.page(random), random.word());
        let found = cache.find(cpu, &key, word, cache.now(), own);
        found.is_none().then(|| {
            let to = page(random.below(self.pages.load(Ordering::Relaxed))).pc(random.word());
            let unit = piece(word, to.wrapping_sub(key.va_page).cast_signed());
            let call = self.place(cpu, key, unit, random.len());
            cache.link_page(&key);
            call
        })
    }

    /// The first unit of a new page, which is long.
    fn large(&self, cpu: usize, len: usize) -> Call {
        let new = self.pages.fetch_add(1, Ordering::Relaxed);
        self.place(cpu, page(new), piece(0, 0), len)
    }

    fn place(&self, cpu: usize, key: Key, mut unit: Unit, len: usize) -> Call {
        let cache = &self.b.cache;
        unit.code.resize(len, 0x90);
        let image = image(&unit);
        let mut call = Call {
            len: len as u64,
            tries: 0,
            longest: Duration::ZERO,
        };
        loop {
            let since = Instant::now();
            let placed = cache.place(key, cache.now(), None, &image, &self.b.at);
            call.longest = call.longest.max(since.elapsed());
            let missing = match placed {
                Ok(_) => return call,
                Err(PlaceError::Full(missing)) => missing,
                Err(error) => panic!("{error:?}"),
            };
            let since = Instant::now();
            let moment = cache.make_room(key.ctx, missing, call.tries);
            call.longest = call.longest.max(since.elapsed());
            call.tries += 1;
            while !cache.passed(moment) {
                cache.quiet(cpu);
                std::thread::yield_now();
            }
        }
    }
}

/// `../watch-cases` reads this.
fn say(what: &str, (longest, place): (Duration, Option<&core::panic::Location<'_>>)) {
    let place = place.map_or_else(Default::default, |place| std::format!("{place}"));
    std::println!("longest {what}: {longest:?}, from {place}");
}

#[test]
fn a_large_unit_throws_out_little_more_than_it_needs() {
    let full = Full::new();
    let cache = &full.b.cache;
    cache.inner.watch.start();
    for len in [16, 64, 256].map(|kib: usize| kib << 10) {
        let (before, mut asked, mut tries) = (cache.tally(), 0, 0);
        for _ in 0..20 {
            let call = full.large(0, len);
            tries = tries.max(call.tries);
            asked += call.len;
            while cache.make_room_ahead() {
                cache.quiet(0);
            }
        }
        let now = cache.tally();
        let went = before.code[0] + asked - now.code[0];
        let units = now.gone_for_code - before.gone_for_code;
        std::println!(
            "20 units of {len} bytes: {units} went of {}, {went} bytes, in {tries} tries at most",
            before.units
        );
        // What goes ahead of need is among it.
        assert!(went < 2 * asked, "{went} bytes went for {asked}");
        assert!(tries <= 2, "{tries} tries for {len} bytes");
    }
    let (held, _) = cache.inner.watch.stop();
    say("hold of the lock for one vCPU", held);
}

#[test]
fn eight_vcpus_throw_out_no_more_than_they_place() {
    let full = Full::new();
    let (cache, before) = (&full.b.cache, full.b.cache.tally());
    cache.inner.watch.start();
    let calls: Vec<Call> = std::thread::scope(|scope| {
        let vcpu = |cpu| {
            let full = &full;
            scope.spawn(move || {
                let mut random = full.come(cpu);
                let mut calls = Vec::new();
                for turn in 1..=2000 {
                    full.b.cache.quiet(cpu);
                    calls.extend(match turn % 100 {
                        0 => Some(full.large(cpu, 32 << 10 << random.below(3))),
                        _ => full.call(cpu, &mut random),
                    });
                }
                full.b.cache.away(cpu);
                calls
            })
        };
        let vcpus: Vec<_> = (0..CPUS).map(vcpu).collect();
        let calls = vcpus.into_iter().map(|vcpu| vcpu.join().unwrap());
        calls.flatten().collect()
    });
    let (held, waited) = cache.inner.watch.stop();
    let now = cache.tally();
    let asked: u64 = calls.iter().map(|call| call.len).sum();
    let went = before.code[0] + asked - now.code[0];
    let [for_len, largest] = now.largest_go;
    let tries = calls.iter().map(|call| call.tries).max().unwrap();
    let longest = calls.iter().map(|call| call.longest).max().unwrap();
    std::println!(
        "bytes gone for each placed: {:.2}",
        went as f64 / asked as f64
    );
    std::println!("bytes gone for one call: {largest}, of {for_len} bytes");
    std::println!("tries for one unit: {tries}, longest call of the cache: {longest:?}");
    say("hold of the lock for eight", held);
    say("wait for the lock", waited);
    assert!(went < 2 * asked, "{went} bytes went for {asked}");
    assert!(tries <= STRETCHES, "{tries} tries for one unit");
    // A 64th of all goes if there is less than that.
    let most = 2 * (AREA as u64 >> BITE).max(for_len);
    assert!(
        largest <= most,
        "{largest} bytes went at once for {for_len}"
    );
}

#[test]
fn what_others_free_meanwhile_is_not_thrown_out_once_more() {
    let full = Full::new();
    let (cache, done) = (&full.b.cache, AtomicBool::new(false));
    let before = full.gone();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                cache.quiet(0);
                cache.free();
            }
        });
        cache.make_room(EL0, 0, 0);
        done.store(true, Ordering::Relaxed);
    });
    let (went, all) = (full.gone() - before, cache.tally().units);
    assert!(went > 0 && went < all / 32, "{went} units of {all} went");
}
