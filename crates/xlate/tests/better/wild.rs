//! Programs with what those of `better.rs` leave out: registers that are ZR, addresses that are not aligned or overlap, new bases,
//! exclusives, all atomics, chains of comparisons, and ways that other registers led to.

use super::*;
use a64::{Flow, decode};

use a64_tests::compare::in_all_ways;

const B: u32 = 1 << 22;

fn reg(random: &mut Random, pool: &Pool) -> u32 {
    if random.one_in(9) {
        31
    } else {
        random.of(&pool.0)
    }
}

/// Few registers and few values, so that sums are made of sums and die at once.
fn one(random: &mut Random, pool: &Pool, words: &mut Vec<u32>) {
    let mut r = || reg(random, pool);
    let (mut d, n, m, a) = (r(), r(), r(), r());
    if random.one_in(3) && n != 31 {
        d = n;
    }
    let real = random.of(&pool.0);
    let other = random.of(&pool.0);
    let sf = random.below(2) << 31;
    let three = m << 16 | n << 5 | d;
    let base = random.of(&[0, 0, 1, 1, 29, 31]) << 5;
    let moving = random.of(&[0, 1]) << 5;
    let cond = random.below(16) << 12;
    let amount = random.below(if sf == 0 { 32 } else { 64 }) << 10;
    let small = random.of(&[1, 2, 4, 8, 8, 16, 0x20, 0xfff]) << 10;
    let imm9 = random.of(&[0u32, 1, 4, 7, 8, 8, 16, 0x1f8, 0x1fc, 0x1ff, 0x1f0]) << 12;
    let (low, literal) = (random.of(&[0u32, 1]), random.below(8) << 5);
    let word = match random.below(64) {
        0..8 => 0x1100_0000 | sf | random.below(2) << 30 | small | n << 5 | real,
        8 | 9 => 0x3100_0000 | sf | random.below(2) << 30 | small | n << 5 | d,
        10 => 0xaa00_03e0 & !(1 << 31) | sf | m << 16 | real,
        11 => {
            0x0b00_0000
                | sf
                | random.below(4) << 29
                | random.below(3) << 22
                | (amount * random.below(2))
                | three
        }
        12 => {
            let s = random.below(2) << 29;
            let d = if s == 0 { real } else { d };
            0x0b20_0000
                | sf
                | random.below(2) << 30
                | s
                | random.below(8) << 13
                | random.below(5) << 10
                | m << 16
                | n << 5
                | d
        }
        13..15 => {
            0x0a00_0000
                | sf
                | random.below(4) << 29
                | random.below(8) << 21
                | (amount * random.below(2))
                | three
        }
        15 => {
            0x1200_0000
                | sf
                | random.below(4) << 29
                | sf >> 9
                | random.below(32) << 16
                | random.below(31) << 10
                | n << 5
                | real
        }
        16..19 => {
            let op = random.below(6);
            let op = if sf == 0 && op == 3 { 2 } else { op };
            0x5ac0_0000 | sf | op << 10 | n << 5 | d
        }
        19 | 20 => {
            let most = if sf == 0 { 32 } else { 64 };
            0x1300_0000
                | sf
                | sf >> 9
                | random.below(3) << 29
                | random.below(most) << 16
                | random.below(most) << 10
                | n << 5
                | d
        }
        21 => {
            0x1380_0000
                | sf
                | sf >> 9
                | random.of(&[n, m]) << 16
                | (amount * random.below(2))
                | n << 5
                | d
        }
        22..25 => 0x1a80_0000 | sf | random.below(2) << 30 | random.below(2) << 10 | cond | three,
        25 => 0x1ac0_2000 | sf | random.below(4) << 10 | three,
        26 => 0x1b00_0000 | sf | random.below(2) << 15 | a << 10 | three,
        27 => random.of(&[0x9b20_0000, 0x9ba0_0000]) | random.below(2) << 15 | a << 10 | three,
        28 | 29 => 0x1a00_0000 | sf | random.below(4) << 29 | three,
        30..34 => {
            // LDR, STR and their unscaled forms.
            let (size, kind) = random.of(&[
                (0, 0),
                (0, 1),
                (0, 2),
                (0, 3),
                (1, 0),
                (1, 1),
                (1, 2),
                (1, 3),
                (2, 0),
                (2, 1),
                (2, 2),
                (3, 0),
                (3, 1),
            ]);
            0x3800_0000 | size << 30 | kind << 22 | imm9 | base | d
        }
        34..37 => {
            let imm9 = random.of(&[0u32, 8, 8, 16, 0x1f8, 0x1f0, 4, 0x1fc]) << 12;
            let mode = random.of(&[0x400, 0xc00]);
            random.of(&[
                0xf800_0000,
                0xf840_0000,
                0xb800_0000,
                0xb840_0000,
                0x3880_0000,
            ]) | mode
                | imm9
                | moving
                | d
        }
        37 | 38 => {
            words.push(0x9240_0c00 | n << 5 | real); // and real, n, #15
            if random.one_in(3) {
                words.push(0xd100_2000 | real << 5 | real); // sub real, real, #8
            }
            let (size, kind) = random.of(&[
                (0, 0),
                (0, 1),
                (1, 1),
                (2, 0),
                (2, 1),
                (2, 2),
                (3, 0),
                (3, 1),
            ]);
            let how = random.of(&[2, 3, 6, 7]) << 13 | random.below(2) << 12;
            0x3820_0800
                | size << 30
                | kind << 22
                | real << 16
                | how
                | random.of(&[0, 1]) << 5
                | other
        }
        39..43 => {
            // Pairs, also with a new base.
            let kind = random.of(&[
                0xa800_0000,
                0xa840_0000,
                0x2800_0000,
                0x2840_0000,
                0x6840_0000,
            ]);
            let mode = random.of(&[2, 2, 1, 3]) << 23;
            let far = random.of(&[0u32, 1, 2, 0x7f, 0x7e]) << 15;
            let base = if mode == 2 << 23 { base } else { moving };
            if kind & B != 0 && a == d {
                return;
            }
            kind | mode | far | a << 10 | base | d
        }
        43..46 => {
            let op = random.of(&[0, 1, 2, 3, 4, 5, 6, 7, 8]) << 12;
            0x3820_0000
                | random.below(4) << 30
                | random.below(4) << 22
                | m << 16
                | op
                | random.of(&[0, 1]) << 5
                | d
        }
        46 | 47 => {
            0x08a0_7c00
                | random.below(4) << 30
                | random.below(2) << 22
                | random.below(2) << 15
                | m << 16
                | random.of(&[0, 1]) << 5
                | d
        }
        48 => {
            0x0820_7c00
                | random.below(2) << 30
                | random.of(&[4, 6, 8, 20]) << 16
                | random.of(&[4, 10, 12, 22])
                | random.of(&[0, 1]) << 5
        }
        49 => {
            let size = random.below(4) << 30;
            words.push(0x085f_7c00 | size | random.below(2) << 15 | base | real);
            if random.one_in(2) {
                words.push(0x9100_0400 | real << 5 | real);
            }
            if other == real {
                return;
            }
            0x0800_7c00 | size | other << 16 | base | real
        }
        50 => {
            let size = random.below(4) << 30;
            random.of(&[0x089f_fc00, 0x08df_fc00, 0x38bf_c000]) | size | base | d
        }
        51 => random.of(&[
            0xd503_3bbf,
            0xd503_39bf,
            0xd503_3abf,
            0xd503_3fdf,
            0xd503_245f,
        ]),
        52 => random.of(&[
            0xd53b_4200 | real,
            0xd500_401f,
            0xd53b_4420 | real,
            0xd53b_4400 | real,
            0xd53b_00e0 | real,
        ]),
        53 => {
            random.of(&[0x1000_0000, 0x9000_0000])
                | random.below(4) << 29
                | random.below(8) << 5
                | real
        }
        54 => {
            let wide = random.below(if sf == 0 { 2 } else { 4 }) << 21;
            0x1280_0000
                | sf
                | random.of(&[0, 2, 3]) << 29
                | wide
                | random.of(&[0, 1, 0xffff, 0x8000]) << 5
                | d
        }
        55 => random.of(&[
            0xdac1_47e0 | real,
            0xdac1_43e0 | real,
            0x9ac0_3000 | three,
            0xdac1_0000 | n << 5 | real,
            0xdac1_1800 | n << 5 | real,
            0xf980_0000 | base,
            0x5800_0000 | literal | d,
            0x1800_0000 | literal | d,
            0x9800_0000 | literal | d,
            0xd50b_7420 | low,
        ]),
        56 | 57 => {
            // A comparison of numbers, and who goes by it.
            let mut f = || random.of(&[0, 1, 2, 3, 8, 14]);
            let [fd, fn_, fm] = [f(), f(), f()];
            let kind = random.below(2) << 22;
            words.push(0x1e20_2000 | kind | fm << 16 | fn_ << 5 | random.of(&[0, 0, 8, 16]));
            if random.one_in(2) {
                let (x, y) = if random.one_in(2) {
                    (fn_, fm)
                } else {
                    (fm, fn_)
                };
                words.push(0x1e20_0c00 | kind | y << 16 | cond | x << 5 | fd);
                if random.one_in(2) {
                    words.push(0x7100_001f | random.of(&pool.0) << 5);
                }
                return;
            }
            0x1a9f_07e0 | sf | cond | real
        }
        58 => {
            let mut f = || random.of(&[0, 1, 2, 3]);
            let [fd, fn_, fm] = [f(), f(), f()];
            words.push(0x1e60_0400 | fm << 16 | cond & 0xe000 | fn_ << 5 | random.below(16));
            0x1e60_0c00 | fm << 16 | cond | fn_ << 5 | fd
        }
        59 => {
            // Vectors, also with a new base.
            let vector = random.of(&[0, 1, 2, 3, 8, 14]);
            let kind = random.of(&[
                0x3c80_0000,
                0x3cc0_0000,
                0xfc00_0000,
                0xfc40_0000,
                0x3c40_0000,
                0xbc00_0000,
                0x7c40_0000,
            ]);
            let (mode, base) = random.of(&[(0, base), (0x400, moving), (0xc00, moving)]);
            kind | imm9 | mode | base | vector
        }
        60 => {
            let vector = random.of(&[0, 2, 8]);
            let kind = random.of(&[
                0xac00_0000,
                0xac40_0000,
                0x6c00_0000,
                0x6c40_0000,
                0x2c40_0000,
            ]);
            let (mode, base) = random.of(&[(2, base), (1, moving), (3, moving)]);
            kind | mode << 23
                | random.of(&[0u32, 1, 0x7f]) << 15
                | (vector + 1) << 10
                | base
                | vector
        }
        61 => {
            random.of(&[0x4e28_4800, 0x4e28_6800, 0x4e28_5800, 0x4e28_7800])
                | random.of(&[0, 1, 2]) << 5
                | random.of(&[0, 1, 2])
        }
        62 => random.of(&[
            0x9100_2000 | low << 5 | 1, // add x1, x0 or x1, #8
            0xd100_2000 | low << 5,     // sub x0, x0 or x1, #8
            0x9100_03e1,                // mov x1, sp
            0x9100_03fd,                // mov x29, sp
            0x9100_401d,                // add x29, x0, #16
            0x9100_1021,                // add x1, x1, #4
        ]),
        _ => {
            some(random, pool, words);
            return;
        }
    };
    words.push(word);
}

