//! A compressor of bytes in the manner of LZ4, and its other half.

use crate::Room;
use crate::room::{Random, clear, copy, half, same, word};

const SIZE: usize = 1 << 18;
const TABLE: usize = 1 << 13;

/// Bytes going out.
struct Out<'a> {
    bytes: &'a mut [u8],
    at: usize,
}

impl Out<'_> {
    #[inline(always)]
    fn byte(&mut self, byte: usize) {
        self.bytes[self.at] = byte as u8;
        self.at += 1;
    }

    /// What of a length does not fit in 4 bits.
    #[inline(always)]
    fn length(&mut self, length: usize) {
        if let Some(mut rest) = length.checked_sub(15) {
            while rest >= 255 {
                self.byte(255);
                rest -= 255;
            }
            self.byte(rest);
        }
    }

    #[inline(always)]
    fn copy(&mut self, from: &[u8]) {
        copy(&mut self.bytes[self.at..self.at + from.len()], from);
        self.at += from.len();
    }
}

#[inline(never)]
fn compress(from: &[u8], to: &mut [u8], table: &mut [u32; TABLE]) -> usize {
    let end = from.len() - 12;
    let mut out = Out { bytes: to, at: 0 };
    clear(table);
    let (mut at, mut start) = (1, 0);
    while at < end {
        let here = half(from, at);
        let slot = &mut table[(here.wrapping_mul(2_654_435_761) >> 19) as usize];
        let before = *slot as usize;
        *slot = at as u32;
        if before >= at || at - before > 65535 || half(from, before) != here {
            at += 1 + (at - start) / 64;
            continue;
        }
        let mut length = 4;
        while at + length < end {
            let differ = word(from, at + length) ^ word(from, before + length);
            if differ != 0 {
                length += differ.trailing_zeros() as usize / 8;
                break;
            }
            length += 8;
        }
        length = length.min(end - at);
        let plain = at - start;
        out.byte(plain.min(15) << 4 | (length - 4).min(15));
        out.length(plain);
        out.copy(&from[start..at]);
        out.byte(at - before);
        out.byte((at - before) >> 8);
        out.length(length - 4);
        at += length;
        start = at;
    }
    let plain = from.len() - start;
    out.byte(plain.min(15) << 4);
    out.length(plain);
    out.copy(&from[start..]);
    out.at
}

#[inline(never)]
fn expand(from: &[u8], to: &mut [u8]) -> usize {
    let mut out = Out { bytes: to, at: 0 };
    let mut at = 0;
    let more = |at: &mut usize, mut length: usize| {
        if length == 15 {
            loop {
                let byte = from[*at];
                *at += 1;
                length += usize::from(byte);
                if byte != 255 {
                    break;
                }
            }
        }
        length
    };
    loop {
        let token = usize::from(from[at]);
        at += 1;
        let plain = more(&mut at, token >> 4);
        out.copy(&from[at..at + plain]);
        at += plain;
        if at >= from.len() {
            return out.at;
        }
        let back = usize::from(from[at]) | usize::from(from[at + 1]) << 8;
        at += 2;
        let end = out.at + more(&mut at, token & 15) + 4;
        if back >= 8 {
            while out.at < end {
                let bytes = word(out.bytes, out.at - back).to_le_bytes();
                if let Some(to) = out.bytes[out.at..].first_chunk_mut() {
                    *to = bytes;
                }
                out.at += 8;
            }
            out.at = end;
        } else {
            while out.at < end {
                out.byte(out.bytes[out.at - back].into());
            }
        }
    }
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let from = &mut room.take::<u8>(SIZE + 64)[..SIZE];
    let packed = room.take(SIZE + SIZE / 8 + 256);
    let back = room.take(SIZE + 64);
    let Some(table) = room.take(TABLE).as_mut_array() else {
        return 0;
    };
    let mut random = Random(99);
    let mut below = |end: usize| (random.next() % end as u64) as usize;
    let mut at = 0;
    while at < SIZE {
        if at > 64 && below(3) != 0 {
            let (back, length) = (1 + below(at.min(30_000)), 4 + below(28));
            for _ in 0..length.min(SIZE - at) {
                from[at] = from[at - back];
                at += 1;
            }
        } else {
            for _ in 0..(1 + below(14)).min(SIZE - at) {
                from[at] = below(64) as u8 + 32;
                at += 1;
            }
        }
    }
    let mut result = 0u64;
    for round in 0..50 {
        let short = compress(from, packed, table);
        let long = expand(&packed[..short], back);
        let wrong = usize::from(!same(from, &back[..SIZE]));
        result = result
            .wrapping_mul(31)
            .wrapping_add((short + long + wrong * 1000) as u64);
        from[round * 7] ^= 1;
    }
    result
}
