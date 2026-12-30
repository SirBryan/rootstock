//! What rows say, and the numbers of the most frequent of it.

use unit::{FlagsAt, HostFlags};

use super::frequent::FORMS;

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

/// Flags as 3 bits, or [`OTHER`] if these don't hold them.
pub(super) const fn state(flags: FlagsAt) -> u32 {
    /// By [`FlagsAt::number`].
    static STATES: [u8; 16] = {
        let mut states = [OTHER as u8; 16];
        let first = [
            FlagsAt::Saved,
            FlagsAt::Borrow,
            FlagsAt::Carry,
            FlagsAt::Logic,
            FlagsAt::FpCompare { swapped: false },
        ];
        let mut state = 0;
        while state < first.len() {
            states[first[state].number() as usize] = state as u8;
            state += 1;
        }
        states
    };
    let is_swapped = matches!(flags, FlagsAt::FpCompare { swapped: true });
    STATES[(flags.number() % 16) as usize] as u32 + is_swapped as u32
}

pub(super) const OTHER: u32 = 8;

/// The number of a form, by the bytes that [`Form::of`] reads, if it is one of the frequent ones, or [`super::RARE`].
#[inline]
pub(super) fn number(code: u32) -> u8 {
    let mut place = place(code);
    loop {
        let number = NUMBERS[place];
        let is_it = CODES[usize::from(number)] == code;
        // Nearly every form that has a number is at its own place, and one that has none finds nothing there.
        if is_it | (number == FREE) {
            return if is_it { number } else { super::RARE };
        }
        place = (place + 1) % NUMBERS.len();
    }
}

/// The form with this number, as [`Form::of`] reads it.
pub(super) fn code(number: u8) -> Option<[u8; 4]> {
    FORMS.get(usize::from(number)).copied()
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

/// The forms with a number, by it. The other numbers have one that means nothing.
static CODES: [u32; 256] = {
    let mut codes = [u32::MAX; 256];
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