fn chain(random: &mut Random, pool: &Pool, words: &mut Vec<u32>) {
    let [n, m, d] = [(); 3].map(|()| reg(random, pool));
    if random.one_in(2) && n != 31 {
        words.push(0x9240_0400 | n << 5 | n);
    }
    let sf = random.below(2) << 31;
    words.push(match random.below(6) {
        0 => 0x6b00_001f | sf | m << 16 | n << 5,
        1 => 0x3100_001f | sf | random.below(4) << 10 | n << 5,
        2 => 0x6a00_001f | sf | m << 16 | n << 5,
        3 => 0x2b00_0000 | sf | m << 16 | n << 5 | d,
        4 => 0x3a00_0000 | sf | random.below(2) << 30 | m << 16 | n << 5 | d,
        _ => 0x7100_001f | sf | random.below(4) << 10 | n << 5,
    });
    for _ in 0..1 + random.below(4) {
        let (n, m) = (reg(random, pool), reg(random, pool));
        let (sf, sub) = (random.below(2) << 31, random.below(4).min(1) << 30);
        let with = if random.one_in(2) {
            1 << 11 | random.of(&[0, 1, 2, 31]) << 16
        } else {
            m << 16
        };
        words.push(
            0x3a40_0000 | sf | sub | with | n << 5 | random.below(16) << 12 | random.below(16),
        );
        if random.one_in(5) {
            one(random, pool, words);
        }
    }
    match random.below(5) {
        0 => words.push(
            0x9a80_0000
                | random.below(16) << 12
                | random.below(2) << 30
                | random.below(2) << 10
                | m << 16
                | n << 5
                | d,
        ),
        1 => words.push(0xd53b_4200 | random.of(&pool.0)),
        2 => words.push(0x9a00_0000 | random.below(4) << 29 | m << 16 | n << 5 | d),
        _ => {}
    }
}

