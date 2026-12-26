//! What the cache takes from the allocator, by an allocator that counts it as the monitor's gives it.
use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use cache::{Addresses, Area, Cache, Key, Level, PlaceError};
use unit::{Ctx, EntryPoint, Exit, FlagsAt, JMP, MapId, Row, SpaceId, Stub, Unit};

struct Counting;
static BYTES: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A block is a power of two, of 16 bytes at least.
fn block(layout: Layout) -> usize {
    layout
        .size()
        .max(layout.align())
        .max(16)
        .next_power_of_two()
}

// SAFETY: the system's allocator does it all.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let bytes = BYTES.fetch_add(block(layout), Relaxed) + block(layout);
        MOST.fetch_max(bytes, Relaxed);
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
    use super::*;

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

    /// And where its code runs.
    fn level() -> (Level, u64) {
        let area = |len: usize| {
            #[repr(C, align(4096))]
            #[derive(Clone)]
            struct Page([u8; 4096]);
            let memory = Vec::leak(vec![Page([0; 4096]); len / 4096]);
            let write = NonNull::from(&mut *memory).cast::<u8>();
            // SAFETY: leaked, so it lives for ever, and nothing else has it.
            let area = unsafe { Area::new(write, write.as_ptr() as u64, len) };
            (area.unwrap(), write.as_ptr() as u64)
        };
        let ((code, at), (tables, _)) = (area(32 * MIB), area(MIB));
        (Level { code, tables }, at)
    }

    fn unit(word: u32) -> Unit {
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
        Unit {
            used: std::iter::once(word..word + WORDS).collect(),
            entries: vec![EntryPoint { word, host: 0 }],
            side: (0..WORDS).map(row).collect(),
            exits: exits.map(|host| Exit { host, target: 0 }).into(),
            code,
            ..Unit::default()
        }
    }

    /// The code area has room for all, and pages go to sleep and wake meanwhile.
    #[test]
    fn it_takes_no_more_than_it_was_told() {
        for (most, units_in_page) in [(2 * MIB, 1_u32), (3 * MIB, 5), (3 * MIB, 40)] {
            // A stub in reach of both.
            let ((user, at), (kernel, _)) = (level(), level());
            let at = At(at);
            let words = vec![7; 4096];
            let before = BYTES.load(Relaxed);
            let cache = Cache::new(user, kernel, 1, 1024).taking(most);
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
                    match cache.place(key, cache.now(), &words, &unit(word), &at) {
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
}
