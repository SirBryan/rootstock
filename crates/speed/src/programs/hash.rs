//! A hash table with open addressing.

use crate::Room;
use crate::room::{Random, Zero, clear};

const SIZE: usize = 1 << 16;

struct Slot {
    key: u64,
    value: u64,
}
// SAFETY: numbers.
unsafe impl Zero for Slot {}

#[inline(never)]
fn mix(mut key: u64) -> u64 {
    key ^= key >> 33;
    key = key.wrapping_mul(0xff51_afd7_ed55_8ccd);
    key ^= key >> 33;
    key = key.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    key ^ key >> 33
}

#[inline(never)]
fn put(table: &mut [Slot; SIZE], key: u64, value: u64) {
    let mut at = mix(key) as usize % SIZE;
    while table[at].key != 0 && table[at].key != key {
        at = (at + 1) % SIZE;
    }
    table[at].key = key;
    table[at].value += value;
}

#[inline(never)]
fn get(table: &[Slot; SIZE], key: u64) -> u64 {
    let mut at = mix(key) as usize % SIZE;
    while table[at].key != 0 {
        if table[at].key == key {
            return table[at].value;
        }
        at = (at + 1) % SIZE;
    }
    0
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let Some(table) = room.take::<Slot>(SIZE).as_mut_array() else {
        return 0;
    };
    let mut sum = 0u64;
    for round in 0..60 {
        clear(table);
        let seed = 88_172_645_463_325_252 + round;
        let mut random = Random(seed);
        for value in 0..40_000 {
            put(table, random.next() | 1, value);
        }
        random = Random(seed);
        for _ in 0..80_000 {
            sum = sum.wrapping_add(get(table, random.next() | 1));
        }
    }
    sum
}