fn wild_body(random: &mut Random, pool: &Pool, count: u32, words: &mut Vec<u32>) {
    for _ in 0..count {
        if random.one_in(10) {
            chain(random, pool, words);
        }
        if random.one_in(5) {
            let mut over = Vec::new();
            for _ in 0..1 + random.below(3) {
                one(random, pool, &mut over);
            }
            let far = (over.len() as u32 + 1) << 5;
            let t = reg(random, pool);
            let bit = random.of(&[0, 1, 2, 7, 31, 32, 33, 47, 63]);
            words.push(match random.below(3) {
                0 => {
                    0x3600_0000
                        | random.below(2) << 24
                        | (bit & 31) << 19
                        | (bit >> 5) << 31
                        | far
                        | t
                }
                1 => 0x3400_0000 | random.below(2) << 31 | random.below(2) << 24 | far | t,
                _ => 0x5400_0000 | far | random.below(16),
            });
            words.extend(over);
        }
        one(random, pool, words);
    }
}

/// Whether a program's loop begins with a jump, and its second version too.
fn jumps_first(number: u32) -> bool {
    number % 5 < 2
}

/// A jump through a register to one of three places, by how many turns are left.
fn jump(random: &mut Random, pool: &Pool, words: &mut Vec<u32>) {
    let start = words.len();
    words.extend([
        0x1000_0010, // adr x16, the first
        0x1000_0011, // adr x17, the second
        0xf240_005f, // tst x2, #1
        0x9a91_1210, // csel x16, x16, x17, ne
        0x1000_0011, // adr x17, the third
        0xf27f_005f, // tst x2, #2
        0x9a91_1210,
        random.of(&[0xd61f_0200, 0xd61f_0200, 0xd65f_0200]), // br x16, ret x16
    ]);
    for at in [0, 1, 4] {
        words[start + at] |= ((words.len() - start - at) as u32) << 5;
        let some = random.below(4);
        wild_body(random, pool, some, words);
    }
}

