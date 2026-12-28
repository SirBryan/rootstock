//! Who does what, and what may not come of it.
//!
//! The names in brackets are those that the literature on litmus tests has.

use crate::ways::{
    ADD, ADD_16, BULK, LOAD_2, LOAD_4, LOAD_8, LOAD_16, LOAD_HALVES, LOAD_TWO_16, RR, RW, SAME,
    STORE_2, STORE_4, STORE_8, STORE_16, STORE_HALVES, STORE_TWO_16, W, W_IN_8, WR, WR_LOOSE, WW,
    ZERO,
};
use crate::{Part, Place, Round, Shape, Way};
use Place::{X, XHigh, Y, Z};

const fn part(ways: &'static [Way], first: Place, second: Place, values: [u64; 2]) -> Part {
    Part {
        first,
        second,
        values,
        ways,
    }
}

/// Two loads.
const fn loads(first: Place, second: Place) -> Part {
    part(RR, first, second, [0; 2])
}

/// Stores of ones and zeros at `X` by one vCPU, and loads by another, which may see nothing else.
const fn torn(name: &'static str, stores: &'static [Part; 2], offsets: &'static [u8]) -> Shape {
    Shape {
        name,
        parts: stores,
        offsets,
        is_it: |round| round.answers[1][0] != 0,
        allowed: false,
    }
}

const fn ones(ways: &'static [Way]) -> Part {
    part(ways, X, X, [u64::MAX, 0])
}

const fn forbidden(name: &'static str, parts: &'static [Part], is_it: fn(&Round) -> bool) -> Shape {
    Shape {
        name,
        parts,
        offsets: &[0],
        is_it,
        allowed: false,
    }
}

pub const SHAPES: &[Shape] = &[
    forbidden(
        "a message (MP)",
        &[part(WW, X, Y, [1, 1]), loads(Y, X)],
        |r| r.answers[1] == [1, 0],
    ),
    Shape {
        offsets: &[0, 40, 56],
        ..forbidden(
            "a message of 16 bytes, also over a line's end",
            &[part(BULK, X, Y, [1, 1]), loads(Y, XHigh)],
            |r| r.answers[1] == [1, 0],
        )
    },
    forbidden(
        "a zeroed block (MP)",
        &[part(ZERO, X, Y, [1, 0]), loads(Y, X)],
        |r| r.answers[1] == [2, 1],
    ),
    forbidden(
        "a store, then a load (SB)",
        &[part(WR, X, Y, [1, 0]), part(WR, Y, X, [1, 0])],
        |r| r.answers[0][0] == 0 && r.answers[1][0] == 0,
    ),
    Shape {
        allowed: true,
        ..forbidden(
            "a store, then a load that may pass it (SB)",
            &[part(WR_LOOSE, X, Y, [1, 0]), part(WR_LOOSE, Y, X, [1, 0])],
            |r| r.answers[0][0] == 0 && r.answers[1][0] == 0,
        )
    },
    forbidden(
        "a load, then a store (LB)",
        &[part(RW, X, Y, [1, 0]), part(RW, Y, X, [1, 0])],
        |r| r.answers[0][0] == 1 && r.answers[1][0] == 1,
    ),
    forbidden(
        "a message, then a store (S)",
        &[part(WW, X, Y, [2, 1]), part(RW, Y, X, [1, 0])],
        |r| r.answers[1][0] == 1 && r.x[0] == 2,
    ),
    forbidden(
        "two stores against a store and a load (R)",
        &[part(WW, X, Y, [1, 1]), part(WR, Y, X, [2, 0])],
        |r| r.answers[1][0] == 0 && r.y == 2,
    ),
    forbidden(
        "two stores against two (2+2W)",
        &[part(WW, X, Y, [1, 2]), part(WW, Y, X, [1, 2])],
        |r| r.x[0] == 1 && r.y == 1,
    ),
    forbidden(
        "a message passed on (WRC)",
        &[part(W, X, X, [1, 0]), part(RW, X, Y, [1, 0]), loads(Y, X)],
        |r| r.answers[1][0] == 1 && r.answers[2] == [1, 0],
    ),
    forbidden(
        "a message by way of another (ISA2)",
        &[part(WW, X, Y, [1, 1]), part(RW, Y, Z, [1, 0]), loads(Z, X)],
        |r| r.answers[1][0] == 1 && r.answers[2] == [1, 0],
    ),
    forbidden(
        "a store seen, against a store and a load (RWC)",
        &[part(W, X, X, [1, 0]), loads(X, Y), part(WR, Y, X, [1, 0])],
        |r| r.answers[1] == [1, 0] && r.answers[2][0] == 0,
    ),
    forbidden(
        "two stores seen in two orders (IRIW)",
        &[
            part(W, X, X, [1, 0]),
            part(W, Y, Y, [1, 0]),
            loads(X, Y),
            loads(Y, X),
        ],
        |r| r.answers[2] == [1, 0] && r.answers[3] == [1, 0],
    ),
    forbidden(
        "a store that goes away again (CoRR)",
        &[part(W_IN_8, X, X, [1, 0]), part(SAME, X, X, [0; 2])],
        |r| r.answers[1] == [1, 0],
    ),
    // The store is in memory at the end, or the addition is that found it.
    forbidden(
        "a store beside an addition",
        &[part(ADD, X, X, [0; 2]), part(W_IN_8, X, X, [4, 0])],
        |r| r.x[0] != 4 && (r.x[0], r.answers[0][0]) != (5, 4),
    ),
    forbidden(
        "a store of 16 bytes beside an addition",
        &[part(ADD, X, X, [0; 2]), part(W, X, X, [4, 0])],
        |r| r.x[0] != 4 && (r.x[0], r.answers[0][0]) != (5, 4),
    ),
    forbidden(
        "a store in the other half of an addition",
        &[part(ADD_16, X, X, [0; 2]), part(W_IN_8, XHigh, X, [4, 0])],
        |r| r.x[1] != 4 || r.x[0] > 1,
    ),
    torn(
        "2 bytes at once",
        &[ones(STORE_2), ones(LOAD_2)],
        &[0, 1, 3, 7, 13, 23, 55],
    ),
    torn(
        "4 bytes at once",
        &[ones(STORE_4), ones(LOAD_4)],
        &[0, 1, 3, 5, 6, 7, 10, 12, 23, 37, 54, 59],
    ),
    torn(
        "8 bytes at once",
        &[ones(STORE_8), ones(LOAD_8)],
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 20, 36, 39, 49, 52, 55],
    ),
    torn(
        "16 bytes at once",
        &[ones(STORE_16), ones(LOAD_16)],
        &[0, 16, 48, 112],
    ),
    torn(
        "each half of 16 bytes at once",
        &[ones(STORE_HALVES), ones(LOAD_HALVES)],
        // The last goes over the end of a page.
        &[0, 8, 24, 40, 56, 120],
    ),
    // As LSE2 has it. Without it only the halves of each register are promised, which the one before asks for.
    // ST1 and LD1 aren't among them: ARM promises each lane of theirs, and by hand they are done one by one.
    torn(
        "each 16 of 32 bytes at once",
        &[ones(STORE_TWO_16), ones(LOAD_TWO_16)],
        &[0, 16, 48, 112],
    ),
];
