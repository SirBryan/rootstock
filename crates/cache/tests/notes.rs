//! What the cache takes from the allocator, by an allocator that counts it as the monitor's gives it.
use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use cache::{Addresses, Area, Cache, Image, Key, Level, PlaceError};
use unit::{Ctx, EntryPoint, Exit, FlagsAt, JMP, MapId, Row, SpaceId, Stub, Unit};

struct Counting;
static BYTES: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);
/// The largest block.
static LARGEST: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The monitor has eight sizes of blocks between one power of two and the next, and above 8192 bytes powers of two.
fn block(layout: Layout) -> usize {
    match layout.size() {
        bytes @ ..=128 => bytes.max(1).next_multiple_of(16),
        bytes @ ..=8192 => bytes.next_multiple_of(1 << ((bytes - 1).ilog2() - 3)),
        bytes => bytes.next_power_of_two(),
    }
}

// SAFETY: the system's allocator does it all.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let bytes = BYTES.fetch_add(block(layout), Relaxed) + block(layout);
        MOST.fetch_max(bytes, Relaxed);
        LARGEST.fetch_max(block(layout), Relaxed);
        // SAFETY: the caller's word.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        BYTES.fetch_sub(block(layout), Relaxed);
        // SAFETY: the caller's word.
        unsafe { System.dealloc(at, layout) }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// One test at a time counts.
    static ALONE: Mutex<()> = Mutex::new(());

    struct At(u64);

    impl Addresses for At {
        fn stub(&self, _: Stub, _: Ctx) -> Option<u64> {
            Some(self.0)
        }
        fn known(&self, _: u32, _: Ctx) -> Option<u64> {
            None
        }
    }

    const MIB: usize = 1 << 20;
    /// How many are placed, each time.
    const UNITS: u64 = 12_000;
    /// Of a unit.
    const WORDS: u32 = 12;

    /// The programs' and the kernel's, and where the programs' code runs. Out of one block: code of one reaches a stub in
    /// the other by a jump of 2 GiB at most, and two blocks may lie further apart.
    fn levels() -> ([Level; 2], u64) {
        #[repr(C, align(4096))]
        #[derive(Clone)]
        struct Page([u8; 4096]);
        const LEVEL: usize = 33 * MIB;
        let memory = Vec::leak(vec![Page([0; 4096]); 2 * LEVEL / 4096]);
        let write = NonNull::from(&mut *memory).cast::<u8>();
        let area = |at: usize, len: usize| {
            // SAFETY: inside of the block.
            let write = unsafe { write.add(at) };
            // SAFETY: leaked, so it lives for ever, and nothing else has this part.
            unsafe { Area::new(write, write.as_ptr() as u64, len) }.unwrap()
        };
        let level = |at| Level {
            code: area(at, 32 * MIB),
            tables: area(at + 32 * MIB, MIB),
        };
        ([level(0), level(LEVEL)], write.as_ptr() as u64)
    }

    fn unit(word: u32) -> Image {
        let row = |n: u32| Row {
            host: n * 10,
            word: word + n,
            len: 1,
            flags: FlagsAt::Saved,
            map: MapId::PLAN,
            commit: 0,
        };
        let mut code = vec![0x90; 136];
        let exits = [123, 131];
        exits.into_iter().for_each(|at| code[at as usize] = JMP);
        let unit = Unit {
            used: std::iter::once(word..word + WORDS).collect(),
            entries: vec![EntryPoint { word, host: 0 }],
            side: (0..WORDS).map(row).collect(),
            exits: exits
                .map(|host| Exit {
                    host,
                    target: 0,
                    in_rax: false,
                })
                .into(),
            code,
            ..Unit::default()
        };
        Image::new(&unit, &[7; 4096]).unwrap()
    }

    /// The code area has room for all, and pages go to sleep and wake meanwhile.
    #[test]
    fn it_takes_no_more_than_it_was_told() {
        let _alone = ALONE.lock();
        for (most, units_in_page) in [(2 * MIB, 1_u32), (3 * MIB, 5), (3 * MIB, 40)] {
            let ([user, kernel], at) = levels();
            let at = At(at);
            let before = BYTES.load(Relaxed);
            let cache = Cache::new(user, kernel, 1, [1024; 2]).taking(most);
            let mut rooms = 0;
            for n in 0..UNITS {
                let page = n / u64::from(units_in_page);
                let word = (n % u64::from(units_in_page)) as u32 * WORDS;
                let key = Key {
                    frame: page << 14,
                    va_page: page << 14,
                    ctx: if page % 4 == 0 { Ctx::EL1 } else { Ctx(0) },
                    space: SpaceId(1 + page as u32 % 7),
                };
                cache.quiet(0);
                if n % 64 == 0 {
                    cache.drop_spaces(key.space..=key.space);
                }
                loop {
                    match cache.place(key, cache.now(), None, &unit(word), &at) {
                        Ok(_) => break,
                        Err(PlaceError::Full) => {
                            rooms += 1;
                            cache.make_room(key.ctx);
                            cache.quiet(0);
                        }
                        Err(error) => panic!("{error:?}"),
                    }
                }
            }
            let took = MOST.swap(before, Relaxed) - before;
            println!("{units_in_page} units in a page: {took} of {most} bytes, {rooms} times room");
            assert!(rooms > 1, "{units_in_page}: the bound was not reached");
            assert!(took <= most, "{units_in_page}: {took} bytes of {most}");
            assert!(took > most / 2, "{units_in_page}: it could have kept more");
            drop(cache);
            MOST.store(BYTES.load(Relaxed), Relaxed);
        }
    }

    /// Not when all units are dropped at once either: a heap that is nearly full has no large blocks.
    #[test]
    fn it_never_asks_for_more_than_a_chunk() {
        const UNITS: u64 = 40_000;
        let _alone = ALONE.lock();
        for units_in_page in [300, 1] {
            let ([user, kernel], at) = levels();
            let at = At(at);
            let cache = Cache::new(user, kernel, 1, [1024; 2]).taking(64 * MIB);
            LARGEST.store(0, Relaxed);
            for _ in 0..2 {
                for n in 0..UNITS {
                    let page = n / units_in_page;
                    let key = Key {
                        frame: page << 14,
                        va_page: page << 14,
                        ctx: if page % 2 == 0 { Ctx::EL1 } else { Ctx(0) },
                        space: SpaceId(1),
                    };
                    let unit = unit((n % units_in_page) as u32 * WORDS);
                    cache.place(key, cache.now(), None, &unit, &at).unwrap();
                }
                cache.drop_changed(|_, _, _| false);
                cache.quiet(0);
                // Each drop frees one page of those dropped before.
                while cache.tally().units > 0 {
                    cache.drop_frame(UNITS << 14);
                }
            }
            let largest = LARGEST.load(Relaxed);
            assert!(
                largest <= 1 << 16,
                "{units_in_page} units in a page: a block of {largest} bytes"
            );
        }
    }
}