fn wild_program(number: u32) -> Case {
    let random = &mut Random::new(number ^ 0x5bd1_e995);
    let mut general: Vec<u32> = (4..16).chain(19..29).collect();
    let count = 2 + random.below(14);
    let pool = (0..count).map(|_| general.swap_remove(random.below(general.len() as u32) as usize));
    let pool = Pool(pool.collect());
    let mut words = vec![0xd280_0002 | (3 + random.below(6)) << 5];
    let mut calls: Vec<(usize, usize)> = Vec::new();
    let head = words.len();
    if jumps_first(number) {
        jump(random, &pool, &mut words);
    }
    for _ in 0..1 + random.below(3) {
        let some = random.below(12);
        wild_body(random, &pool, some, &mut words);
        if random.one_in(if jumps_first(number) { 3 } else { 9 }) {
            // msr tpidr_el0: a region has no such thing, so a loop with it is none, and a way ends there.
            words.push(0xd51b_d040 | random.of(&pool.0));
        }
        match random.below(7) {
            6 => jump(random, &pool, &mut words),
            0 | 1 => {
                calls.push((words.len(), random.below(3) as usize));
                words.push(0x9400_0000);
            }
            2 => {
                for register in [16, 17] {
                    calls.push((words.len(), random.below(3) as usize));
                    words.push(0x1000_0000 | register);
                }
                words.push(0xf240_0000 | random.of(&pool.0) << 5 | 31);
                words.push(0x9a91_1210);
                words.push(random.of(&[0xd63f_0200, 0xd73f_0a11])); // blr, blraa
            }
            3 => {
                words.push(0xd280_0003 | (1 + random.below(3)) << 5);
                let start = words.len();
                let some = 1 + random.below(5);
                wild_body(random, &pool, some, &mut words);
                words.push(0xf100_0463);
                words.push(back(0x5400_0001, words.len(), start));
            }
            _ => {}
        }
    }
    if random.below(3) == 0 {
        words.push(0xd100_0442);
        words.push(back(0xb500_0002, words.len(), head));
    } else {
        words.push(0xf100_0442);
        words.push(back(0x5400_0001, words.len(), head));
    }
    let end = words.len();
    words.push(0);
    let mut functions = Vec::new();
    for _ in 0..3 {
        functions.push(words.len());
        let some = random.below(8);
        match random.below(4) {
            0 | 1 => {
                words.extend([PUSH, FRAME]);
                wild_body(random, &pool, some, &mut words);
                words.push(POP);
            }
            2 => {
                words.push(0xd100_83ff); // sub sp, sp, #32
                wild_body(random, &pool, some, &mut words);
                words.push(0x9100_83ff);
            }
            _ => wild_body(random, &pool, some, &mut words),
        }
        words.push(random.of(&[RET, RET, 0xd65f_0fff])); // retab
    }
    for (at, function) in calls {
        let far = (functions[function] - at) as u32;
        words[at] |= if words[at] >> 24 == 0x94 {
            far
        } else {
            far << 5
        };
    }
    words.resize(words.len().max(120), NOP);
    words[end] = 0x1400_0000 | (words.len() - end) as u32;
    let mut state = State {
        x: std::array::from_fn(|_| {
            let x = random.next();
            match random.below(8) {
                0..3 => x % 64,
                3 => (x % 5).wrapping_sub(2),
                4 => u64::from(x as u32),
                _ => x,
            }
        }),
        sp: WINDOW_AT + 0x2000 + 16 * u64::from(random.below(4)),
        pc: CODE_AT,
        nzcv: random.below(16) << 28,
        v: std::array::from_fn(|_| u128::from(random.next()) << 64 | u128::from(random.next())),
        fpcr: 0,
        fpsr: 0,
    };
    for v in &mut state.v[..4] {
        if random.one_in(2) {
            let f = |random: &mut Random| {
                random
                    .of(&[0.0f64, 1.0, -1.0, 2.5, f64::NAN, 1.0])
                    .to_bits()
            };
            *v = u128::from(f(random)) << 64 | u128::from(f(random));
        }
    }
    let near = WINDOW_AT + 0x1000 + 8 * u64::from(random.below(100));
    (state.x[0], state.x[1]) = (near, near + 8 * u64::from(random.below(5)));
    state.x[29] = random.of(&[near, near + 8, state.sp]);
    if random.one_in(8) {
        state.x[1] = state.sp;
    }
    if random.one_in(5) {
        state.x[0] += u64::from(random.below(16));
    }
    if random.one_in(8) {
        // At the end of a page, and of the window.
        state.x[1] =
            WINDOW_AT + random.of(&[0x1000, 0x2000, 0x3000, 0x4000]) - u64::from(random.below(40));
    }
    let mut memory = Box::new([0; WINDOW_BYTES]);
    memory.fill_with(|| random.next() as u8);
    Case {
        words,
        state,
        memory,
    }
}

