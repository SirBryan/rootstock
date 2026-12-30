//! An application: hundreds of small functions in many libraries, each run now and then, and none for long.
//!
//! The other programs each have a kernel that fits into the first cache of code, even into that of decoded
//! operations. What a desktop and its applications run doesn't, and there the CPU waits for the code itself: its
//! bytes count for more than its instructions. `CLASSES`, `DEEP` and [`skewed`] are chosen so that a Zen 4 misses
//! its caches of code as often in this program, translated, as in the programs of macOS 26 from its start until a
//! minute behind the login. On 26 December 2026:
//!
//! | for 1,000 x86 instructions | macOS | this |
//! |---|---|---|
//! | not in the first cache of code | 26 | 23 |
//! | not in the cache of operations | 35 | 43 |
//! | not in the first cache of data | 4.0 | 5.5 |
//! | wrong guesses | 1.8 | 3.7 |
//! | branches taken | 71 | 73 |
//! | the CPU's slots left empty by its front end | 44 % | 32 % |

use core::arch::naked_asm;
use core::hint::black_box;
use core::ptr;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::Release};

use crate::Room;
use crate::room::{Random, Zero};

type Method = fn(&World, &Object, u64) -> u64;
/// One that other libraries call.
type Shared = extern "C" fn(&World, &Object, u64) -> u64;

const CLASSES: usize = 16;
const SELECTORS: usize = 32;
const OBJECTS: usize = 2048;
const EVENTS: u64 = 1_000_000;
/// Methods call others so deep.
const DEEP: u64 = 4;

#[repr(C)]
struct Object {
    /// The class's address, with bits that are not a part of it.
    class: AtomicU64,
    count: AtomicU64,
    values: [AtomicU64; 6],
}
// SAFETY: numbers.
unsafe impl Zero for Object {}

#[repr(C)]
#[derive(Clone, Copy)]
struct Bucket {
    selector: u64,
    method: Option<Method>,
}

#[repr(C)]
struct Class {
    mask: u64,
    buckets: [Bucket; SELECTORS * 2],
}
// SAFETY: numbers and `None`.
unsafe impl Zero for Class {}

/// Memory that is given out; while it is free, the first word is the number of the next.
struct Block([AtomicU64; 4]);
// SAFETY: numbers.
unsafe impl Zero for Block {}

/// What a library has of another: where its functions are, as the loader wrote it.
static ELSEWHERE: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

struct World<'a> {
    objects: &'a [Object],
    blocks: &'a [Block],
    free: AtomicU64,
}

/// Of 48 bits: programs of Linux on arm64 have as many, half of them above those of x86-64.
const ADDRESS: u64 = 0xffff_ffff_fff8;

/// Names of methods are addresses, some bytes apart.
const fn selector(number: usize) -> u64 {
    0x1_9000 + number as u64 * 9
}

fn place(selector: u64) -> u64 {
    selector >> 3 ^ selector
}

#[inline(never)]
fn send(world: &World, to: &Object, selector: u64, argument: u64) -> u64 {
    // SAFETY: `run` put a class's address there, and it lives as long.
    let class = unsafe { &*((to.class.load(Relaxed) & ADDRESS) as *const Class) };
    let mut at = place(selector) & class.mask;
    loop {
        // SAFETY: the mask is that of their number.
        let bucket = unsafe { class.buckets.get_unchecked(at as usize) };
        if bucket.selector == selector
            && let Some(method) = bucket.method
        {
            return method(world, to, argument);
        }
        if bucket.selector == 0 {
            return 0;
        }
        at = (at + 1) & class.mask;
    }
}

extern "C" fn retain(_: &World, object: &Object, _: u64) -> u64 {
    object.count.fetch_add(1, Relaxed)
}

extern "C" fn release(_: &World, object: &Object, _: u64) -> u64 {
    let before = object.count.fetch_sub(1, Release);
    if before == 0 {
        object.values[5].store(0, Relaxed);
    }
    before
}

/// Takes a block, and leaves its number in the object.
extern "C" fn allocate(world: &World, object: &Object, size: u64) -> u64 {
    let block = world.free.load(Relaxed);
    let Some(Block(words)) = world.blocks.get(block as usize) else {
        return 0;
    };
    world.free.store(words[0].load(Relaxed), Relaxed);
    words[0].store(size, Relaxed);
    words[1].store(object.values[0].load(Relaxed), Relaxed);
    words[2].store(0, Relaxed);
    words[3].store(0, Relaxed);
    block
}

extern "C" fn give_back(world: &World, _: &Object, block: u64) -> u64 {
    if let Some(Block(words)) = world.blocks.get(block as usize) {
        words[0].store(world.free.load(Relaxed), Relaxed);
        world.free.store(block, Relaxed);
    }
    0
}

/// Whether a value is what a name of a few bytes hashes to.
extern "C" fn matches(_: &World, object: &Object, name: u64) -> u64 {
    let mut hash = 5381u64;
    for byte in name.to_le_bytes() {
        if byte == 0 {
            break;
        }
        hash = hash.wrapping_mul(33) ^ u64::from(byte);
    }
    u64::from(hash & 15 == object.values[3].load(Relaxed) & 15)
}

const LIBRARY: [Shared; 5] = [retain, release, allocate, give_back, matches];

