//! Methods found by name in a cache, and counts of references: the shape of Objective-C code.

use core::hint::black_box;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::Room;
use crate::room::Zero;

type Method = fn(&Object, Selector, u64) -> u64;
type Selector = u64;

/// Addresses of names, as far as the cache is concerned.
const VALUE: Selector = 0x1008;
const ADD: Selector = 0x1011;
const NEXT_VALUE: Selector = 0x101a;
const NEXT: Selector = 0x1023;

#[repr(C)]
#[derive(Clone, Copy)]
struct Bucket {
    selector: Selector,
    method: Option<Method>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Class {
    mask: u64,
    buckets: [Bucket; 16],
}

#[repr(C)]
struct Object {
    /// The class's address, with bits that are not a part of it.
    class: AtomicU64,
    count: AtomicU64,
    values: [AtomicU64; 2],
    next: *mut Object,
}
// SAFETY: numbers, null pointers and `None`.
unsafe impl Zero for Object {}
// SAFETY: as above.
unsafe impl Zero for Class {}

/// Of 48 bits: programs of Linux on arm64 have as many, half of them above those of x86-64.
const ADDRESS: u64 = 0xffff_ffff_fff8;

fn place(selector: Selector) -> u64 {
    (selector >> 3 ^ selector) & 15
}

#[inline(never)]
fn missing(_: &Object, _: Selector, _: u64) -> u64 {
    0
}

#[inline(never)]
fn send(to: &Object, selector: Selector, argument: u64) -> u64 {
    let class = (to.class.load(Ordering::Relaxed) & ADDRESS) as *const Class;
    // SAFETY: `run` put a class's address there, and it lives as long.
    let class = unsafe { &*class };
    let mut at = place(selector) & class.mask;
    loop {
        // SAFETY: the mask is 15.
        let bucket = unsafe { class.buckets.get_unchecked(at as usize) };
        if bucket.selector == selector
            && let Some(method) = bucket.method
        {
            return method(to, selector, argument);
        }
        if bucket.selector == 0 {
            return missing(to, selector, argument);
        }
        at = (at + 1) & class.mask;
    }
}

#[inline(never)]
fn retain(object: &Object) -> &Object {
    object.count.fetch_add(1, Ordering::Relaxed);
    object
}

#[inline(never)]
fn release(object: &Object) {
    if object.count.fetch_sub(1, Ordering::Release) == 0 {
        object.values[1].store(0, Ordering::Relaxed);
    }
}

fn get(object: &Object, index: usize) -> u64 {
    object.values[index].load(Ordering::Relaxed)
}

fn plain_value(this: &Object, _: Selector, _: u64) -> u64 {
    get(this, 0)
}

fn mixed_value(this: &Object, _: Selector, _: u64) -> u64 {
    get(this, 0) ^ get(this, 1)
}

fn added_value(this: &Object, _: Selector, _: u64) -> u64 {
    send(this, ADD, 1)
}

fn add(this: &Object, _: Selector, argument: u64) -> u64 {
    let sum = get(this, 1).wrapping_add(argument);
    this.values[1].store(sum, Ordering::Relaxed);
    sum
}

fn next(this: &Object, _: Selector, _: u64) -> u64 {
    this.next as u64
}

fn next_value(this: &Object, _: Selector, argument: u64) -> u64 {
    let next = send(this, NEXT, 0) as *const Object;
    // SAFETY: `run` made each object's next one another.
    let next = retain(unsafe { &*next });
    let value = send(next, VALUE, argument);
    release(next);
    value.wrapping_add(argument)
}

fn define(class: &mut Class, selector: Selector, method: Method) {
    class.mask = 15;
    let mut at = place(selector) as usize;
    while class.buckets[at].selector != 0 {
        at = (at + 1) % 16;
    }
    class.buckets[at] = Bucket {
        selector,
        method: Some(method),
    };
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let classes = room.take::<Class>(3);
    let values = [plain_value as Method, mixed_value, added_value];
    for (class, value) in classes.iter_mut().zip(values) {
        define(class, VALUE, value);
        define(class, ADD, add);
        define(class, NEXT_VALUE, next_value);
        define(class, NEXT, next);
    }
    let objects = room.take::<Object>(256);
    let first = objects.as_mut_ptr();
    for i in 0..256 {
        let class = ptr::from_ref(&classes[i * 7 % 3]) as u64 | 1 << 56;
        let object = Object {
            class: class.into(),
            count: 1.into(),
            values: [(i as u64).into(), (i as u64 * 3).into()],
            next: first.wrapping_add((i * 37 + 11) % 256),
        };
        // SAFETY: one of the 256.
        unsafe { first.wrapping_add(i).write(object) };
    }
    // SAFETY: just written, and only their atomic parts change from now on.
    let objects = unsafe { core::slice::from_raw_parts(first, 256) };
    let mut sum = 0u64;
    for round in 0..8_000 {
        for object in objects {
            sum = sum.wrapping_add(send(object, black_box(NEXT_VALUE), round));
        }
    }
    sum
}