/// The words that ran from some state on.
fn path_of(tester: &mut Tester<Twice>, wish: &Rc<RefCell<Wish>>, case: &Case) -> Option<Vec<u16>> {
    wish.borrow_mut().path.clear();
    let (mut at, mut memory) = (case.state, case.memory.clone());
    let mut path = Vec::new();
    while path.len() < 6000 {
        let Some(&word) = case.words.get((at.pc.wrapping_sub(CODE_AT) / 4) as usize) else {
            break;
        };
        path.push(((at.pc - CODE_AT) / 4) as u16);
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut memory,
        };
        if tester.run(&[word], &mut at, &mut window) != Outcome::Done {
            break;
        }
    }
    Some(path)
}

fn wrong(
    tester: &mut Tester<Twice>,
    wish: &Rc<RefCell<Wish>>,
    case: &Case,
    number: u32,
) -> Option<String> {
    let made = wish.borrow().made;
    *wish.borrow_mut() = Wish {
        made,
        ..Wish::default()
    };
    let mut other = case.clone();
    if number % 3 == 1 {
        // The way that others took.
        let random = &mut Random::new(number);
        for x in &mut other.state.x[4..29] {
            if random.one_in(2) {
                *x = random.next() % 64;
            }
        }
        other.state.v[..4].rotate_left(1);
    }
    let path = path_of(tester, wish, &other)?;
    let mut times = BTreeMap::new();
    path.iter()
        .for_each(|&word| *times.entry(word).or_insert(0) += 1);
    times.retain(|_, times| *times > 2);
    let mut heads: Vec<u16> = times.into_keys().collect();
    if jumps_first(number) {
        // Where it begins with a jump, what is left in front of that has done nothing yet.
        let jumps = |&word: &u16| {
            let word = case.words.get(usize::from(word));
            word.is_some_and(|&word| matches!(decode(word).flow(), Flow::JumpReg | Flow::Ret))
        };
        let begins: Vec<u16> = heads.iter().copied().filter(jumps).collect();
        if !begins.is_empty() {
            heads = begins;
        }
    }
    if heads.is_empty() {
        return None;
    }
    let entry = if number % 4 == 0 {
        Random::new(number).of(&heads)
    } else if heads.contains(&1) {
        1
    } else {
        heads[0]
    };
    let from = path.iter().position(|&word| word == entry).unwrap_or(0);
    // What comes later is seen by the region alone.
    let visits = if number % 3 == 1 {
        1 + number as usize / 3 % 3
    } else {
        usize::MAX
    };
    let end = path
        .iter()
        .enumerate()
        .filter(|one| *one.1 == entry)
        .nth(visits);
    let end = end.map_or(path.len(), |end| end.0 + 1);
    {
        let mut wish = wish.borrow_mut();
        (wish.words, wish.entry) = (case.words.clone(), entry.into());
        wish.path = path[from..end].to_vec();
    }
    in_all_ways(tester, case)
}

fn smaller(
    tester: &mut Tester<Twice>,
    wish: &Rc<RefCell<Wish>>,
    mut case: Case,
    number: u32,
    mut what: String,
) -> (Case, String) {
    let since = Instant::now();
    loop {
        let mut any = false;
        for at in (0..case.words.len()).rev() {
            if case.words[at] == NOP || since.elapsed() > Duration::from_secs(40) {
                continue;
            }
            let mut less = case.clone();
            less.words[at] = NOP;
            if let Some(still) = wrong(tester, wish, &less, number) {
                (case, what, any) = (less, still, true);
            }
        }
        if !any {
            return (case, what);
        }
    }
}

fn tell(case: &Case, what: &str) {
    println!("  {}", &what[..what.len().min(700)]);
    for (at, &word) in case.words.iter().enumerate().filter(|one| *one.1 != NOP) {
        println!("  {at:3}: {word:08x} {}", decode(word));
    }
}

#[test]
fn programs_of_all_kinds_do_what_their_instructions_do() -> Result<(), Box<dyn Error>> {
    let count = number("BETTER")?.unwrap_or(25);
    let first = number("BETTER_FIRST")?.unwrap_or(0) * count;
    for plan in plans() {
        let twice = Twice::new(&plan, Wish::default());
        let wish = twice.wish.clone();
        let mut tester = Tester::new(twice, plan.clone())?;
        let mut bad = 0;
        for number in first..first + count {
            let case = wild_program(number);
            let Some(what) = wrong(&mut tester, &wish, &case, number) else {
                continue;
            };
            bad += 1;
            if bad < 4 {
                let (case, what) = smaller(&mut tester, &wish, case, number, what);
                let entry = wish.borrow().entry;
                println!("{number}, plan {}, entered at {entry}:", plan.id);
                tell(&case, &what);
            }
        }
        let made = wish.borrow().made;
        println!("{count} programs, regions, bytes, rows and lost: {made:?}");
        assert_eq!(bad, 0, "see above");
        assert!(made[0] > count as usize, "most have none");
    }
    Ok(())
}

