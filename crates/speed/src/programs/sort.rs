//! A quicksort of numbers.

use crate::Room;
use crate::room::Random;

const COUNT: usize = 200_000;

fn insert(all: &mut [u32]) {
    for i in 1..all.len() {
        let item = all[i];
        let mut j = i;
        while j > 0 && all[j - 1] > item {
            all[j] = all[j - 1];
            j -= 1;
        }
        all[j] = item;
    }
}

#[inline(never)]
fn sort(mut all: &mut [u32]) {
    while all.len() > 24 {
        let (a, b, c) = (all[0], all[all.len() / 2], all[all.len() - 1]);
        let pivot = a.min(b).max(a.max(b).min(c));
        let (mut i, mut j) = (0, all.len() - 1);
        loop {
            while all[i] < pivot {
                i += 1;
            }
            while all[j] > pivot {
                j -= 1;
            }
            if i >= j {
                break;
            }
            all.swap(i, j);
            i += 1;
            j -= 1;
        }
        let (left, right) = all.split_at_mut(i);
        sort(left);
        all = right;
    }
    insert(all);
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let all = room.take::<u32>(COUNT);
    let mut random = Random(123_456_789);
    let mut result = 0u64;
    for _ in 0..5 {
        for item in &mut *all {
            *item = random.next() as u32;
        }
        sort(all);
        for pair in all.windows(2) {
            let wrong = u64::from(pair[1] < pair[0]);
            result = result
                .wrapping_mul(31)
                .wrapping_add(u64::from(pair[1]) + wrong);
        }
    }
    result
}
