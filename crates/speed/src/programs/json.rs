//! A parser of JSON.

use crate::Room;
use crate::room::Random;

struct Text<'a> {
    bytes: &'a mut [u8],
    length: usize,
}

impl Text<'_> {
    fn put(&mut self, text: &str) {
        for &byte in text.as_bytes() {
            self.bytes[self.length] = byte;
            self.length += 1;
        }
    }

    fn number(&mut self, mut value: u64) {
        let (mut digits, mut count) = ([0; 24], 0);
        loop {
            digits[count] = b'0' + (value % 10) as u8;
            count += 1;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        for &digit in digits[..count].iter().rev() {
            self.bytes[self.length] = digit;
            self.length += 1;
        }
    }
}

/// Ends in a zero byte.
struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    hash: u64,
    count: u64,
    sum: f64,
}

impl Parser<'_> {
    #[inline(always)]
    fn here(&self) -> u8 {
        self.text[self.at]
    }

    #[inline(always)]
    fn spaces(&mut self) {
        while matches!(self.here(), b' ' | b'\n') {
            self.at += 1;
        }
    }

    #[inline(never)]
    fn string(&mut self) {
        self.at += 1;
        let mut hash = 14_695_981_039_346_656_037u64;
        while self.here() != b'"' {
            if self.here() == b'\\' {
                self.at += 1;
            }
            hash = (hash ^ u64::from(self.here())).wrapping_mul(1_099_511_628_211);
            self.at += 1;
        }
        self.at += 1;
        self.hash = self.hash.wrapping_add(hash);
    }

    #[inline(never)]
    fn number(&mut self) {
        let negative = self.here() == b'-';
        self.at += usize::from(negative);
        let mut whole = 0u64;
        while self.here().is_ascii_digit() {
            whole = whole * 10 + u64::from(self.here() - b'0');
            self.at += 1;
        }
        let mut value = whole as f64;
        if self.here() == b'.' {
            self.at += 1;
            let mut place = 0.1;
            while self.here().is_ascii_digit() {
                value += f64::from(self.here() - b'0') * place;
                place *= 0.1;
                self.at += 1;
            }
        }
        self.sum += if negative { -value } else { value };
    }

    #[inline(never)]
    fn value(&mut self) {
        self.spaces();
        self.count += 1;
        match self.here() {
            open @ (b'{' | b'[') => {
                let close = open + 2;
                self.at += 1;
                self.spaces();
                if self.here() == close {
                    self.at += 1;
                    return;
                }
                loop {
                    if open == b'{' {
                        self.spaces();
                        self.string();
                        self.spaces();
                        self.at += 1;
                    }
                    self.value();
                    self.spaces();
                    self.at += 1;
                    if self.text[self.at - 1] == close {
                        return;
                    }
                }
            }
            b'"' => self.string(),
            b't' => {
                self.at += 4;
                self.hash += 1;
            }
            b'f' => self.at += 5,
            b'n' => self.at += 4,
            _ => self.number(),
        }
    }
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let mut text = Text {
        bytes: room.take(1 << 17),
        length: 0,
    };
    let mut random = Random(23);
    text.put("[");
    while text.length < (1 << 17) - 400 {
        text.put("{\"id\": ");
        text.number(random.next() % 100_000);
        text.put(", \"name\": \"item ");
        text.number(random.next() % 1000);
        text.put(" \\\"x\\\"\", \"pos\": [-");
        text.number(random.next() % 180);
        text.put(".");
        text.number(random.next() % 10_000);
        text.put(", ");
        text.number(random.next() % 90);
        text.put(".5], \"on\": ");
        text.put(if random.next() % 2 == 1 {
            "true"
        } else {
            "false"
        });
        text.put(", \"tags\": [\"alpha\", \"beta\", null], \"sub\": {}},\n ");
    }
    text.put("0]\0");
    let mut result = 0u64;
    for _ in 0..200 {
        let mut parser = Parser {
            text: text.bytes,
            at: 0,
            hash: 0,
            count: 0,
            sum: 0.0,
        };
        parser.value();
        let sum = (parser.sum * 0.5) as i64 as u64;
        result = result
            .wrapping_mul(31)
            .wrapping_add(parser.hash)
            .wrapping_add(parser.count)
            .wrapping_add(sum);
    }
    result
}
