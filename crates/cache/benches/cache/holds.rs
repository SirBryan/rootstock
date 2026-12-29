//! How long the cache's lock is held at most as room gets scarce (`-- holds`): one vCPU places page after page of a unit each, so that a call is
//! one hold, or a few.
//!
//! Once an eighth of the room is left, pages that have been awake for longest fall asleep, a few for each new one, and with each the links go that
//! lead to it: there are thousands to a function that all programs call. And what is remembered of pages that made room is of so many
//! frames at most.

use super::{
    At, Bench, CODE, COPY, EXIT_STUB, LIBRARIES, WORDS, areas, at_last, exit, fail, marks, template,
};
use cache::{Cache, Found, Image, Key, Level, Mapping, PAGE, PlaceError};
use std::time::{Duration, Instant};
use unit::Ctx;

/// More than a frame's place among those remembered: those of 16 bytes for each 48 of a 16th of the notes.
const REMEMBERED: u64 = 1 << 16;

/// Far more pages than have room.
const MANY: usize = 1 << 19;

fn key(page: usize) -> Key {
    Key {
        frame: 0x8_0000_0000 + page as u64 * PAGE,
        va_page: LIBRARIES + page as u64 * PAGE,
        ctx: Ctx(0),
    }
}

fn cache(notes: usize) -> Bench {
    let (link, [user, kernel, user_tables, kernel_tables]) = areas([256, 2, 16, 1]);
    let level = |code, tables| Level { code, tables };
    let user = level(user, user_tables);
    Bench {
        cache: Cache::new(user, level(kernel, kernel_tables), 1, 4096)
            .taking(notes)
            .marking(marks(1)),
        at: At(link),
    }
}

/// How long each call to place took, and each to make room.
#[derive(Default)]
struct Times {
    places: Vec<Duration>,
    room: Vec<Duration>,
}

impl Times {
    fn print(mut self, name: &str) {
        print!("{name:<44}");
        for times in [&mut self.places, &mut self.room] {
            times.sort();
            let us = |time: Option<&Duration>| time.map_or(0.0, |time| time.as_secs_f64() * 1e6);
            let (most, ten) = (times.last(), times.len().checked_sub(10));
            print!(
                " {:>8} times, {:>7.2} ms in all, {:>5.1} us in the middle, {:>6.0} and {:>6.0} at most;",
                times.len(),
                times.iter().sum::<Duration>().as_secs_f64() * 1e3,
                us(times.get(times.len() / 2)),
                us(ten.and_then(|ten| times.get(ten))),
                us(most)
            );
        }
        println!();
    }
}

impl Bench {
    /// Places a unit at word `40 * n` of a page and finds it.
    fn comes(&self, page: usize, n: usize, times: &mut Times) -> Found {
        let mut template = template();
        let word = (n * WORDS) as u32;
        template.used[0] = word..word + WORDS as u32;
        template.entries[0].word = word;
        for row in &mut template.side {
            row.word += word;
        }
        // To the first unit of page 0.
        for exit in &mut template.exits {
            exit.target = -(page as u64 * PAGE).cast_signed();
        }
        let Ok(image) = Image::new(&template, &COPY) else {
            fail("the template is no unit");
        };
        let key = key(page);
        let mut tries = 0;
        loop {
            let start = Instant::now();
            let placed = self
                .cache
                .place(key, self.cache.now(), None, &image, &self.at);
            times.places.push(start.elapsed());
            match placed {
                Ok(_) => break,
                Err(PlaceError::Overtaken | PlaceError::Later) => {}
                Err(PlaceError::Full(len)) => {
                    let start = Instant::now();
                    self.cache.make_room(&key, len, tries, &mut || true);
                    times.room.push(start.elapsed());
                    tries += 1;
                }
                Err(error) => fail(&format!("page {page}: {error:?}")),
            }
            self.cache.quiet(0);
        }
        self.cache.quiet(0);
        let walk = |pages: &mut [cache::Asked]| {
            for page in pages {
                page.found = Some(Mapping::PAGE);
            }
        };
        match self.cache.find(0, &key, word, self.cache.now(), walk) {
            Some(found) => found,
            None => fail("a unit is not found"),
        }
    }
}

pub(crate) fn holds() {
    const _: () = assert!(CODE + 2 * EXIT_STUB < 4096);
    for links in [0, 1_000, 10_752] {
        let b = cache(16 << 20);
        let mut times = Times::default();
        let target = b.comes(0, 0, &mut times);
        for n in 0..links {
            let from = b.comes(1 + n / 50, n % 50, &mut times);
            if !at_last(|| b.cache.link(exit(from, 1), target)) {
                fail("a link is refused");
            }
        }
        // Until the first pages, which all led to it, have gone as well.
        let mut times = Times::default();
        let mut page = 1_000;
        while b.cache.tally().gone_for_notes < 2_000 {
            b.comes(page, 0, &mut times);
            page += 1;
            if page == MANY {
                fail("nothing had to make room");
            }
        }
        times.print(&format!("{links} links to a page that falls asleep"));
    }
    let b = cache(64 << 20);
    let mut page = 0;
    let mut until = |gone: u64| {
        let mut times = Times::default();
        while b.cache.tally().gone_for_notes < gone {
            b.comes(page, 0, &mut times);
            page += 1;
            if page == MANY {
                fail("nothing had to make room");
            }
        }
        times
    };
    until(REMEMBERED - 2_000).print("up to 63,536 pages gone");
    until(REMEMBERED + 2_000).print("from there to 67,536");
}