/// A loop of these, which counts X2 down from 7.
fn loop_of(body: &[u32]) -> (Vec<u32>, State) {
    let mut words = vec![0xd280_00e2]; // mov x2, #7
    words.extend(body);
    words.push(0xf100_0442); // subs x2, x2, #1
    words.push(back(0x5400_0001, words.len(), 1));
    let state = State {
        x: std::array::from_fn(|register| match register {
            0 | 1 => WINDOW_AT + 0x1000,
            _ => register as u64 * 0x0123_4567_89ab_cdef,
        }),
        sp: WINDOW_AT + 0x2000,
        pc: CODE_AT,
        // A flag that few comparisons leave, and registers whose bytes differ: so what is left out or done twice shows.
        nzcv: 1 << 30,
        v: std::array::from_fn(|register| {
            0x0123_4567_89ab_cdef_1032_5476_98ba_dcfe_u128.rotate_left(register as u32 * 4)
        }),
        fpcr: 0,
        fpsr: 0,
    };
    (words, state)
}

fn check(body: &[u32], change: impl Fn(&mut State)) -> Result<(), Box<dyn Error>> {
    let (words, mut state) = loop_of(body);
    change(&mut state);
    let mut random = Random::new(1);
    let mut memory = Box::new([0; WINDOW_BYTES]);
    memory.fill_with(|| random.next() as u8);
    let case = Case {
        words,
        state,
        memory,
    };
    for plan in plans() {
        let twice = Twice::new(&plan, Wish::default());
        let wish = twice.wish.clone();
        let mut tester = Tester::new(twice, plan)?;
        assert_eq!(wrong(&mut tester, &wish, &case, 3), None);
        let wish = wish.borrow();
        assert_ne!(
            wish.made[0], 0,
            "no region was made for {body:x?}: {:?}",
            wish.no
        );
    }
    Ok(())
}

#[test]
fn an_interrupt_finds_the_registers_where_a_sum_has_its_bytes_turned_round()
-> Result<(), Box<dyn Error>> {
    // ldr x4, [x0]; add x4, x4, #8; rev x4, x4; add x5, x5, x4
    let body = [0xf940_0004, 0x9100_2084, 0xdac0_0c84, 0x8b04_00a5];
    check(&body, |_| ())
}

/// The code for some vector instructions has parts of its work in the vCPU's scratch words, where a region has the values that find no
/// register. The flags are among them: a store whose page is away comes between an ANDS and the branch on its carry.
#[test]
fn values_that_find_no_register_are_not_where_a_vector_instruction_works()
-> Result<(), Box<dyn Error>> {
    /// So many values: all find a register, some, and as many as there may be beside this code for a region to be made.
    const VALUES: [u32; 3] = [2, 6, 11];
    const NUMBERS: [u32; 3] = [2, 3, 4];
    let hash = [0x5e02_4020, 0x5e02_5023]; // sha256h q0, q1, v2; sha256h2 q3, q1, v2
    let older = [0x5e02_0020, 0x5e02_1023]; // sha1c q0, s1, v2; sha1p q3, s1, v2
    let sha512 = [0xce62_8020, 0xce60_8423]; // sha512h q0, q1, v2; sha512h2 q3, q1, v0
    let structures = [0x4c00_0000, 0x4c40_0000]; // st4 and ld4 of v0 to v3.16b, [x0]
    let halves = [0x4e42_0c20, 0x4ec2_0c23]; // fmla v0.8h, v1.8h, v2.8h; fmls v3.8h, v1.8h, v2.8h
    for some in [hash, older, sha512, structures, halves] {
        for count in VALUES {
            // add x4, x4, x5 and so on: each has another value in each turn.
            let add = |n: u32| 0x8b00_0000 | (4 + (n + 1) % count) << 16 | (4 + n) << 5 | (4 + n);
            let mut body: Vec<u32> = (0..count).map(add).collect();
            body.push(0xea05_00c5); // ands x5, x6, x5
            body.extend(some);
            body.extend([
                0xf900_0404, // str x4, [x0, #8]
                0x5400_0043, // b.lo, over the next
                0x9100_0484, // add x4, x4, #1
            ]);
            check(&body, |_| ())?;
        }
    }
    // Numbers that two of ARM's registers have, with something added, and the one that they came from no more. So they wait in scratch
    // words, and fill several.
    for count in NUMBERS {
        let add = |n: u32| 0x8b00_0000 | (4 + (n + 1) % 14) << 16 | (4 + n) << 5 | (4 + n);
        let more = |n: u32, by: u32| 0x9100_0000 | by << 10 | (4 + n) << 5 | (18 + 2 * n + by);
        let other = |n: u32| 0xca11_0000 | (4 + n) << 5 | (4 + n); // eor x4, x4, x17 and so on
        let mut body: Vec<u32> = (0..14).map(add).collect();
        body.extend((0..count).flat_map(|n| [more(n, 1), more(n, 2), other(n)]));
        body.extend(halves);
        body.push(0xf900_0404); // str x4, [x0, #8]
        check(&body, |_| ())?;
    }
    Ok(())
}

