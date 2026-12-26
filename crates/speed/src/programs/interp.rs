//! An interpreter's loop: a branch through a table for each instruction.

use crate::Room;

#[derive(Clone, Copy)]
enum Op {
    Set,
    Add,
    Subtract,
    Multiply,
    And,
    Xor,
    ShiftRight,
    Load,
    Store,
    IfNotZero,
    IfLess,
    Go,
    Copy,
    AddConstant,
    Halt,
    Remainder,
}

#[derive(Clone, Copy)]
struct Step {
    op: Op,
    a: u8,
    b: u8,
    c: u8,
    value: i32,
}

const fn step(op: Op, a: u8, b: u8, c: u8, value: i32) -> Step {
    Step { op, a, b, c, value }
}

const CODE: [Step; 20] = [
    // r0 is the sum, r1 the counter, r2 its end.
    step(Op::Set, 0, 0, 0, 0),
    step(Op::Set, 1, 0, 0, 1),
    step(Op::Set, 2, 0, 0, 600_000),
    step(Op::Multiply, 3, 1, 1, 0),
    step(Op::Xor, 3, 3, 0, 0),
    step(Op::ShiftRight, 4, 3, 0, 7),
    step(Op::Add, 0, 0, 4, 0),
    step(Op::And, 5, 1, 3, 0),
    step(Op::Store, 5, 1, 0, 3),
    step(Op::Load, 6, 3, 0, 1),
    step(Op::Add, 0, 0, 6, 0),
    step(Op::Copy, 7, 1, 0, 0),
    step(Op::Set, 8, 0, 0, 3),
    // Three rounds.
    step(Op::AddConstant, 8, 8, 0, -1),
    step(Op::ShiftRight, 7, 7, 0, 1),
    step(Op::Add, 0, 0, 7, 0),
    step(Op::IfNotZero, 8, 0, 0, -4),
    step(Op::AddConstant, 1, 1, 0, 1),
    step(Op::IfLess, 1, 2, 0, -16),
    step(Op::Halt, 0, 0, 0, 0),
];

#[inline(never)]
fn interpret(code: &[Step], memory: &mut [u64; 4096]) -> u64 {
    let mut r = [0u64; 16];
    let mut at = 0usize;
    loop {
        let Step { op, a, b, c, value } = code[at];
        at += 1;
        let [a, b, c] = [a, b, c].map(|register| usize::from(register) % 16);
        let constant = i64::from(value) as u64;
        match op {
            Op::Set => r[a] = constant,
            Op::Add => r[a] = r[b].wrapping_add(r[c]),
            Op::Subtract => r[a] = r[b].wrapping_sub(r[c]),
            Op::Multiply => r[a] = r[b].wrapping_mul(r[c]),
            Op::And => r[a] = r[b] & r[c],
            Op::Xor => r[a] = r[b] ^ r[c],
            Op::ShiftRight => r[a] = r[b] >> (constant & 63),
            Op::Load => r[a] = memory[r[b].wrapping_add(constant) as usize % 4096],
            Op::Store => memory[r[b].wrapping_add(constant) as usize % 4096] = r[a],
            Op::IfNotZero if r[a] != 0 => at = at.wrapping_add(constant as usize),
            Op::IfLess if r[a] < r[b] => at = at.wrapping_add(constant as usize),
            Op::IfNotZero | Op::IfLess => {}
            Op::Go => at = at.wrapping_add(constant as usize),
            Op::Copy => r[a] = r[b],
            Op::AddConstant => r[a] = r[b].wrapping_add(constant),
            Op::Remainder => r[a] = r[b].checked_rem(constant).unwrap_or(0),
            Op::Halt => return r[a],
        }
    }
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let Some(memory) = room.take(4096).as_mut_array() else {
        return 0;
    };
    let mut other = CODE;
    // The compiler can't know the program, and every operation is one it may meet.
    let code = core::hint::black_box(&mut other);
    (0..4).fold(0, |sum: u64, _| {
        sum.wrapping_mul(7).wrapping_add(interpret(code, memory))
    })
}

const _: [Step; 3] = [
    step(Op::Subtract, 0, 0, 0, 0),
    step(Op::Go, 0, 0, 0, 0),
    step(Op::Remainder, 0, 0, 0, 0),
];
