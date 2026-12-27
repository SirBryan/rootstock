//! What rows say, and the numbers of the most frequent of it.

use unit::{FlagsAt, HostFlags};

/// All that a row says beside where it and its word are, and which other map it has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Form {
    /// The host bytes up to the next row.
    pub(super) own: u8,
    /// [`super::NEVER`] for `u16::MAX`.
    pub(super) commit: u8,
    pub(super) len: u8,
    pub(super) flags: FlagsAt,
    pub(super) map: MapIs,
    pub(super) word: WordIs,
    /// `Row::enter` is not what it is for most rows like this one: [`enters`].
    pub(super) is_odd: bool,
}

/// Whether most rows like this one can be entered: those that begin an instruction, of which a part can be done again.
pub(super) const fn enters(commit: u16, is_again: bool) -> bool {
    commit != 0 && !is_again
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum MapIs {
    /// That of the row before.
    Same,
    Plan,
    /// Its number follows.
    Other,
}

/// The first word, counted from the one behind the row before.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum WordIs {
    Next,
    /// The one before that: mostly a second piece of the same instruction's code.
    Again,
    /// So far away as the byte says that follows.
    Near,
    /// It follows, in 2 bytes.
    Far,
}

impl Form {
    /// From 4 bytes: `own`, `commit`, `len`, and then from the lowest bit on 3 of [`state`], 2 of `map`, 2 of `word` and
    /// `is_odd`.
    pub(super) const fn of([own, commit, len, state]: [u8; 4]) -> Option<Form> {
        Some(Form {
            own,
            commit,
            len,
            flags: match state & 7 {
                0 => FlagsAt::Saved,
                1 => FlagsAt::Borrow,
                2 => FlagsAt::Carry,
                3 => FlagsAt::Logic,
                4 => FlagsAt::FpCompare { swapped: false },
                5 => FlagsAt::FpCompare { swapped: true },
                _ => return None,
            },
            map: match state >> 3 & 3 {
                0 => MapIs::Same,
                1 => MapIs::Plan,
                2 => MapIs::Other,
                _ => return None,
            },
            word: match state >> 5 & 3 {
                0 => WordIs::Next,
                1 => WordIs::Again,
                2 => WordIs::Near,
                _ => WordIs::Far,
            },
            is_odd: state >> 7 != 0,
        })
    }

    pub(super) fn with(number: u8) -> Option<Form> {
        *DECODED.get(usize::from(number))?
    }
}

/// Flags as 3 bits. `None`: these don't hold them.
pub(super) const fn state(flags: FlagsAt) -> Option<u32> {
    Some(match flags {
        FlagsAt::Saved => 0,
        FlagsAt::Borrow => 1,
        FlagsAt::Carry => 2,
        FlagsAt::Logic => 3,
        FlagsAt::FpCompare { swapped: false } => 4,
        FlagsAt::FpCompare { swapped: true } => 5,
        FlagsAt::Of { .. } | FlagsAt::Chain { .. } | FlagsAt::Word => return None,
        FlagsAt::SavedAnd(_) => return None,
    })
}

/// The number of a form, by the bytes that [`Form::of`] reads, if it is one of the frequent ones.
pub(super) fn number(code: u32) -> Option<u8> {
    let mut place = place(code);
    loop {
        let number = NUMBERS[place];
        if CODES.get(usize::from(number))? == &code {
            return Some(number);
        }
        place = (place + 1) % NUMBERS.len();
    }
}

/// How a row leads on to the next one.
#[derive(Clone, Copy)]
pub(super) struct Step {
    pub(super) own: u8,
    /// So many words on.
    pub(super) word: u8,
    /// The bits of the map that stay.
    pub(super) map: u16,
    /// Nothing else is in the row than its number. If not, the rest means nothing.
    pub(super) is_plain: bool,
}

/// That of a row by its first byte.
pub(super) fn step(number: u8) -> Step {
    static STEPS: [Step; 256] = {
        let mut steps = [Step {
            own: 0,
            word: 0,
            map: 0,
            is_plain: false,
        }; 256];
        let mut n = 0;
        while n < COUNT {
            if let Some(form) = DECODED[n] {
                let again = matches!(form.word, WordIs::Again) as u8;
                steps[n] = Step {
                    own: form.own,
                    word: form.len.saturating_sub(again),
                    map: if matches!(form.map, MapIs::Same) {
                        u16::MAX
                    } else {
                        0
                    },
                    is_plain: matches!(form.map, MapIs::Same | MapIs::Plan)
                        && matches!(form.word, WordIs::Next | WordIs::Again)
                        && form.len >= again,
                };
            }
            n += 1;
        }
        steps
    };
    STEPS[usize::from(number)]
}

/// How many forms have a number.
const COUNT: usize = FORMS.len();

/// The forms with a number, by it.
static CODES: [u32; COUNT] = {
    let mut codes = [0; COUNT];
    let mut n = 0;
    while n < COUNT {
        codes[n] = u32::from_le_bytes(FORMS[n]);
        n += 1;
    }
    codes
};

