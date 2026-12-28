//! A block of SHA-512 by ARM's instructions for it, with any choice of registers: all 80 rounds in a row, as fast functions have them.

use core::ops::Range;

use crate::random::Random;

/// Which registers the code uses.
#[derive(Clone, Debug)]
pub struct Choice {
    /// The state: A and B, C and D, E and F, G and H.
    pub state: [u32; 4],
    /// The last 16 words, and their sums with the constants.
    pub words: [u32; 8],
    pub sums: [u32; 8],
    /// Four for what is between, and four for the state before the block.
    pub others: [u32; 4],
    pub before: [u32; 4],
    /// The general registers with the addresses of the state, of the block and of the constants, and with the number of blocks.
    pub hash: u32,
    pub from: u32,
    pub base: u32,
    pub blocks: u32,
    /// Another order of what doesn't depend on each other.
    pub turned: bool,
}

/// The code, and which of its words are the rounds.
#[derive(Clone, Debug)]
pub struct Block {
    pub words: Vec<u32>,
    pub rounds: Range<u32>,
}

impl Choice {
    pub const USUAL: Choice = Choice {
        state: [27, 26, 25, 24],
        words: [7, 6, 5, 4, 3, 2, 1, 0],
        sums: [23, 22, 21, 20, 19, 18, 17, 16],
        others: [31, 30, 29, 28],
        before: [8, 9, 10, 11],
        hash: 0,
        from: 2,
        base: 4,
        blocks: 1,
        turned: false,
    };

    /// Any registers.
    #[must_use]
    pub fn any(random: &mut Random) -> Choice {
        let mut all: [u32; 32] = core::array::from_fn(|n| n as u32);
        let mut general: [u32; 30] = core::array::from_fn(|n| n as u32);
        let mut mix = |some: &mut [u32]| {
            for at in 1..some.len() {
                some.swap(at, random.below(at as u64 + 1) as usize);
            }
        };
        mix(&mut all);
        mix(&mut general);
        let mut some = all.into_iter();
        let mut next = || some.next().unwrap_or_default();
        Choice {
            state: [(); 4].map(|()| next()),
            words: [(); 8].map(|()| next()),
            sums: [(); 8].map(|()| next()),
            others: [(); 4].map(|()| next()),
            before: [(); 4].map(|()| next()),
            hash: general[0],
            from: general[1],
            base: general[2],
            blocks: general[3],
            turned: random.below(2) != 0,
        }
    }
}

impl Block {
    /// The code: the state from memory, all blocks, and the state back to memory.
    #[must_use]
    pub fn new(choice: &Choice) -> Block {
        let h = |d: u32, n: u32, m: u32| 0xce60_8000 | m << 16 | n << 5 | d;
        let h2 = |d: u32, n: u32, m: u32| 0xce60_8400 | m << 16 | n << 5 | d;
        let su0 = |d: u32, n: u32| 0xcec0_8000 | n << 5 | d;
        let su1 = |d: u32, n: u32, m: u32| 0xce60_8800 | m << 16 | n << 5 | d;
        let ext = |d: u32, n: u32, m: u32| 0x6e00_4000 | m << 16 | n << 5 | d;
        let mov = |d: u32, n: u32| 0x4ea0_1c00 | n << 16 | n << 5 | d;
        let add = |d: u32, n: u32, m: u32| 0x4ee0_8400 | m << 16 | n << 5 | d;
        let ldr = |t: u32, n: u32, at: usize| 0x3dc0_0000 | (at as u32 / 16) << 10 | n << 5 | t;
        let str = |t: u32, n: u32, at: usize| 0x3d80_0000 | (at as u32 / 16) << 10 | n << 5 | t;
        let rev64 = |d: u32| 0x4e20_0800 | d << 5 | d;
        let up = |d: u32, by: u32| 0x9100_0000 | by << 10 | d << 5 | d;
        let down = |d: u32, by: u32| 0xd100_0000 | by << 10 | d << 5 | d;

        let Choice {
            state,
            words,
            sums,
            others: [fg, de, one, more],
            before,
            hash,
            from,
            base,
            blocks,
            turned,
        } = *choice;
        let of = |registers: [u32; 8], n: usize| registers[n % 8];
        let mut code: Vec<u32> = (0..4).map(|n| ldr(before[n], hash, 16 * n)).collect();
        let top = code.len();
        code.extend((0..4).map(|n| mov(state[n], before[n])));
        for n in 0..8 {
            code.extend([ldr(words[n], from, 16 * n), rev64(words[n])]);
            code.extend([ldr(sums[n], base, 16 * n), add(sums[n], sums[n], words[n])]);
        }
        code.extend([up(from, 0x80), up(base, 0x80)]);
        let start = code.len() as u32;
        let mut now = state;
        for n in 0..40 {
            let [ab, cd, ef, gh] = now;
            let (sum, word) = (of(sums, n), of(words, n));
            code.extend([ext(sum, sum, sum), ext(fg, ef, gh), ext(de, cd, ef)]);
            if n < 32 {
                code.push(if turned {
                    add(gh, sum, gh)
                } else {
                    add(gh, gh, sum)
                });
                code.push(ext(more, of(words, n + 4), of(words, n + 5)));
                code.push(ldr(one, base, 16 * (n % 8)));
                code.extend([h(gh, fg, de), su0(word, of(words, n + 1)), mov(de, gh)]);
                if turned {
                    code.extend([su1(word, of(words, n + 7), more), add(sum, one, word)]);
                    // C, which SHA512H2 reads, is in both.
                    code.extend([h2(gh, cd, ab), add(cd, de, cd)]);
                } else {
                    code.extend([h2(gh, cd, ab), su1(word, of(words, n + 7), more)]);
                    code.extend([add(cd, cd, de), add(sum, word, one)]);
                }
                if n % 8 == 7 {
                    code.push(up(base, 0x80));
                }
            } else {
                code.extend([add(one, gh, sum), h(one, fg, de), mov(gh, one)]);
                code.extend([h2(gh, cd, ab), add(cd, cd, one)]);
            }
            now = [gh, ab, cd, ef];
        }
        let end = code.len() as u32;
        code.extend((0..4).map(|n| add(before[n], before[n], now[n])));
        code.push(down(base, 0x280));
        code.push(0xf100_0400 | blocks << 5 | blocks);
        let back = top as i32 - code.len() as i32;
        code.push(0x5400_000c | (back as u32 & 0x7_ffff) << 5);
        code.extend((0..4).map(|n| str(before[n], hash, 16 * n)));
        Block {
            words: code,
            rounds: start..end,
        }
    }
}
