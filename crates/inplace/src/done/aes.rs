//! Rounds of AES. Bytes are looked up in tables, so the time depends on the data, which that of a CPU
//! with instructions for it doesn't.

/// SubBytes and its inverse.
const BYTES: ([u8; 256], [u8; 256]) = {
    let (mut there, mut back) = ([0; 256], [0; 256]);
    // `p` goes through all but 0, as powers of 3, and `q` through what gives 1 with it.
    let (mut p, mut q) = (1_u8, 1_u8);
    loop {
        p ^= double(p);
        // Divided by 3.
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 9;
        }
        let mixed =
            q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        there[p as usize] = mixed;
        back[mixed as usize] = p;
        if p == 1 {
            break;
        }
    }
    there[0] = 0x63;
    back[0x63] = 0;
    (there, back)
};

const fn double(byte: u8) -> u8 {
    byte << 1 ^ if byte & 0x80 != 0 { 0x1b } else { 0 }
}

fn times(byte: u8, by: u8) -> u8 {
    let doubled = [
        byte,
        double(byte),
        double(double(byte)),
        double(double(double(byte))),
    ];
    let parts = (0..4).filter(|bit| by >> bit & 1 != 0);
    parts.fold(0, |sum, bit: usize| sum ^ doubled[bit])
}

/// `ShiftRows` and `SubBytes`.
pub(super) fn encrypt(state: u128) -> u128 {
    let from = state.to_le_bytes();
    let byte = |i: usize| BYTES.0[usize::from(from[(i + i % 4 * 4) % 16])];
    u128::from_le_bytes(core::array::from_fn(byte))
}

/// Their inverses.
pub(super) fn decrypt(state: u128) -> u128 {
    let from = state.to_le_bytes();
    let byte = |i: usize| BYTES.1[usize::from(from[(i + 16 - i % 4 * 4) % 16])];
    u128::from_le_bytes(core::array::from_fn(byte))
}

/// `MixColumns` with the first row of its matrix, or of its inverse.
pub(super) fn mix(state: u128, row: [u8; 4]) -> u128 {
    let from = state.to_le_bytes();
    let byte = |i: usize| {
        let (column, line) = (i / 4 * 4, i % 4);
        (0..4).fold(0, |sum, k| {
            sum ^ times(from[column + (line + k) % 4], row[k])
        })
    };
    u128::from_le_bytes(core::array::from_fn(byte))
}
