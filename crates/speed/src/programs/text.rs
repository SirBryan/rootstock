//! What programs do that take text in: markup made into other markup by a function for each kind of thing in it, and a search for patterns
//! by nodes that call each other through pointers. Functions are short, test a byte or two and return, so a few values live in each of them
//! and hardly any for long.

use core::cell::Cell;
use core::hint::black_box;

use crate::Room;
use crate::room::Random;

/// Short, and gone over often, so that a CPU guesses nearly all of its branches, as it does in programs that read much text of one kind.
const TEXT: usize = 8 << 10;

/// What a byte is for the markup. Zero is one that stands for itself.
mod kind {
    pub(super) const PLAIN: u8 = 0;
    pub(super) const LETTER: u8 = 1;
    pub(super) const SPACE: u8 = 2;
    pub(super) const MARK: u8 = 3;
    pub(super) const CODE: u8 = 4;
    pub(super) const OPEN: u8 = 5;
    pub(super) const ESCAPE: u8 = 6;
}

const KINDS: [u8; 256] = {
    let mut kinds = [kind::PLAIN; 256];
    let mut byte = 0;
    while byte < 256 {
        kinds[byte] = match byte as u8 {
            b'a'..=b'z' | b'A'..=b'Z' => kind::LETTER,
            b' ' => kind::SPACE,
            b'*' | b'_' => kind::MARK,
            b'`' => kind::CODE,
            b'[' => kind::OPEN,
            b'\\' => kind::ESCAPE,
            _ => kind::PLAIN,
        };
        byte += 1;
    }
    kinds
};

struct Out {
    bytes: [u8; 1024],
    length: usize,
    sum: u64,
}

impl Out {
    #[inline(never)]
    fn put(&mut self, byte: u8) {
        if self.length == self.bytes.len() {
            self.empty();
        }
        if let Some(to) = self.bytes.get_mut(self.length) {
            *to = byte;
            self.length += 1;
        }
    }

    #[inline(never)]
    fn put_all(&mut self, bytes: &[u8], within: Within) {
        if within & 1 << 7 != 0 {
            return;
        }
        for &byte in bytes {
            self.put(byte);
        }
    }

    #[inline(never)]
    fn empty(&mut self) {
        let words = self.bytes.as_chunks::<8>().0;
        self.sum = words.iter().fold(self.sum, |sum, &word| {
            (sum ^ u64::from_le_bytes(word)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        });
        self.length = 0;
    }
}

/// Positions are those behind something, so 0 is none.
type At = usize;

struct Markup<'a> {
    text: &'a [u8],
    out: Out,
}

/// What something lies in, a bit for each kind of thing, and above them how deep.
type Within = u32;
const DEEPER: Within = 1 << 8;
const DEEPEST: Within = 6 << 8;

#[inline(always)]
fn is_letter(byte: u8) -> bool {
    (byte | 0x20).wrapping_sub(b'a') < 26
}

