//! Loops over text, byte by byte, and short copies.

use crate::Room;
use crate::room::{Random, copy};

const SIZE: usize = 1 << 16;

/// To the zero byte.
#[inline(never)]
fn length(text: &[u8]) -> usize {
    let mut at = 0;
    while text[at] != 0 {
        at += 1;
    }
    at
}

#[inline(never)]
fn compare(a: &[u8], b: &[u8]) -> i32 {
    let mut at = 0;
    while a[at] != 0 && a[at] == b[at] {
        at += 1;
    }
    i32::from(a[at]) - i32::from(b[at])
}

#[inline(never)]
fn find(text: &[u8], byte: u8) -> Option<usize> {
    let mut at = 0;
    while text[at] != 0 {
        if text[at] == byte {
            return Some(at);
        }
        at += 1;
    }
    None
}

#[inline(never)]
fn characters(text: &[u8]) -> u32 {
    let (mut at, mut hash) = (0, 0u32);
    while at < text.len() {
        let mut c = u32::from(text[at]);
        at += 1;
        let mut more = || {
            at += 1;
            u32::from(text[at - 1] & 63)
        };
        if c >= 0xe0 {
            c = (c & 15) << 12 | more() << 6 | more();
        } else if c >= 0x80 {
            c = (c & 31) << 6 | more();
        }
        hash = (hash ^ c).wrapping_mul(16_777_619);
    }
    hash
}

#[inline(never)]
fn upper(to: &mut [u8], from: &[u8]) {
    for (to, from) in to.iter_mut().zip(from) {
        *to = from.to_ascii_uppercase();
    }
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let [text, shout] = [0; 2].map(|_| room.take::<u8>(SIZE));
    let counts = room.take::<u32>(256);
    let mut random = Random(7);
    let mut end = 0;
    let mut put = |byte: u8| {
        text[end] = byte;
        end += 1;
        end
    };
    let mut size = 0;
    while size < SIZE - 32 {
        for _ in 0..=random.next() % 11 {
            let letter = (random.next() % 40) as u8;
            if letter < 36 {
                put(b'a' + letter % 26);
            } else {
                put(0xc3);
                put(0x80 + letter);
            }
        }
        size = put(b' ');
    }
    let mut result = 0u64;
    for _ in 0..80 {
        result += length(text) as u64;
        upper(shout, text);
        result += u64::from(characters(&text[..size]));
        let mut rest = &text[..];
        let mut before = [0; 64];
        while let Some(end) = find(rest, b' ') {
            let mut word = [0; 64];
            copy(&mut word[..end], &rest[..end]);
            result += u64::from(compare(&word, &before) > 0);
            copy(&mut before[..=end], &word[..=end]);
            rest = &rest[end + 1..];
        }
        for byte in &shout[..size] {
            counts[usize::from(*byte)] += 1;
        }
        result ^= u64::from(counts[usize::from(b'E')]);
    }
    result
}
