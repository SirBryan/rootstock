//! What a start finds in the translation file that another one left which was ended without a word: `cargo bench -p cache
//! --bench again --profile dist`, some ten seconds.
//!
//! The units come as in a start of macOS to its desktop: 280,000 in three minutes, for 1,300 pages of the kernel, which get some
//! all the time, and for 13,200 of programs, which get most of theirs at once. A vCPU has nothing to do every
//! 10 ms. The start is ended at some point, and the next one asks for all that it had by then. What macOS itself does
//! otherwise in a second start is not in here.
//! What a unit has in it is of no interest here, but for its size.

use std::ops::Range;
use std::sync::Mutex;

use cache::Image;
use cache::store::{File, Identity, Kept, PageDigest, Room, Sink};
use unit::{Ctx, EntryPoint, FlagsAt, MapId, Row, Unit};

/// Milliseconds.
const IDLE_EACH: u64 = 10;
/// After which a page that gets nothing more is written, as the monitor has it.
const AGE: u64 = 2_000;
/// Pages, the units of each, and how many of 100 come when others of the page have come long since.
const KERNEL: (usize, usize, u64) = (1_300, 27, 60);
const PROGRAMS: (usize, usize, u64) = (13_200, 18, 20);
/// Of ARM code and of x86 code in a unit.
const WORDS: u32 = 34;
const CODE: usize = 420;
/// The part of the machine's memory that the monitor gives to what is kept.
const ROOM: Room = Room::of(256 << 20);
const IDENTITY: Identity = Identity {
    translator: 1,
    plan: 1,
    host_features: 0,
    guest_features: 0,
};
static PAGE: [u32; 4096] = [0; 4096];

/// A file in memory, which a run reads as it was at its start.
#[derive(Default)]
struct Disk {
    start: Vec<u8>,
    added: Mutex<Vec<u8>>,
}

impl File for Disk {
    fn size(&self) -> usize {
        self.start.len()
    }
    fn read(&self, at: usize, to: &mut [u8]) -> bool {
        let from = self.start.get(at..at + to.len());
        from.is_some_and(|from| {
            to.copy_from_slice(from);
            true
        })
    }
}

impl Sink for Disk {
    fn ready(&self) -> bool {
        true
    }
    fn append(&self, batch: Vec<u8>) {
        if let Ok(mut added) = self.added.lock() {
            added.extend(batch);
        }
    }
}

/// The same numbers each time.
struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) % end
    }
}

struct Comes {
    at: u64,
    page: usize,
    word: u32,
}

/// How many thousands of units there are every ten seconds, as a start of macOS counted them.
const THERE: [u64; 19] = [
    0, 21, 28, 35, 57, 88, 109, 126, 150, 174, 203, 224, 239, 244, 255, 262, 270, 276, 278,
];

/// The time at which there are so many millionths of all units.
fn time(part: u64) -> u64 {
    let there = part * THERE[THERE.len() - 1];
    let step = THERE[1..]
        .iter()
        .take_while(|&&next| next * 1_000_000 < there)
        .count();
    let [from, to] = [0, 1].map(|n| THERE[step + n] * 1_000_000);
    (step as u64 * 10_000) + (there - from) * 10_000 / (to - from).max(1)
}

/// All units in the order that they come.
fn all() -> Vec<Comes> {
    const ALL: u64 = 1_000_000;
    let mut random = Random(88_172_645_463_325_252);
    let mut all = Vec::new();
    let kinds = [KERNEL, PROGRAMS];
    let kinds = kinds.iter().flat_map(|kind| (0..kind.0).map(move |_| kind));
    for (page, &(_, units, late)) in kinds.enumerate() {
        let first = random.below(ALL);
        for n in 0..units {
            let at = if random.below(100) < late {
                time(first + random.below(ALL - first))
            } else {
                time(first) + random.below(1_000)
            };
            let word = n as u32 * 128;
            all.push(Comes { at, page, word });
        }
    }
    all.sort_by_key(|unit| unit.at);
    all
}

fn page_of(page: usize) -> (PageDigest, Ctx) {
    let ctx = if page < KERNEL.0 { Ctx::EL1 } else { Ctx(0) };
    let digest = (page as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (PageDigest(digest), ctx)
}

fn unit(word: u32) -> Option<Image> {
    let row = |n: u32| Row {
        host: n * 12,
        word: word + n,
        len: 1,
        flags: FlagsAt::Saved,
        map: MapId::PLAN,
        commit: 1,
        enter: true,
    };
    let unit = Unit {
        code: vec![0x90; CODE],
        used: core::iter::once(word..word + WORDS).collect(),
        entries: vec![EntryPoint { word, host: 0 }],
        side: (0..WORDS).map(row).collect(),
        ..Unit::default()
    };
    Image::new(&unit, &PAGE).ok()
}

/// Runs what comes in a time, and says how many of its units had to be made, the kernel's and others.
fn run(disk: &Disk, all: &[Comes], span: Range<u64>) -> [usize; 2] {
    let kept = Kept::open(disk, IDENTITY, ROOM);
    let mut made = [0; 2];
    let mut idle = span.start;
    let mut rest = |until: u64| {
        while idle <= until {
            while kept.rest(idle, AGE) {}
            idle += IDLE_EACH;
        }
    };
    for its in all.iter().filter(|its| span.contains(&its.at)) {
        rest(its.at);
        let (page, ctx) = page_of(its.page);
        if kept.unit(page, ctx, its.word, &PAGE).is_none()
            && let Some(unit) = unit(its.word)
        {
            made[usize::from(ctx != Ctx::EL1)] += 1;
            kept.add(page, ctx, its.word, &unit);
        }
    }
    rest(span.end);
    made
}

fn main() {
    let all = all();
    for end in [30_000, 90_000, 180_000, 240_000] {
        let disk = Disk::default();
        let first: usize = run(&disk, &all, 0..end).iter().sum();
        let Ok(bytes) = disk.added.into_inner() else {
            return;
        };
        let size = bytes.len() as f64 / 1e6;
        let next = Disk {
            start: bytes,
            ..Disk::default()
        };
        let [kernel, programs] = run(&next, &all, 0..end);
        println!(
            "ended after {:3} s, with {first:6} units and {size:5.1} MB written: the next start makes {kernel:5} of the kernel's and {programs:5} others",
            end / 1000,
        );
    }
}