impl Markup<'_> {
    #[inline(always)]
    fn byte(&self, at: At) -> u8 {
        self.text.get(at).copied().unwrap_or(b'\n')
    }

    #[inline(always)]
    fn kind(&self, at: At) -> u8 {
        KINDS[usize::from(self.byte(at))]
    }

    #[inline(never)]
    fn is_escaped(&self, begin: At, at: At) -> bool {
        at > begin && self.byte(at - 1) == b'\\'
    }

    /// Whether something can begin here: no space behind, no letter before.
    #[inline(never)]
    fn opens(&self, begin: At, at: At, end: At, width: usize) -> bool {
        if at + width >= end || self.byte(at + width) == b' ' {
            return false;
        }
        at == begin || !is_letter(self.byte(at - 1))
    }

    /// Where the same byte comes again before `end`, so that it closes what begins here.
    #[inline(never)]
    fn closes(&self, begin: At, end: At, mark: u8) -> At {
        let mut at = begin;
        while at < end {
            if self.byte(at) == mark && !self.is_escaped(begin, at) {
                return at;
            }
            at += 1;
        }
        0
    }

    #[inline(never)]
    fn word(&mut self, begin: At, end: At, within: Within) -> At {
        let mut at = begin;
        while at < end {
            let byte = self.byte(at);
            if !is_letter(byte) {
                break;
            }
            self.out.put(byte ^ (within as u8 & 0x20));
            at += 1;
        }
        at
    }

    #[inline(never)]
    fn spaces(&mut self, begin: At, end: At) -> At {
        let mut at = begin;
        while at < end && self.byte(at) == b' ' {
            at += 1;
        }
        self.out.put(b' ');
        at
    }

    #[inline(never)]
    fn mark(&mut self, begin: At, at: At, end: At, within: Within) -> At {
        let mark = self.byte(at);
        let width = 1 + usize::from(self.byte(at + 1) == mark);
        let bit = 1 << width;
        if within & bit != 0 || !self.opens(begin, at, end, width) {
            return 0;
        }
        let close = self.closes(at + width, end, mark);
        if close == 0 {
            return 0;
        }
        self.out.put(b'<');
        self.out.put(b'b' + width as u8);
        self.line(at + width, close, (within + DEEPER) | bit);
        self.out.put(b'/');
        close + width
    }

    #[inline(never)]
    fn code(&mut self, at: At, end: At, within: Within) -> At {
        let close = self.closes(at + 1, end, b'`');
        if close == 0 {
            return 0;
        }
        for at in at + 1..close {
            self.stands(at, within);
        }
        close + 1
    }

    #[inline(never)]
    fn link(&mut self, at: At, end: At, within: Within) -> At {
        let name = self.closes(at + 1, end, b']');
        if name == 0 || self.byte(name + 1) != b'(' {
            return 0;
        }
        let close = self.closes(name + 2, end, b')');
        if close == 0 {
            return 0;
        }
        self.out.put(b'"');
        self.line(name + 2, close, within + DEEPER);
        self.out.put(b'"');
        self.line(at + 1, name, within + DEEPER);
        close + 1
    }

    /// A byte that is what it is, or a name for it.
    #[inline(never)]
    fn stands(&mut self, at: At, within: Within) -> At {
        let byte = self.byte(at);
        if byte == b'<' {
            self.out.put_all(b"&lt;", within);
        } else if byte == b'>' {
            self.out.put_all(b"&gt;", within);
        } else if byte == b'&' {
            self.out.put_all(b"&amp;", within);
        } else {
            self.out.put(byte);
        }
        at + 1
    }

    /// One thing. Where it doesn't end as it should, its first byte stands for itself.
    #[inline(never)]
    fn thing(&mut self, begin: At, at: At, end: At, within: Within) -> At {
        let kind = self.kind(at);
        if kind == kind::LETTER {
            return self.word(at, end, within);
        }
        if kind == kind::SPACE {
            return self.spaces(at, end);
        }
        let close = if within > DEEPEST {
            0
        } else if kind == kind::MARK {
            self.mark(begin, at, end, within)
        } else if kind == kind::CODE {
            self.code(at, end, within)
        } else if kind == kind::OPEN {
            self.link(at, end, within)
        } else if kind == kind::ESCAPE {
            self.stands(at + 1, within)
        } else {
            0
        };
        if close == 0 {
            self.stands(at, within)
        } else {
            close
        }
    }

    #[inline(never)]
    fn line(&mut self, begin: At, end: At, within: Within) {
        let mut at = begin;
        while at < end {
            at = self.thing(begin, at, end, within);
        }
    }

    fn all(&mut self) {
        let mut at = 0;
        while at < self.text.len() {
            let mut end = at;
            while self.byte(end) != b'\n' {
                end += 1;
            }
            self.line(at, end, 0);
            self.out.put(b'\n');
            at = end + 1;
        }
    }
}

/// What a search is about, beside the place that it is at.
struct Look<'a> {
    text: &'a [u8],
    marks: [Cell<At>; 4],
}

/// No pattern goes deeper.
const DEEP: u32 = 100;

/// Whether what begins at a node fits what begins at a place: where it ends, or 0. A node tests its own part and goes to the next one.
type Go = for<'a> fn(&'a Node<'a>, &'a Look<'a>, At, At, u32) -> At;

struct Node<'a> {
    go: Go,
    next: Option<&'a Node<'a>>,
    other: Option<&'a Node<'a>>,
    /// The bytes that fit.
    set: [u64; 4],
    /// How many are wanted at least, or which mark is set.
    count: usize,
}

