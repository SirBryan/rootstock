//! A merge sort of references, with a comparison called through a pointer.

use core::cmp::Ordering;
use core::hint::black_box;

use crate::Room;
use crate::room::{Random, Zero};

const COUNT: usize = 60_000;

struct Record {
    key: u32,
    id: u32,
    weight: [u64; 2],
}
// SAFETY: numbers.
unsafe impl Zero for Record {}

type Compare = fn(&Record, &Record) -> Ordering;
type Item<'a> = Option<&'a Record>;

#[inline(never)]
fn by_key(a: &Record, b: &Record) -> Ordering {
    a.key.cmp(&b.key).then(a.id.cmp(&b.id))
}

#[inline(never)]
fn by_weight(a: &Record, b: &Record) -> Ordering {
    a.weight[1].cmp(&b.weight[1])
}

fn less(a: Item<'_>, b: Item<'_>, compare: Compare) -> bool {
    a.zip(b)
        .is_some_and(|(a, b)| compare(a, b) == Ordering::Less)
}

#[inline(never)]
fn sort<'a>(all: &mut [Item<'a>], room: &mut [Item<'a>], compare: Compare) {
    if all.len() <= 8 {
        for i in 1..all.len() {
            let item = all[i];
            let mut j = i;
            while j > 0 && less(item, all[j - 1], compare) {
                all[j] = all[j - 1];
                j -= 1;
            }
            all[j] = item;
        }
        return;
    }
    let middle = all.len() / 2;
    let (left, right) = all.split_at_mut(middle);
    sort(left, &mut room[..middle], compare);
    sort(right, &mut room[middle..], compare);
    for (to, from) in room.iter_mut().zip(&*left) {
        *to = *from;
    }
    let (mut i, mut j, mut to) = (0, middle, 0);
    while i < middle && j < all.len() {
        if less(all[j], room[i], compare) {
            all[to] = all[j];
            j += 1;
        } else {
            all[to] = room[i];
            i += 1;
        }
        to += 1;
    }
    while i < middle {
        all[to] = room[i];
        to += 1;
        i += 1;
    }
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let records = room.take::<Record>(COUNT);
    let mut random = Random(42);
    for (id, record) in (0..).zip(&mut *records) {
        let key = (random.next() % 50_000) as u32;
        *record = Record {
            key,
            id,
            weight: [0, random.next()],
        };
    }
    let items = room.take::<Item<'_>>(COUNT);
    for (item, record) in items.iter_mut().zip(&*records) {
        *item = Some(record);
    }
    let spare = room.take(COUNT);
    let orders = black_box([by_key as Compare, by_weight]);
    let with = |result: u64, item: Item<'_>| {
        let id = item.map_or(0, |record| record.id);
        result.wrapping_mul(1_000_003).wrapping_add(id.into())
    };
    let result = (0..8).fold(0, |result, round| {
        sort(items, spare, orders[round % 2]);
        with(result, items[round * 991])
    });
    // And the whole order that the last one left.
    items
        .iter()
        .fold(result, |result, &item| with(result, item))
}