/// How code of library `L` calls function `N` of another: every library has its own, as a linker makes them.
#[unsafe(naked)]
unsafe extern "C" fn stub<const L: usize, const N: usize>(_: &World, _: &Object, _: u64) -> u64 {
    #[cfg(all(target_arch = "aarch64", not(target_vendor = "apple")))]
    naked_asm!(
        "adrp x16, {to} + 8 * {n}",
        "ldr x16, [x16, :lo12:{to} + 8 * {n}]",
        "br x16",
        "// {l}",
        to = sym ELSEWHERE,
        n = const N,
        l = const L,
    );
    #[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
    naked_asm!(
        "adrp x16, {to}@PAGE + {at}",
        "ldr x16, [x16, {to}@PAGEOFF + {at}]",
        "br x16",
        "// {l}",
        to = sym ELSEWHERE,
        at = const 8 * N,
        l = const L,
    );
    #[cfg(target_arch = "x86_64")]
    naked_asm!(
        "jmp qword ptr [rip + {to} + 8 * {n}]",
        "# {l}",
        to = sym ELSEWHERE,
        n = const N,
        l = const L,
    );
}

#[inline(always)]
fn call<const L: usize, const N: usize>(world: &World, object: &Object, argument: u64) -> u64 {
    // SAFETY: `run` wrote functions with these arguments to where the stub looks.
    unsafe { stub::<L, N>(world, object, argument) }
}

/// A function that only its own library calls.
#[inline(never)]
fn helper<const K: usize>(object: &Object, value: u64) -> u64 {
    let field = object.values[K % 5].load(Relaxed);
    let mixed = field.rotate_left(K as u32 % 63 + 1) ^ value.wrapping_mul(K as u64 * 2 + 0x9e35);
    if mixed & (1 << (K % 9)) == 0 {
        return mixed.wrapping_add(K as u64);
    }
    let other = object.values[(K + 3) % 5].load(Relaxed);
    if other > mixed {
        other - mixed
    } else {
        mixed >> (K % 5 + 1)
    }
}

/// The 512 methods are all this one, and differ in what they compute, call and store.
#[inline(never)]
fn method<const K: usize, const L: usize>(world: &World, this: &Object, argument: u64) -> u64 {
    let depth = argument & 7;
    let k = K as u64;
    let value = this.values[K % 6].load(Relaxed);
    let mut sum = value ^ argument >> 3;
    if depth == 0 || sum % (K as u64 % 3 + 5) == 1 {
        return sum.wrapping_add(k);
    }
    call::<L, 0>(world, this, 0);
    let next = &world.objects[(value.wrapping_add(k * 7) % OBJECTS as u64) as usize];
    if K % 4 == 0 {
        let block = call::<L, 2>(world, next, k % 64 + 16);
        sum ^= send(
            world,
            next,
            selector(K * 5 % SELECTORS),
            (depth - 1) | (sum << 3),
        );
        call::<L, 3>(world, next, block);
    }
    sum = match sum >> (K % 7) & 3 {
        0 => sum.wrapping_add(next.values[K % 5].load(Relaxed)),
        1 => helper::<K>(next, sum),
        2 => {
            let name = 0x6568_7461 + k * 0x101;
            sum.wrapping_add(call::<L, 4>(world, next, name))
        }
        _ => sum ^ (value << (K % 11)).wrapping_add(k * 3),
    };
    if K % 3 != 0 {
        let to = selector(K * 11 % SELECTORS);
        sum = sum.wrapping_add(send(world, next, to, (depth - 1) | (sum << 3)));
    }
    if K % 5 < 2 && sum & 4 != 0 {
        sum = helper::<K>(this, sum).wrapping_sub(value);
        let to = selector(K * 3 % SELECTORS);
        sum ^= send(world, this, to, (depth - 1) | (sum << 3));
    }
    this.values[K % 3].store(sum.wrapping_mul(k | 1), Relaxed);
    call::<L, 1>(world, this, 0);
    sum
}

macro_rules! library {
    ($l:literal: $($k:literal)*) => { [$(method::<{ $l * SELECTORS + $k }, $l>),*] };
}
macro_rules! libraries {
    ($($l:literal)*) => {
        [$(library![$l: 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31]),*]
    };
}

/// A class's methods are all in one library.
static METHODS: [[Method; SELECTORS]; CLASSES] = libraries![0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15];

/// One of so many, the first ones much more often than the last.
fn skewed(random: u64, of: usize) -> usize {
    const TIMES: u32 = 3;
    let of = of as u64;
    let least = (0..TIMES).fold(of, |sum, n| (sum * (random >> (n * 16) & 0xffff)) >> 16);
    least as usize
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    for (place, function) in ELSEWHERE.iter().zip(LIBRARY) {
        place.store(black_box(function) as usize, Relaxed);
    }
    let classes = room.take::<Class>(CLASSES);
    for (class, methods) in classes.iter_mut().zip(&METHODS) {
        class.mask = class.buckets.len() as u64 - 1;
        for (number, &method) in methods.iter().enumerate() {
            let selector = selector(number);
            let mut at = place(selector) & class.mask;
            while class.buckets[at as usize].selector != 0 {
                at = (at + 1) & class.mask;
            }
            class.buckets[at as usize] = Bucket {
                selector,
                method: Some(method),
            };
        }
    }
    let mut random = Random(0x3ade_68b1);
    let objects = room.take::<Object>(OBJECTS);
    for object in &mut *objects {
        let class = &classes[skewed(random.next(), CLASSES)];
        object.class = (ptr::from_ref(class) as u64 | 1 << 56).into();
        object.count = 1.into();
        object.values = [(); 6].map(|()| (random.next() >> 20).into());
    }
    let blocks = room.take::<Block>(256);
    for (number, block) in blocks.iter().enumerate() {
        block.0[0].store(number as u64 + 1, Relaxed);
    }
    let world = World {
        objects,
        blocks,
        free: 0.into(),
    };
    let mut sum = 0u64;
    for _ in 0..EVENTS {
        let event = random.next();
        let object = &world.objects[skewed(event, OBJECTS)];
        let to = selector(skewed(event >> 8, SELECTORS));
        sum = sum.wrapping_add(send(&world, object, to, DEEP | event << 3));
    }
    sum
}