impl<'a> Node<'a> {
    fn new(go: Go, bytes: &[u8], next: Option<&'a Node<'a>>) -> Node<'a> {
        let mut set = [0; 4];
        for &byte in bytes {
            set[usize::from(byte >> 6)] |= 1 << (byte & 63);
        }
        Node {
            go,
            next,
            other: None,
            set,
            count: 0,
        }
    }

    #[inline(always)]
    fn fits(&self, byte: u8) -> bool {
        self.set[usize::from(byte >> 6)] >> (byte & 63) & 1 != 0
    }
}

#[inline(always)]
fn on<'a>(node: Option<&'a Node<'a>>, look: &'a Look<'a>, at: At, end: At, deep: u32) -> At {
    match node {
        Some(node) => (node.go)(node, look, at, end, deep),
        None => at,
    }
}

fn one<'a>(node: &'a Node<'a>, look: &'a Look<'a>, at: At, end: At, deep: u32) -> At {
    if at >= end {
        return 0;
    }
    match look.text.get(at) {
        Some(&byte) if node.fits(byte) => on(node.next, look, at + 1, end, deep),
        _ => 0,
    }
}

#[inline(never)]
fn run_of(node: &Node<'_>, look: &Look<'_>, at: At, end: At) -> usize {
    let rest = look.text.get(at..end).unwrap_or(&[]);
    rest.iter().take_while(|&&byte| node.fits(byte)).count()
}

/// As many as fit, and fewer where the rest doesn't fit then.
fn many<'a>(node: &'a Node<'a>, look: &'a Look<'a>, at: At, end: At, deep: u32) -> At {
    if deep > DEEP {
        return 0;
    }
    let mut count = run_of(node, look, at, end);
    while count >= node.count {
        let ends = on(node.next, look, at + count, end, deep + 1);
        if ends != 0 {
            return ends;
        }
        if count == 0 {
            break;
        }
        count -= 1;
    }
    0
}

fn either<'a>(node: &'a Node<'a>, look: &'a Look<'a>, at: At, end: At, deep: u32) -> At {
    if deep > DEEP {
        return 0;
    }
    let ends = on(node.other, look, at, end, deep + 1);
    if ends != 0 {
        return ends;
    }
    on(node.next, look, at, end, deep)
}

fn mark<'a>(node: &'a Node<'a>, look: &'a Look<'a>, at: At, end: At, deep: u32) -> At {
    let mark = &look.marks[node.count % 4];
    let before = mark.replace(at);
    let ends = on(node.next, look, at, end, deep + 1);
    if ends == 0 {
        mark.set(before);
    }
    ends
}

#[inline(never)]
fn is_word(look: &Look<'_>, at: At) -> bool {
    look.text.get(at).is_some_and(|&byte| is_letter(byte))
}

/// Between a letter and none.
fn border<'a>(node: &'a Node<'a>, look: &'a Look<'a>, at: At, end: At, deep: u32) -> At {
    let before = at != 0 && is_word(look, at - 1);
    if before == is_word(look, at) {
        return 0;
    }
    on(node.next, look, at, end, deep)
}

/// Every place where `pattern` fits, and its marks.
#[inline(never)]
fn search<'a>(pattern: &'a Node<'a>, look: &'a Look<'a>) -> u64 {
    let (mut at, mut sum) = (0, 0u64);
    while at < look.text.len() {
        let end = (pattern.go)(pattern, look, at, look.text.len(), 0);
        if end == 0 {
            at += 1;
            continue;
        }
        let marks = look
            .marks
            .iter()
            .fold(end, |sum, mark| sum * 31 + mark.get());
        sum = sum.rotate_left(5) ^ marks as u64;
        at = end.max(at + 1);
    }
    sum
}

const LETTERS: &[u8] = b"etaoinshrdlucmfwypvbgkjqxz";

