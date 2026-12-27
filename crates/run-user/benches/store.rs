//! What a unit costs when it is translated, and when it comes from the translation file:
//! `cargo timed -p run-user --bench store`, on one thread.
//!
//! 200 pages of 16 KiB with 50 functions of 40 instructions each: arithmetic, loads and stores,
//! comparisons with branches, calls. Each step is timed for a page at a time. Printed is the time for
//! one unit, on the median page.

#[cfg(target_arch = "x86_64")]
fn main() {
    assert!(
        !cache::is_for_tests(),
        "this times the tests' own work: `cargo timed` in place of `cargo bench --profile dist`"
    );
    if let Err(error) = bench::run() {
        eprintln!("store bench: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}

#[cfg(target_arch = "x86_64")]
mod bench {
    use std::error::Error;
    use std::os::unix::fs::MetadataExt;
    use std::time::Instant;

    use by_hand::Translator;
    use cache::store::{Kept, PageDigest, Room};
    use cache::{Cache, Image, Key};
    use run_user::{Code, StoreFile, identity};
    use runtime::{Hints, NoPeek, Translate};
    use state::{Features, Plan};
    use unit::{Ctx, Unit};

    const PAGES: usize = 200;
    const UNITS: usize = 50;
    /// Instructions of a function, and the words between two.
    const LEN: usize = 40;
    const APART: usize = 80;

    fn random(state: &mut u64) -> u32 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        (*state >> 20) as u32
    }

    /// A page of functions.
    fn page(state: &mut u64) -> Vec<u32> {
        let mut words = vec![0; 4096];
        for function in words.chunks_mut(APART).take(UNITS) {
            for (at, word) in function.iter_mut().enumerate().take(LEN - 1) {
                let r = random(state);
                let (d, n, m) = (r >> 8 & 15, r >> 12 & 15, r >> 16 & 15);
                let small = r >> 20 & 0x1ff;
                *word = match r % 16 {
                    // add, sub, orr, eor of registers
                    0..=1 => 0x8b00_0000 | m << 16 | n << 5 | d,
                    2 => 0xcb00_0000 | m << 16 | n << 5 | d,
                    3 => 0xaa00_0000 | m << 16 | n << 5 | d,
                    4 => 0x4a00_0000 | m << 16 | n << 5 | d,
                    // add of an immediate, movz
                    5..=6 => 0x9100_0000 | small << 10 | n << 5 | d,
                    7 => 0xd280_0000 | small << 5 | d,
                    // ldr, ldr w, str, ldp, stp
                    8..=9 => 0xf940_0000 | small << 10 | n << 5 | d,
                    10 => 0xb940_0000 | small << 10 | n << 5 | d,
                    11 => 0xf900_0000 | small << 10 | n << 5 | d,
                    12 => 0xa940_0000 | m << 10 | n << 5 | d,
                    13 => 0xa900_0000 | m << 10 | n << 5 | d,
                    // cmp and b.ne to the last instruction
                    14 if at + 2 < LEN => 0xeb00_001f | m << 16 | n << 5,
                    // bl
                    _ => 0x9400_0000 | small << 4,
                };
                if *word & 0xffe0_fc1f == 0xeb00_001f && at + 2 < LEN {
                    // The next word would be overwritten, so the branch takes this place's successor.
                    *word = 0xb400_0000 | ((LEN - 1 - at) as u32) << 5 | n;
                }
            }
            function[LEN - 1] = 0xd65f_03c0;
        }
        words
    }

    /// The median, for one unit.
    fn print(name: &str, mut times: Vec<f64>) {
        times.sort_by(f64::total_cmp);
        println!(
            "{name:<52}{:>8.0} ns",
            times[times.len() / 2] / UNITS as f64
        );
    }

    fn timed<T>(times: &mut Vec<f64>, run: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = run();
        times.push(start.elapsed().as_nanos() as f64);
        result
    }

    pub(super) fn run() -> Result<(), Box<dyn Error>> {
        let mut state = 0x9e37_79b9_7f4a_7c15;
        let pages: Vec<Vec<u32>> = (0..PAGES).map(|_| page(&mut state)).collect();
        let plan = Plan::new(Features::default());
        let mut translator = Translator::new(plan.clone());
        let (code, [user, kernel]) = Code::new(64 << 20, 1 << 20)?;
        let cache = Cache::new(user, kernel, 1, 4096);
        let place = |page: usize, unit: &Image| {
            let at = page as u64 * cache::PAGE;
            let ctx = Ctx(0);
            let key = Key {
                frame: at,
                va_page: at,
                ctx,
            };
            cache.place(key, cache.now(), None, unit, &code)
        };

        let path = std::env::temp_dir().join(format!("rootstock-bench-{}", std::process::id()));
        let file = StoreFile::open(&path)?;
        let by = identity(&plan, [0; 2])?;
        // Next to nothing stays at hand, so what this run has made it reads again.
        let room = Room {
            at_hand: 1 << 20,
            ..Room::of(8 << 30)
        };
        let kept = Kept::open(&file, by, room);
        let [mut translate, mut packing, mut placing, mut adding] = [(); 4].map(|()| Vec::new());
        for (number, words) in pages.iter().enumerate() {
            let units: Vec<Unit> = timed(&mut translate, || {
                let one = |at: usize| {
                    let mut unit = Unit::default();
                    translator.translate(
                        words,
                        (at * APART) as u32,
                        Ctx(0),
                        &Hints::NONE,
                        &mut NoPeek,
                        &mut unit,
                    );
                    unit
                };
                (0..UNITS).map(one).collect()
            });
            let made: Result<Vec<Image>, _> = timed(&mut packing, || {
                let made = units.iter().map(|unit| Image::new(unit, words));
                made.collect()
            });
            let units = made.map_err(|error| format!("{error:?}"))?;
            timed(&mut placing, || {
                units
                    .iter()
                    .try_for_each(|unit| place(number, unit).map(drop))
            })
            .map_err(|error| format!("{error:?}"))?;
            let digest = PageDigest::of(words);
            timed(&mut adding, || {
                for (at, unit) in units.iter().enumerate() {
                    kept.add(digest, Ctx(0), (at * APART) as u32, unit);
                }
            });
        }
        while !kept.save() {}
        let find = |kept: &Kept<'_>, digest, words: &[u32]| {
            let word = |at: usize| (at * APART) as u32;
            let units = (0..UNITS).map(|at| kept.unit(digest, Ctx(0), word(at), words));
            units.flatten().count()
        };
        let mut back = Vec::new();
        for words in &pages {
            let digest = PageDigest::of(words);
            let found = timed(&mut back, || find(&kept, digest, words));
            assert_eq!(found, UNITS);
        }
        drop(kept);
        drop(file);
        print("translate", translate);
        print("pack", packing);
        print("place", placing);
        print("add to the file", adding);
        print("read back in the same run", back);

        let file = StoreFile::open(&path)?;
        let mut opening = Vec::new();
        let kept = timed(&mut opening, || Kept::open(&file, by, Room::of(8 << 30)));
        let [mut digests, mut reading] = [(); 2].map(|()| Vec::new());
        let mut found = 0;
        for words in &pages {
            let digest = timed(&mut digests, || PageDigest::of(words));
            found += timed(&mut reading, || find(&kept, digest, words));
        }
        // As a start does it when a page's code first runs. The file has made one unit of the page's.
        let (_, [user, kernel]) = Code::new(64 << 20, 1 << 20)?;
        let cache = Cache::new(user, kernel, 1, 4096);
        let mut at_once = Vec::new();
        for (page, words) in pages.iter().enumerate() {
            let at = page as u64 * cache::PAGE;
            let ctx = Ctx(0);
            let key = Key {
                frame: at,
                va_page: at,
                ctx,
            };
            timed(&mut at_once, || {
                let digest = PageDigest::of(words);
                let first = kept.unit(digest, Ctx(0), 0, words)?;
                cache
                    .place(key, cache.now(), Some(digest), &first, &code)
                    .ok()?;
                Some(())
            })
            .ok_or("a page's units are not placed")?;
        }
        // A sparse file, in blocks of 512 bytes.
        let size = std::fs::metadata(&path)?.blocks() as usize * 512;
        std::fs::remove_file(&path)?;
        print("the page's digest", digests);
        print("read, check and compare", reading);
        print("a page at once, with its digest", at_once);
        println!(
            "\n{found} of {} units found; {} bytes each; opened in {:.0} us",
            PAGES * UNITS,
            size / found.max(1),
            opening[0] / 1000.0
        );
        Ok(())
    }
}