#[test]
fn a_choice_by_a_comparison_of_numbers_finds_its_flags() -> Result<(), Box<dyn Error>> {
    // ldr d1, [x0], #8; fcmp d1, #0.0; fcsel d0, d2, d3, gt; fmov x4, d0; add x5, x5, x4
    let body = [
        0xfc40_8401,
        0x1e60_2028,
        0x1e63_cc40,
        0x9e66_0004,
        0x8b04_00a5,
    ];
    check(&body, |state| {
        (state.v[2], state.v[3]) = (1 << 62, 3 << 60);
    })
}

#[test]
fn a_branch_on_a_number_goes_by_no_sum_that_came_between() -> Result<(), Box<dyn Error>> {
    // and x4, x5, x6; add x7, x7, x8; cbnz x4, 2; add x9, x9, #1; mov x5, x7
    let body = [
        0x8a06_00a4,
        0x8b08_00e7,
        0xb500_0044,
        0x9100_0529,
        0xaa07_03e5,
    ];
    check(&body, |state| state.x[6] = 0)
}

/// What a loop of these comes to in one run, which has to be the same by the quick version and by the second one.
fn by_both(body: &[u32]) -> Result<Outcome, Box<dyn Error>> {
    let end = body.len() as u16 + 3;
    let turn = 1..end;
    let path: Vec<u16> = turn.clone().chain(turn.clone()).chain(turn).collect();
    by_both_on(body, &path)
}

struct Ran {
    outcome: Outcome,
    state: State,
    memory: Box<[u8; WINDOW_BYTES]>,
    wish: Rc<RefCell<Wish>>,
}

/// Runs the words from the first on, and says what became of the version that is wished for.
fn once(plan: &Plan, wish: Wish, mut state: State) -> Result<Ran, Box<dyn Error>> {
    let (words, twice) = (wish.words.clone(), Twice::new(plan, wish));
    let wish = twice.wish.clone();
    let mut tester = Tester::new(twice, plan.clone())?;
    let mut memory = Box::new([7; WINDOW_BYTES]);
    let mut window = Window {
        at: WINDOW_AT,
        bytes: &mut memory,
    };
    let outcome = tester.run(&words, &mut state, &mut window);
    Ok(Ran {
        outcome,
        state,
        memory,
        wish,
    })
}

/// The same where the CPU was seen to go this way.
fn by_both_on(body: &[u32], path: &[u16]) -> Result<Outcome, Box<dyn Error>> {
    let (words, mut state) = loop_of(body);
    (state.v[2], state.v[3]) = (1 << 62, 3 << 60);
    let mut first = None;
    for plan in plans() {
        for quick in [true, false] {
            let wish = Wish {
                quick,
                words: words.clone(),
                entry: 1,
                path: path.to_vec(),
                ..Wish::default()
            };
            let ran = once(&plan, wish, state)?;
            let (outcome, mut state, memory) = (ran.outcome, ran.state, ran.memory);
            let wish = ran.wish.borrow();
            assert!(quick || wish.made[0] > 0, "no region: {:?}", wish.no);
            if matches!(outcome, Outcome::Exception(_)) {
                // Nothing reads it before the next SUBS, so a row need not have it.
                state.nzcv = 0;
            }
            let (then, before) = first.get_or_insert_with(|| ((outcome, state), memory.clone()));
            assert_eq!((outcome, state), *then);
            assert!(memory == *before, "the memory differs");
        }
    }
    first.map(|first| first.0.0).ok_or_else(|| "no plan".into())
}

const ADD_TO_X9: u32 = 0x9100_0529; // add x9, x9, #1

/// Neither place that it went to is the one that comes: then the way would leave where it begins, and lead to itself.
#[test]
fn a_way_that_begins_with_a_branch_to_three_places_comes_to_its_end() -> Result<(), Box<dyn Error>>
{
    let mut words = vec![
        0xd280_0062, // mov x2, #3
        0x1000_00d0, // adr x16, the last word but one
        0xd61f_0200, // br x16
    ];
    words.extend([ADD_TO_X9; 5]);
    let (_, state) = loop_of(&[]);
    for quick in [true, false] {
        let wish = Wish {
            quick,
            words: words.clone(),
            entry: 2,
            path: vec![2, 5, 6, 2, 6, 7],
            ..Wish::default()
        };
        let ran = once(&Plan::new(features()), wish, state)?;
        assert_eq!(ran.outcome, Outcome::Done);
    }
    Ok(())
}

/// The code for 16 bytes takes registers of its own.
#[test]
fn an_exchange_of_16_bytes_leaves_all_other_registers_alone() -> Result<(), Box<dyn Error>> {
    // add x4, x4, #1 to add x15, x15, #1, so that every register has something
    let all = (4..16).map(|register| 0x9100_0400 | register << 5 | register);
    let all: Vec<u32> = all.collect();
    for some in [
        &[0x4826_7c0c][..],          // casp x6, x7, x12, x13, [x0]
        &[0xc87f_1c06, 0xc828_340c], // ldxp x6, x7, [x0]; stxp w8, x12, x13, [x0]
    ] {
        assert_eq!(by_both(&[&all, some].concat())?, Outcome::Done);
    }
    Ok(())
}