/// Words, marks and punctuation, nearly all of them closed.
fn written(text: &mut [u8]) {
    let mut random = Random(0x7465_7874);
    let mut at = 0;
    let mut put = |bytes: &[u8]| {
        for &byte in bytes {
            if let Some(to) = text.get_mut(at) {
                *to = byte;
                at += 1;
            }
        }
        at < TEXT
    };
    loop {
        let r = random.next();
        let (open, close): (&[u8], &[u8]) = match r % 40 {
            0 | 1 => (b"*", b"*"),
            2 => (b"**", b"**"),
            3 => (b"_", b" "),
            4 => (b"`", b"`"),
            5 => (b"[", b"](more/of/it)"),
            6 => (b"\\", b"&"),
            7 => (b"<", b">"),
            _ => (b"", b""),
        };
        put(open);
        let length = r >> 8 & 7;
        for n in 0..=length {
            let r = r >> (12 + 4 * n) & 15;
            put(&[LETTERS[(r + n) as usize % LETTERS.len()]]);
        }
        put(close);
        if !put(match r >> 58 {
            0..=3 => b", ",
            4..=6 => b".\n",
            _ => b" ",
        }) {
            return;
        }
    }
}

fn markup(text: &[u8], times: u64) -> u64 {
    let mut sum = 0;
    for _ in 0..times {
        let mut markup = Markup {
            text: black_box(text),
            out: Out {
                bytes: [0; 1024],
                length: 0,
                sum,
            },
        };
        markup.all();
        markup.out.empty();
        sum = markup.out.sum;
    }
    sum
}

fn patterns(text: &[u8], times: u64) -> u64 {
    let vowel: &[u8] = b"aeiou";
    let letters: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
    // \b([a-z]+)(ing|ed|s)\b
    let edge = Node::new(border, b"", None);
    let g = Node::new(one, b"g", Some(&edge));
    let n = Node::new(one, b"n", Some(&g));
    let i = Node::new(one, b"i", Some(&n));
    let d = Node::new(one, b"d", Some(&edge));
    let e = Node::new(one, b"e", Some(&d));
    let s = Node::new(one, b"s", Some(&edge));
    let ed = Node {
        other: Some(&e),
        ..Node::new(either, b"", Some(&s))
    };
    let ing = Node {
        other: Some(&i),
        ..Node::new(either, b"", Some(&ed))
    };
    let ends = Node {
        count: 1,
        ..Node::new(mark, b"", Some(&ing))
    };
    let stem = Node {
        count: 1,
        ..Node::new(many, letters, Some(&ends))
    };
    let begins = Node::new(mark, b"", Some(&stem));
    let suffix = Node::new(border, b"", Some(&begins));
    // [aeiou][^aeiou][aeiou].*, within a line
    let rest = Node {
        count: 1,
        ..Node::new(many, b" ,.", None)
    };
    let third = Node::new(one, vowel, Some(&rest));
    let second = Node::new(one, b"tnshrdlcmfwypvbgk", Some(&third));
    let first = Node::new(one, vowel, Some(&second));
    let begins = Node {
        count: 2,
        ..Node::new(mark, b"", Some(&first))
    };
    // [st][hdn][aeiourn][a-z]
    let last = Node::new(one, letters, None);
    let third = Node::new(one, b"aeiourn", Some(&last));
    let second = Node::new(one, b"hdnsrl", Some(&third));
    let choice = Node::new(one, b"stnheoia", Some(&second));
    let look = Look {
        text: black_box(text),
        marks: [const { Cell::new(0) }; 4],
    };
    (0..times).fold(0, |sum: u64, _| {
        let found = search(black_box(&suffix), &look)
            ^ search(black_box(&begins), &look)
            ^ search(black_box(&choice), &look);
        (sum ^ found).wrapping_mul(0x9e37_79b9_7f4a_7c15)
    })
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let text = room.take::<u8>(TEXT);
    written(text);
    markup(text, 320) ^ patterns(text, 256)
}

/// The first half alone: tests and calls, and no jump by a register but returns.
pub(crate) mod text_markup {
    pub(crate) fn run(room: &mut crate::Room<'_>) -> u64 {
        let text = room.take::<u8>(super::TEXT);
        super::written(text);
        super::markup(text, 320)
    }
}

/// The second half alone.
pub(crate) mod text_patterns {
    pub(crate) fn run(room: &mut crate::Room<'_>) -> u64 {
        let text = room.take::<u8>(super::TEXT);
        super::written(text);
        super::patterns(text, 256)
    }
}
