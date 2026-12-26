//! A checksum of what a program writes, for a comparison with what the same program writes elsewhere.

/// FNV-1a, 64 bits: enough against mistakes.
const START: u64 = 0xcbf2_9ce4_8422_2325;
const PRIME: u64 = 0x0100_0000_01b3;

/// Of the words of a text, but for those that are times, as `0.031s`. A file of another kind has words too.
#[derive(Clone, Copy, Debug)]
pub struct Sum {
    words: u64,
    word: u64,
    len: usize,
    /// Whether the word is digits and points so far, or that and an `s` behind them.
    number: bool,
    time: bool,
    point: bool,
}

impl Default for Sum {
    fn default() -> Sum {
        Sum {
            words: START,
            word: START,
            len: 0,
            number: true,
            time: false,
            point: false,
        }
    }
}

impl Sum {
    pub fn add(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte.is_ascii_whitespace() {
                self.end();
                continue;
            }
            self.time = self.number && self.point && byte == b's';
            self.number &= byte.is_ascii_digit() || byte == b'.';
            self.point |= byte == b'.';
            self.word = (self.word ^ u64::from(byte)).wrapping_mul(PRIME);
            self.len += 1;
        }
    }

    fn end(&mut self) {
        let mut words = self.words;
        if self.len > 0 && !self.time {
            words = (words ^ self.word).wrapping_mul(PRIME).rotate_left(5);
        }
        *self = Sum {
            words,
            ..Sum::default()
        };
    }

    #[must_use]
    pub fn finish(mut self) -> u64 {
        self.end();
        self.words
    }
}

#[cfg(test)]
mod tests {
    use super::Sum;

    fn of(parts: &[&[u8]]) -> u64 {
        let mut sum = Sum::default();
        parts.iter().for_each(|part| sum.add(part));
        sum.finish()
    }

    #[test]
    fn only_times_and_the_space_between_words_make_no_difference() {
        let text = of(&[b"select 0.031s ok\n"]);
        assert_eq!(text, of(&[b"select 12.5", b"s  o", b"k"]));
        for other in [
            &b"select 0.031 ok"[..],
            b"select 1s ok",
            b"select 0.031sx ok",
            b"select ok 0.031s ok",
            b"ok select",
            b"selecto k",
            b"",
        ] {
            assert_ne!(text, of(&[other]), "{}", other.escape_ascii());
        }
    }
}