/// 16 aligned bytes have to have all of it, where x86 would do it anywhere. Ordered loads and stores are done everywhere, as by the
/// quick version.
#[test]
fn an_atomic_access_that_arm_refuses_is_refused_in_a_second_version() -> Result<(), Box<dyn Error>>
{
    const ADD_4: u32 = 0x9100_1000; // add x0, x0, #4
    const ADD_6: u32 = 0x9100_1800;
    for (body, is_refused) in [
        ([ADD_TO_X9, 0xf825_0006, ADD_4], true), // ldadd x5, x6, [x0]
        ([ADD_TO_X9, 0xc8a5_7c06, ADD_4], true), // cas x5, x6, [x0]
        ([ADD_TO_X9, 0xb825_0006, ADD_6], true), // ldadd w5, w6, [x0]
        ([ADD_TO_X9, 0x88a5_7c06, ADD_6], true), // cas w5, w6, [x0]
        ([ADD_TO_X9, 0xc8df_fc06, ADD_4], false), // ldar x6, [x0]
        ([ADD_TO_X9, 0xc89f_fc05, ADD_4], false), // stlr x5, [x0]
    ] {
        let outcome = by_both(&body)?;
        assert_eq!(matches!(outcome, Outcome::Exception(_)), is_refused);
    }
    Ok(())
}

/// The code for these does some of them at once.
#[test]
fn a_way_that_ends_among_instructions_done_together_does_none_of_them_twice()
-> Result<(), Box<dyn Error>> {
    const AESE: u32 = 0x4e28_4820; // aese v0.16b, v1.16b
    const AESMC: u32 = 0x4e28_6800; // aesmc v0.16b, v0.16b
    let hash = [ADD_TO_X9, AESE, AESMC, ADD_TO_X9];
    // ldr d1, [x0], #8; fcmp d1, #0.0; fcsel d0, d2, d3, gt; fmov x4, d0; add x5, x5, x4
    let choice = [
        0xfc40_8401,
        0x1e60_2028,
        0x1e63_cc40,
        0x9e66_0004,
        0x8b04_00a5,
    ];
    // As long as a way may be, or one more.
    let long = |before| [&vec![ADD_TO_X9; before][..], &hash[1..]].concat();
    for (body, ends) in [
        (&hash[..], 2..=4),
        (&choice, 2..=4),
        (&long(254), 259..=259),
        (&long(255), 260..=260),
    ] {
        for end in ends {
            let path: Vec<u16> = (1..=end).collect();
            assert_eq!(by_both_on(body, &path)?, Outcome::Done);
        }
    }
    Ok(())
}

/// The cache knows of a page's words which have addresses with a tag, but not in which context.
#[test]
fn an_address_keeps_its_tag_where_arm_does_not_take_it_out() {
    let (words, _) = loop_of(&[0xf940_0004, ADD_TO_X9]); // ldr x4, [x0]
    let path: Vec<u16> = [1, 2, 3, 4].repeat(4);
    let plan = Plan::new(features());
    let make = |ctx, tagged: &[u16]| {
        let asked = Improve {
            words: &words,
            pages: &[0],
            entry: 1,
            ctx,
            tagged,
            plan: &plan,
            path: &path,
            loops: true,
            must_pay: false,
            breathe: &|| (),
        };
        let mut unit = Unit::default();
        assert_eq!(improve(&asked, &mut unit), Ok(()));
        unit.code
    };
    assert_ne!(make(Ctx::TBI, &[1]), make(Ctx::TBI, &[]));
    assert_eq!(make(Ctx(0), &[1]), make(Ctx(0), &[]));
}

/// A pair of exclusives in a loop, with a load in between: what a second version of it would have to say of that load, the quick one says
/// or need not. Whoever has regions take such pairs in has to hold them to the tests of `atomics.rs` as well.
#[test]
fn a_loop_with_a_pair_of_exclusives_keeps_its_quick_version() {
    #[rustfmt::skip]
    let words = [
        0xc85f_7c10, // ldxr x16, [x0]
        0xf940_1051, // ldr x17, [x2, #32]
        0x3610_00b1, // tbz w17, #2, +5
        0x8b03_0211, // add x17, x16, x3
        0xc810_7c11, // stxr w16, x17, [x0]
        0xf100_0421, // subs x1, x1, #1
        0x54ff_ff41, // b.ne -6
        RET,
    ];
    for plan in plans() {
        let asked = Improve {
            words: &words,
            pages: &[0],
            entry: 0,
            ctx: Ctx::default(),
            tagged: &[],
            plan: &plan,
            path: &[0, 1, 2, 3, 4, 5, 6, 0, 1, 2, 3, 4, 5, 6, 0],
            loops: true,
            must_pay: false,
            breathe: &|| (),
        };
        assert!(improve(&asked, &mut Unit::default()).is_err());
    }
}