static DECODED: [Option<Form>; COUNT] = {
    let mut all = [None; COUNT];
    let mut n = 0;
    while n < COUNT {
        all[n] = Form::of(FORMS[n]);
        assert!(all[n].is_some(), "a form that means nothing");
        n += 1;
    }
    all
};

/// The number of each form at its [`place`], or at the next one that was free. [`FREE`] ends a search.
static NUMBERS: [u8; 1024] = {
    let mut numbers = [FREE; 1024];
    let mut n = 0;
    while n < COUNT {
        let mut at = place(CODES[n]);
        while numbers[at] != FREE {
            assert!(
                CODES[numbers[at] as usize] != CODES[n],
                "a form has two numbers"
            );
            at = (at + 1) % numbers.len();
        }
        numbers[at] = n as u8;
        n += 1;
    }
    numbers
};
const FREE: u8 = u8::MAX;
const _: () = assert!(COUNT <= super::RARE as usize);

const fn place(code: u32) -> usize {
    (code.wrapping_mul(0x9e37_79b1) >> 22) as usize
}

/// The most frequent first, each as [`Form::of`] reads it: counted over 2 million rows of a start of macOS 26, of which
/// they are 97 %. What is not here takes 4 bytes more, so it need not be exact: it is worth another count once a row takes more
/// than 1.6 bytes.
#[rustfmt::skip]
const FORMS: [[u8; 4]; 240] = [
    [5, 0, 1, 32], [4, 4, 1, 0], [3, 3, 1, 0], [4, 255, 1, 0], [8, 8, 1, 0], [5, 5, 1, 0], [7, 7, 1, 0], [10, 10, 2, 0],
    [19, 14, 1, 0], [5, 255, 1, 0], [10, 10, 1, 0], [8, 255, 1, 0], [10, 1, 1, 1], [5, 255, 1, 40], [12, 8, 1, 0], [11, 11, 1, 0],
    [20, 15, 1, 0], [9, 255, 1, 0], [6, 6, 1, 0], [6, 255, 1, 1], [6, 255, 1, 32], [7, 7, 1, 16], [4, 255, 1, 80], [5, 255, 1, 48],
    [12, 255, 1, 0], [22, 17, 1, 0], [3, 255, 1, 0], [4, 4, 1, 16], [21, 16, 1, 0], [3, 3, 1, 16], [19, 14, 1, 40], [12, 12, 1, 0],
    [8, 4, 1, 0], [22, 17, 1, 40], [20, 15, 1, 40], [11, 8, 1, 0], [9, 9, 1, 0], [21, 16, 1, 40], [4, 255, 1, 16], [8, 255, 1, 80],
    [10, 1, 1, 81], [10, 255, 1, 0], [23, 18, 1, 40], [4, 4, 1, 48], [14, 14, 2, 0], [4, 4, 1, 64], [12, 255, 1, 40], [4, 255, 1, 32],
    [8, 8, 1, 16], [3, 3, 1, 48], [7, 255, 1, 0], [11, 255, 1, 0], [4, 4, 1, 1], [49, 0, 1, 64], [16, 8, 1, 0], [15, 15, 1, 0],
    [18, 6, 1, 16], [4, 255, 1, 64], [14, 14, 1, 0], [14, 7, 1, 0], [8, 255, 1, 16], [8, 255, 1, 32], [103, 255, 1, 0], [16, 12, 1, 0],
    [18, 6, 1, 0], [14, 14, 2, 64], [4, 255, 1, 48], [10, 10, 1, 16], [8, 8, 1, 1], [10, 10, 1, 64], [5, 255, 1, 32], [9, 255, 1, 16],
    [7, 3, 1, 0], [3, 3, 1, 64], [8, 255, 1, 40], [7, 0, 1, 32], [90, 255, 1, 40], [4, 255, 2, 0], [12, 255, 1, 80], [11, 8, 1, 64],
    [11, 255, 1, 16], [15, 7, 1, 0], [7, 7, 1, 48], [9, 9, 1, 16], [13, 255, 1, 0], [12, 255, 1, 32], [3, 3, 1, 1], [5, 5, 1, 16],
    [18, 14, 1, 0], [5, 255, 1, 49], [7, 7, 1, 1], [18, 11, 1, 0], [5, 5, 1, 1], [52, 255, 1, 64], [12, 4, 1, 64], [20, 15, 1, 8],
    [7, 7, 1, 64], [6, 255, 1, 40], [11, 11, 1, 16], [10, 1, 1, 65], [8, 8, 1, 48], [6, 6, 1, 1], [3, 255, 1, 16], [22, 18, 1, 0],
    [16, 8, 1, 64], [17, 14, 1, 0], [4, 255, 1, 81], [6, 6, 2, 0], [22, 11, 1, 0], [8, 4, 1, 48], [4, 255, 1, 1], [8, 255, 1, 48],
    [8, 8, 1, 64], [6, 3, 1, 0], [10, 10, 2, 64], [10, 10, 2, 16], [6, 6, 1, 16], [4, 255, 1, 40], [34, 34, 1, 80], [49, 0, 1, 72],
    [5, 5, 1, 48], [19, 14, 1, 8], [10, 0, 1, 33], [11, 11, 1, 1], [13, 13, 1, 0], [10, 255, 1, 16], [10, 10, 1, 1], [21, 16, 1, 8],
    [8, 4, 1, 64], [10, 10, 4, 0], [22, 17, 1, 8], [10, 10, 2, 1], [19, 11, 1, 0], [8, 255, 1, 64], [12, 4, 1, 0], [6, 255, 1, 0],
    [7, 255, 1, 8], [11, 1, 1, 3], [9, 9, 1, 1], [8, 4, 1, 16], [5, 255, 1, 8], [6, 255, 1, 3], [8, 255, 2, 0], [9, 255, 1, 32],
    [6, 6, 1, 64], [5, 255, 1, 16], [20, 15, 1, 72], [13, 255, 1, 16], [16, 16, 1, 0], [7, 255, 1, 40], [10, 10, 1, 40], [3, 3, 1, 80],
    [8, 8, 2, 0], [4, 255, 1, 72], [8, 8, 1, 80], [4, 4, 1, 80], [22, 17, 1, 72], [5, 0, 1, 48], [12, 12, 1, 1], [15, 15, 1, 64],
    [12, 255, 1, 64], [3, 3, 1, 40], [7, 3, 1, 16], [10, 1, 1, 49], [7, 3, 1, 1], [8, 255, 1, 8], [20, 8, 1, 64], [19, 14, 1, 72],
    [6, 255, 1, 8], [4, 4, 1, 40], [7, 255, 1, 16], [3, 255, 1, 48], [5, 5, 1, 64], [11, 11, 1, 48], [18, 18, 1, 0], [4, 255, 1, 49],
    [21, 16, 1, 72], [9, 255, 1, 48], [5, 255, 1, 41], [19, 255, 1, 0], [20, 20, 1, 0], [16, 10, 2, 1], [16, 255, 1, 0], [5, 5, 2, 0],
    [7, 4, 1, 0], [8, 8, 1, 40], [52, 255, 1, 72], [12, 6, 2, 1], [12, 8, 1, 16], [8, 255, 1, 81], [10, 255, 1, 32], [12, 8, 1, 48],
    [12, 255, 1, 48], [12, 12, 1, 16], [17, 17, 1, 0], [8, 255, 1, 1], [7, 3, 1, 48], [12, 4, 1, 48], [14, 14, 1, 16], [15, 12, 1, 0],
    [6, 6, 1, 48], [16, 12, 1, 16], [12, 8, 1, 1], [14, 14, 2, 16], [8, 8, 1, 8], [14, 14, 2, 1], [4, 4, 1, 8], [5, 255, 1, 64],
    [11, 11, 1, 64], [10, 10, 1, 48], [4, 4, 1, 3], [10, 3, 1, 0], [19, 19, 1, 0], [21, 21, 1, 0], [8, 4, 1, 1], [5, 255, 1, 72],
    [4, 255, 2, 16], [16, 3, 1, 0], [14, 7, 1, 48], [5, 5, 1, 40], [3, 3, 1, 8], [8, 4, 1, 80], [8, 255, 1, 49], [10, 10, 2, 40],
    [11, 7, 1, 0], [53, 255, 1, 40], [15, 255, 1, 0], [12, 255, 1, 16], [10, 1, 2, 1], [112, 255, 1, 32], [14, 14, 1, 1], [20, 255, 1, 0],
    [12, 8, 1, 40], [9, 9, 1, 48], [11, 1, 1, 83], [4, 255, 1, 65], [13, 13, 1, 1], [8, 0, 1, 32], [8, 8, 1, 3], [14, 255, 1, 0],
];

/// Flags as two bytes, all there are.
pub(super) const fn flags_code(flags: FlagsAt) -> (u8, u8) {
    match flags {
        FlagsAt::Saved => (0, 0),
        FlagsAt::Borrow => (1, 0),
        FlagsAt::Carry => (2, 0),
        FlagsAt::Logic => (3, 0),
        FlagsAt::FpCompare { swapped } => (4, swapped as u8),
        FlagsAt::SavedAnd(HostFlags(flags)) => (5, flags),
        // None of a quick unit's rows.
        FlagsAt::Of { .. } | FlagsAt::Chain { .. } | FlagsAt::Word => (6, 0),
    }
}

pub(super) const fn flags_of(tag: u8, value: u8) -> Option<FlagsAt> {
    Some(match (tag, value) {
        (0, 0) => FlagsAt::Saved,
        (1, 0) => FlagsAt::Borrow,
        (2, 0) => FlagsAt::Carry,
        (3, 0) => FlagsAt::Logic,
        (4, 0 | 1) => FlagsAt::FpCompare {
            swapped: value == 1,
        },
        (5, flags) => FlagsAt::SavedAnd(HostFlags(flags)),
        _ => return None,
    })
}
