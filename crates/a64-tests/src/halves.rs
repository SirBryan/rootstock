//! Fused sums of halves: an exact model of them, and the numbers that a short way is most likely to get wrong.
//!
//! FMLA and FMLS on halves, FMLAL, FMLAL2, FMLSL and FMLSL2 to singles, and FMADD and its kin. The model has every sum as a whole number
//! of the least unit there is, and rounds it once, as Arm's manual says (`FPMulAdd`, `FPMulAddH`, `FPRound`). It uses no arithmetic of the
//! host's on floating-point numbers, and none that a translator may share.
//!
//! A recording has a byte for each of the first [`RECORDED`] cases of what an Apple chip made of them, so the model itself is held to a
//! chip, on every host.

use std::io;
use std::sync::LazyLock;

use crate::case::Hash;
use crate::random::Random;
use crate::{CODE_AT, State};

/// How many cases the recording has: numbers 0 and up.
pub const RECORDED: u32 = 1 << 16;

/// FPCR's bits, for halves alone.
const FZ16: u32 = 1 << 19;
const FZ: u32 = 1 << 24;
const DN: u32 = 1 << 25;
const AHP: u32 = 1 << 26;

/// FPSR's bits.
const IOC: u32 = 1;
const OFC: u32 = 1 << 2;
const UFC: u32 = 1 << 3;
const IXC: u32 = 1 << 4;
const IDC: u32 = 1 << 7;

/// The least bit of a [`Wide`] is worth 2 to the power of this: a single's least denormal number.
const LEAST: i32 = -149;

/// A whole number of 2^[`LEAST`], with room for any single and any product of two halves.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Wide([u64; 5]);

impl Wide {
    /// `value` times 2 to the power of `exponent`.
    fn of(value: u32, exponent: i32) -> Wide {
        let mut wide = Wide::default();
        let shift = (exponent - LEAST) as usize;
        for bit in (0..32).filter(|bit| value >> bit & 1 != 0) {
            wide.0[(shift + bit) / 64] |= 1 << ((shift + bit) % 64);
        }
        wide
    }

    fn bit(&self, at: usize) -> bool {
        self.0[at / 64] >> (at % 64) & 1 != 0
    }

    /// The number of the highest one, or `None` for zero.
    fn top(&self) -> Option<usize> {
        (0..320).rev().find(|&at| self.bit(at))
    }

    fn plus(self, other: Wide) -> Wide {
        let mut carry = false;
        Wide(std::array::from_fn(|i| {
            let (sum, one) = self.0[i].overflowing_add(other.0[i]);
            let (sum, two) = sum.overflowing_add(carry.into());
            carry = one || two;
            sum
        }))
    }

    /// `other` is no larger.
    fn minus(self, other: Wide) -> Wide {
        let mut borrow = false;
        Wide(std::array::from_fn(|i| {
            let (rest, one) = self.0[i].overflowing_sub(other.0[i]);
            let (rest, two) = rest.overflowing_sub(borrow.into());
            borrow = one || two;
            rest
        }))
    }

    fn is_less(&self, other: &Wide) -> bool {
        self.0.iter().rev().lt(other.0.iter().rev())
    }
}

/// A format: a half or a single.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format {
    Half,
    Single,
}

impl Format {
    /// The width of the fraction field.
    fn fraction(self) -> u32 {
        if self == Format::Half { 10 } else { 23 }
    }

    fn bias(self) -> i32 {
        if self == Format::Half { 15 } else { 127 }
    }

    fn sign(self) -> u32 {
        if self == Format::Half {
            1 << 15
        } else {
            1 << 31
        }
    }

    /// Infinity: the exponent field all ones.
    fn infinity(self) -> u32 {
        (2 * self.bias() as u32 + 1) << self.fraction()
    }

    /// The bit of a NaN that says it is a quiet one.
    fn quiet(self) -> u32 {
        1 << (self.fraction() - 1)
    }

    /// The bit of FPCR that takes denormal numbers of this format for zeros.
    fn flush(self) -> u32 {
        if self == Format::Half { FZ16 } else { FZ }
    }
}

/// What a number is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Zero,
    Finite,
    Infinite,
    Quiet,
    Signalling,
}

/// A number taken apart.
#[derive(Clone, Copy)]
struct Parts {
    kind: Kind,
    negative: bool,
    /// Its fraction with the leading one, where it is finite, and what the last bit of that is worth as a power of 2.
    digits: u32,
    exponent: i32,
}

fn parts(format: Format, bits: u32) -> Parts {
    let (width, sign) = (format.fraction(), format.sign());
    let magnitude = bits & (sign - 1);
    let (field, fraction) = (magnitude >> width, magnitude & ((1 << width) - 1));
    let kind = match magnitude {
        0 => Kind::Zero,
        m if m < format.infinity() => Kind::Finite,
        m if m == format.infinity() => Kind::Infinite,
        m if m & format.quiet() != 0 => Kind::Quiet,
        _ => Kind::Signalling,
    };
    Parts {
        kind,
        negative: bits & sign != 0,
        digits: if field == 0 {
            fraction
        } else {
            fraction | 1 << width
        },
        exponent: field.max(1) as i32 - format.bias() - width as i32,
    }
}

/// The number of a format that a sum becomes by FPCR's mode, with its sign. FPSR hears what was lost.
fn round(format: Format, negative: bool, sum: Wide, fpcr: u32, fpsr: &mut u32) -> u32 {
    let sign = if negative { format.sign() } else { 0 };
    let Some(top) = sum.top() else {
        return sign;
    };
    let width = format.fraction() as i32;
    let least = 1 - format.bias();
    let exponent = top as i32 + LEAST;
    let tiny = exponent < least;
    if tiny && fpcr & format.flush() != 0 {
        *fpsr |= UFC;
        return sign;
    }
    // The place of the last bit that is kept.
    let unit = (exponent.max(least) - width - LEAST) as usize;
    let kept =
        (0..=width as usize).fold(0, |kept, bit| kept | u32::from(sum.bit(unit + bit)) << bit);
    let half = unit > 0 && sum.bit(unit - 1);
    let below = (0..unit.saturating_sub(1)).any(|at| sum.bit(at));
    let is_inexact = half || below;
    let up = match fpcr >> 22 & 3 {
        0 => half && (below || kept & 1 != 0),
        1 => is_inexact && !negative,
        2 => is_inexact && negative,
        _ => false,
    };
    let field = if tiny {
        0
    } else {
        (exponent + format.bias() - 1) as u32
    };
    // Rounding up may carry into the exponent, and a denormal number may become the least normal one.
    let magnitude = (field << width) + kept + u32::from(up);
    if magnitude >= format.infinity() {
        *fpsr |= OFC | IXC;
        let to_infinity = match fpcr >> 22 & 3 {
            0 => true,
            1 => !negative,
            2 => negative,
            _ => false,
        };
        return sign | (format.infinity() - u32::from(!to_infinity));
    }
    if is_inexact {
        // ARM asks whether it is tiny before it rounds.
        *fpsr |= if tiny { IXC | UFC } else { IXC };
    }
    sign | magnitude
}

/// `addend` and the product of two halves, `n` and `m`, rounded once to the addend's format.
fn fused(format: Format, addend: u32, n: u32, m: u32, fpcr: u32, fpsr: &mut u32) -> u32 {
    let mut unpack = |of: Format, bits: u32, flushes: bool| {
        let mut parts = parts(of, bits);
        if flushes && parts.kind == Kind::Finite && parts.digits >> of.fraction() == 0 {
            parts.kind = Kind::Zero;
            // Halves are flushed without a word.
            *fpsr |= if of == Format::Single { IDC } else { 0 };
        }
        parts
    };
    let a = unpack(format, addend, fpcr & format.flush() != 0);
    // In FMLAL and its kin too, whatever FZ says of the single.
    let flushes = fpcr & FZ16 != 0;
    let (one, two) = (
        unpack(Format::Half, n, flushes),
        unpack(Format::Half, m, flushes),
    );
    let default = format.infinity() | format.quiet();
    let is = |kind: Kind| one.kind == kind || two.kind == kind;
    let invalid_product = is(Kind::Infinite) && is(Kind::Zero);

    // The first signalling NaN, or the first quiet one: the addend comes before the two others.
    let operands = [
        (format, addend, a),
        (Format::Half, n, one),
        (Format::Half, m, two),
    ];
    let first = |kind| operands.iter().find(|(.., parts)| parts.kind == kind);
    if let Some(&(of, bits, parts)) = first(Kind::Signalling).or_else(|| first(Kind::Quiet)) {
        if parts.kind == Kind::Signalling {
            *fpsr |= IOC;
        } else if a.kind == Kind::Quiet && invalid_product {
            *fpsr |= IOC;
            return default;
        }
        if fpcr & DN != 0 {
            return default;
        }
        let fraction = bits & ((1 << of.fraction()) - 1);
        let sign = if parts.negative { format.sign() } else { 0 };
        let moved = fraction << (format.fraction() - of.fraction());
        return sign | default | moved;
    }

    let negative = one.negative != two.negative;
    let infinite = is(Kind::Infinite);
    if invalid_product || a.kind == Kind::Infinite && infinite && a.negative != negative {
        *fpsr |= IOC;
        return default;
    }
    if a.kind == Kind::Infinite || infinite {
        let negative = if a.kind == Kind::Infinite {
            a.negative
        } else {
            negative
        };
        return format.infinity() | if negative { format.sign() } else { 0 };
    }

    let value = |parts: Parts| {
        if parts.kind == Kind::Zero {
            Wide::default()
        } else {
            Wide::of(parts.digits, parts.exponent)
        }
    };
    let product = if is(Kind::Zero) {
        Wide::default()
    } else {
        Wide::of(one.digits * two.digits, one.exponent + two.exponent)
    };
    let addend = value(a);
    if a.negative == negative {
        return round(format, negative, addend.plus(product), fpcr, fpsr);
    }
    if addend == product {
        // Two zeros of different signs as well: +0, but -0 where it rounds down.
        return if fpcr >> 22 & 3 == 2 {
            format.sign()
        } else {
            0
        };
    }
    if addend.is_less(&product) {
        round(format, negative, product.minus(addend), fpcr, fpsr)
    } else {
        round(format, a.negative, addend.minus(product), fpcr, fpsr)
    }
}

/// An instruction that adds products of halves to its destination, or to a register of its own.
#[derive(Clone, Copy, Debug)]
struct Op {
    /// The word with all registers 0.
    word: u32,
    /// How many sums it makes.
    lanes: u32,
    /// Whether they are singles.
    is_long: bool,
    /// The first of the halves of Vn, and of Vm, that it reads.
    first: u32,
    by_element: bool,
    negates_product: bool,
    /// FMADD and its kin: the addend is a register of its own.
    has_addend: bool,
    negates_addend: bool,
}

const OPS: [Op; 30] = {
    const fn same(word: u32, lanes: u32, by_element: bool, negates_product: bool) -> Op {
        Op {
            word,
            lanes,
            is_long: false,
            first: 0,
            by_element,
            negates_product,
            has_addend: false,
            negates_addend: false,
        }
    }
    const fn long(word: u32, upper: bool, by_element: bool, negates_product: bool) -> Op {
        let lanes = if word >> 30 & 1 != 0 { 4 } else { 2 };
        Op {
            is_long: true,
            first: if upper { lanes } else { 0 },
            ..same(word, lanes, by_element, negates_product)
        }
    }
    const fn scalar(word: u32, negates_product: bool, negates_addend: bool) -> Op {
        Op {
            has_addend: true,
            negates_addend,
            ..same(word, 1, false, negates_product)
        }
    }
    [
        // FMLA and FMLS by vector.
        same(0x4e40_0c00, 8, false, false),
        same(0x0e40_0c00, 4, false, false),
        same(0x4ec0_0c00, 8, false, true),
        same(0x0ec0_0c00, 4, false, true),
        // By element, of vectors and of one half.
        same(0x4f00_1000, 8, true, false),
        same(0x0f00_1000, 4, true, false),
        same(0x5f00_1000, 1, true, false),
        same(0x4f00_5000, 8, true, true),
        same(0x0f00_5000, 4, true, true),
        same(0x5f00_5000, 1, true, true),
        // FMLAL, FMLSL, FMLAL2 and FMLSL2 by vector, and then by element.
        long(0x4e20_ec00, false, false, false),
        long(0x0e20_ec00, false, false, false),
        long(0x4ea0_ec00, false, false, true),
        long(0x0ea0_ec00, false, false, true),
        long(0x6e20_cc00, true, false, false),
        long(0x2e20_cc00, true, false, false),
        long(0x6ea0_cc00, true, false, true),
        long(0x2ea0_cc00, true, false, true),
        long(0x4f80_0000, false, true, false),
        long(0x0f80_0000, false, true, false),
        long(0x4f80_4000, false, true, true),
        long(0x0f80_4000, false, true, true),
        long(0x6f80_8000, true, true, false),
        long(0x2f80_8000, true, true, false),
        long(0x6f80_c000, true, true, true),
        long(0x2f80_c000, true, true, true),
        // FMADD, FMSUB, FNMADD and FNMSUB.
        scalar(0x1fc0_0000, false, false),
        scalar(0x1fc0_8000, true, false),
        scalar(0x1fe0_0000, true, true),
        scalar(0x1fe0_8000, false, true),
    ]
};

/// One instruction and all that it reads.
#[derive(Clone, Debug)]
pub struct Case {
    /// The instruction.
    pub word: u32,
    op: Op,
    /// Vd, Vn, Vm and Va, which is Vd where the instruction has none of its own.
    registers: [usize; 4],
    element: u32,
    /// The registers before it.
    pub state: State,
}

/// Significands of halves by whose product is nearly halfway between two numbers of fewer bits: for each of the 1,024 from 1024 up some of
/// the other factor, with the place of the bit that is the half, and how many bits behind it are all alike.
struct Near {
    /// (the other factor, the place of the half).
    of: Vec<Vec<(u32, u32)>>,
}

static NEAR: LazyLock<Near> = LazyLock::new(|| Near {
    of: (1024..2048u32)
        .map(|one| {
            let mut all: Vec<(u32, u32, u32)> = (1024..2048u32)
                .map(|two| {
                    let product = one * two;
                    // Of all places the one behind which the most bits are 0, or 1 up to a unit of the place.
                    (9..=21)
                        .map(|place| {
                            let rest = product & ((1 << place) - 1);
                            let rest = rest.min((1 << place) - rest);
                            let alike = place - (32 - rest.leading_zeros());
                            // The half itself is the lowest one bit of the rounded number.
                            let rounded = (product + (1 << (place - 1))) >> place;
                            (if rounded & 1 != 0 { alike } else { 0 }, two, place)
                        })
                        .max()
                        .unwrap_or((0, two, 21))
                })
                .collect();
            all.sort_unstable_by(|a, b| b.cmp(a));
            all.truncate(24);
            all.into_iter()
                .map(|(_, two, place)| (two, place))
                .collect()
        })
        .collect(),
});

/// Halves that are an edge by themselves.
const EDGES: [u32; 20] = [
    0x0000, // 0
    0x0001, 0x0002, 0x0003, // the least there are
    0x01ff, 0x0200, 0x03fe, 0x03ff, // denormal
    0x0400, 0x0401, 0x07ff, // the least normal ones
    0x3bff, 0x3c00, 0x3c01, // about 1
    0x7bfe, 0x7bff, // the largest
    0x7c00, // infinity
    0x7c01, // signalling NaNs and quiet ones
    0x7e00, 0x7f55,
];

/// A number of a format made of significant digits and the exponent of the last of them, if it has one: of 1,024 and more for a half, or
/// of any with the least exponent.
fn number(format: Format, digits: u32, exponent: i32) -> Option<u32> {
    let (width, least) = (
        format.fraction(),
        1 - format.bias() - format.fraction() as i32,
    );
    let field = exponent - least;
    let is_normal = digits >> width == 1;
    let fits = digits >> width <= 1 && (0..2 * format.bias()).contains(&field);
    let is_there = fits && (is_normal || field == 0);
    is_there.then(|| ((field as u32) << width) + digits)
}

fn sign(random: &mut Random, format: Format) -> u32 {
    if random.below(2) == 0 {
        0
    } else {
        format.sign()
    }
}

/// A half: at an edge, or of any bits, or of any magnitude.
fn half(random: &mut Random) -> u32 {
    let magnitude = match random.below(8) {
        0..=2 => EDGES[random.below(EDGES.len() as u64) as usize],
        3 => random.below(1 << 10) as u32,
        4 => 0x7c00 | random.below(1 << 10) as u32,
        _ => random.below(0x7c00) as u32,
    };
    magnitude | sign(random, Format::Half)
}

/// An addend of any kind.
fn addend(random: &mut Random, format: Format) -> u32 {
    if format == Format::Half {
        return half(random);
    }
    let magnitude = match random.below(8) {
        0 => [0, 1, 0x7f_ffff, 0x80_0000, 0x7f7f_ffff, 0x7f80_0000][random.below(6) as usize],
        1 => random.below(1 << 23) as u32,
        2 => 0x7f80_0000 | random.below(1 << 23) as u32,
        3 => random.word() & 0x7fff_ffff,
        // Of a magnitude that halves have.
        _ => (127 - 30 + random.below(50) as u32) << 23 | random.below(1 << 23) as u32,
    };
    magnitude | sign(random, format)
}

/// A half `n` and an addend that make a hard sum with the half `m`: one that lies halfway between two numbers of the addend's format or
/// next to it, there where numbers are denormal, or the largest, or anywhere, or one that loses nearly all of its digits.
fn hard(random: &mut Random, format: Format, m: u32) -> Option<(u32, u32)> {
    let known = parts(Format::Half, m);
    if known.kind != Kind::Finite {
        return None;
    }
    // A denormal factor has fewer digits, and no table.
    let (two, m_exponent) = (known.digits, known.exponent);
    let (one, place) = if two >= 1024 {
        let near = &NEAR.of[two as usize - 1024];
        near[random.below(near.len() as u64) as usize]
    } else {
        (1024 + random.below(1024) as u32, random.below(21) as u32)
    };
    let (width, least) = (
        format.fraction(),
        1 - format.bias() - format.fraction() as i32,
    );
    // What the product's last bit is worth, and so what the addend's has to be for the half to be at the place.
    let fits = |n_exponent: i32| (-24..=5).contains(&n_exponent);
    if random.below(4) == 0 {
        // They cancel but for a few units.
        let n_exponent = random.below(30) as i32 - 24;
        let product = one * two;
        let more = 32 - product.leading_zeros() as i32 - (width as i32 + 1);
        let few = random.below(5) as u32;
        let digits = if more >= 0 {
            product >> more
        } else {
            product << -more
        };
        let digits = (digits + few).saturating_sub(2);
        let exponent = n_exponent + m_exponent + more;
        // Where they are denormal the digits move.
        let (digits, exponent) = if exponent < least {
            let by = (least - exponent) as u32;
            (digits.checked_shr(by).unwrap_or(0) + few / 2, least)
        } else {
            (digits, exponent)
        };
        let a = number(format, digits, exponent)?;
        let n = number(Format::Half, one, n_exponent)?;
        let signs = sign(random, Format::Half);
        let product_is_negative = (signs ^ m) & 0x8000 != 0;
        let a = a | if product_is_negative {
            0
        } else {
            format.sign()
        };
        return Some((n | signs, a));
    }
    let unit = match random.below(8) {
        // The least numbers there are, and what is next to the least normal one.
        0..=2 => least,
        // The largest of a half.
        3 if format == Format::Half => 5,
        _ => m_exponent + place as i32 + 1 + random.below(30) as i32 - 24,
    };
    let n_exponent = unit - 1 - place as i32 - m_exponent;
    if !fits(n_exponent) {
        return None;
    }
    let all = 1 << (width + 1);
    let digits = match random.below(4) {
        0 if unit == least => random.below(4) as u32,
        1 if unit == least => all / 2 - 2 + random.below(4) as u32,
        2 => all - 1 - random.below(3) as u32,
        3 => all / 2 + random.below(3) as u32,
        _ if unit == least => random.below(all.into()) as u32,
        _ => all / 2 + random.below(u64::from(all) / 2) as u32,
    };
    let a = number(format, digits, unit)?;
    let n = number(Format::Half, one, n_exponent)?;
    Some((n | sign(random, Format::Half), a | sign(random, format)))
}

/// A few bits or lanes put into a register.
fn put(register: &mut u128, lane: u32, bits: u32, value: u32) {
    let shift = lane * bits;
    let mask = (1u128 << bits) - 1;
    *register = *register & !(mask << shift) | (u128::from(value) & mask) << shift;
}

fn lane(register: u128, lane: u32, bits: u32) -> u32 {
    (register >> (lane * bits)) as u32 & ((1u64 << bits) - 1) as u32
}

impl Case {
    /// Case `number`: always the same.
    #[must_use]
    pub fn new(number: u32) -> Case {
        let random = &mut Random((0x6861_6c76_6573 << 16) ^ u64::from(number));
        random.bits();
        // Those that programs have most come most.
        let op = match random.below(4) {
            0 => OPS[4],
            _ => OPS[random.below(OPS.len() as u64) as usize],
        };
        let mode = (random.below(4) as u32) << 22;
        // Half of them in the state that programs run in, as units have ways of their own for that.
        let fpcr = match random.below(8) {
            0..=3 => 0,
            4 | 5 => mode,
            6 => mode | if random.below(2) == 0 { FZ } else { FZ16 },
            _ => mode | random.word() & (FZ | FZ16 | DN | AHP),
        };
        // Units may have a shorter way once FPSR has it all.
        let fpsr = [0, 0, IXC, IXC | UFC, 0x0800_009f][random.below(5) as usize];
        let mut v: [u128; 32] =
            std::array::from_fn(|_| u128::from(random.bits()) << 64 | u128::from(random.bits()));

        let mut names: [usize; 4] = std::array::from_fn(|_| random.below(32) as usize);
        if op.by_element {
            names[2] %= 16;
        }
        // Mostly registers of their own, as shared ones say little of the numbers.
        let is_shared = random.below(16) == 0;
        if !is_shared {
            while (1..4).any(|i| names[..i].contains(&names[i])) {
                names[random.below(4) as usize] = random.below(16) as usize;
            }
        }
        if !op.has_addend {
            names[3] = names[0];
        }
        let element = random.below(8) as u32;
        let format = if op.is_long {
            Format::Single
        } else {
            Format::Half
        };
        let bits = if op.is_long { 32 } else { 16 };

        // Special numbers in one case of four, else hard sums in most lanes: a NaN sends all of them another way.
        let is_special = random.below(4) == 0;
        let shared = if is_special || random.below(8) == 0 {
            half(random)
        } else {
            random.below(0x7c00) as u32 | sign(random, Format::Half)
        };
        let ([_, n, m, a], count) = (names, op.lanes);
        if op.by_element {
            put(&mut v[m], element, 16, shared);
        }
        for i in 0..count {
            let two = if op.by_element {
                shared
            } else if is_special {
                half(random)
            } else {
                // A factor with all of its digits, or now and then a denormal one.
                random.below(0x7c00) as u32 | sign(random, Format::Half)
            };
            let found = (0..8).find_map(|_| hard(random, format, two));
            let (one, sum) = match found {
                Some(found) if !is_special => found,
                _ if is_special => (half(random), addend(random, format)),
                // Finite ones, so that the rest of the lanes go the way of hard sums.
                _ => (
                    random.below(0x7c00) as u32 | sign(random, Format::Half),
                    if op.is_long {
                        (127 - 40 + random.below(60) as u32) << 23 | random.word() & 0x807f_ffff
                    } else {
                        random.below(0x7c00) as u32 | sign(random, Format::Half)
                    },
                ),
            };
            if !op.by_element {
                put(&mut v[m], op.first + i, 16, two);
            }
            put(&mut v[n], op.first + i, 16, one);
            put(&mut v[a], i, bits, sum);
        }

        let [d, n, m, a] = names.map(|name| name as u32);
        let mut word = op.word | m << 16 | n << 5 | d;
        if op.by_element {
            word |= (element >> 2) << 11 | (element >> 1 & 1) << 21 | (element & 1) << 20;
        }
        if op.has_addend {
            word |= a << 10;
        }
        let state = State {
            x: [0; 31],
            sp: 0,
            pc: CODE_AT,
            nzcv: 0,
            v,
            fpcr,
            fpsr,
        };
        Case {
            word,
            op,
            registers: names,
            element,
            state,
        }
    }

    /// What Vd and FPSR are after it, by the model, for the registers of `state`.
    fn answer_from(&self, state: &State) -> (u128, u32) {
        let (op, [_, n, m, a]) = (&self.op, self.registers);
        let (format, bits) = if op.is_long {
            (Format::Single, 32)
        } else {
            (Format::Half, 16)
        };
        let (mut to, mut fpsr) = (0, state.fpsr);
        for i in 0..op.lanes {
            let two = if op.by_element {
                self.element
            } else {
                op.first + i
            };
            let mut one = lane(state.v[n], op.first + i, 16);
            let two = lane(state.v[m], two, 16);
            let mut sum = lane(state.v[a], i, bits);
            // A NaN's sign too, as FPCR.AH is off.
            if op.negates_product {
                one ^= Format::Half.sign();
            }
            if op.negates_addend {
                sum ^= format.sign();
            }
            put(
                &mut to,
                i,
                bits,
                fused(format, sum, one, two, state.fpcr, &mut fpsr),
            );
        }
        (to, fpsr)
    }

    /// The registers behind it, for those before it.
    #[must_use]
    pub fn behind(&self, before: &State) -> State {
        let mut state = *before;
        (state.v[self.registers[0]], state.fpsr) = self.answer_from(before);
        state.pc += 4;
        state
    }

    /// The same for its own registers.
    #[must_use]
    pub fn answer(&self) -> State {
        self.behind(&self.state)
    }

    /// The lanes and FPSR, for people: what it reads in each, what `state` has there, and what the model says.
    #[must_use]
    pub fn tell(&self, state: &State) -> String {
        let right = self.answer();
        let [d, n, m, a] = self.registers;
        let bits = if self.op.is_long { 32 } else { 16 };
        let mut text = format!(
            "{:08x} {} fpcr {:#x}, fpsr {:#x}: {:#x} and not {:#x}\n",
            self.word,
            a64::decode(self.word),
            self.state.fpcr,
            self.state.fpsr,
            state.fpsr,
            right.fpsr
        );
        for i in 0..self.op.lanes {
            let two = if self.op.by_element {
                self.element
            } else {
                self.op.first + i
            };
            let (one, two) = (
                lane(self.state.v[n], self.op.first + i, 16),
                lane(self.state.v[m], two, 16),
            );
            let (is, right) = (lane(state.v[d], i, bits), lane(right.v[d], i, bits));
            let mark = if is == right { "" } else { "   <-- WRONG" };
            let sum = lane(self.state.v[a], i, bits);
            text +=
                &format!("  {i}: {sum:#x} and {one:#x} * {two:#x}: {is:#x}, {right:#x}{mark}\n");
        }
        text
    }
}

/// The byte that is kept of an answer: of Vd and FPSR.
#[must_use]
pub fn digest(case: &Case, state: &State) -> u8 {
    let mut hash = Hash::default();
    let to = state.v[case.registers[0]];
    for part in [to as u64, (to >> 64) as u64, state.fpsr.into()] {
        hash.add(part);
    }
    (hash.0 % 256) as u8
}

/// A number for all the cases, so that a recording of others is refused.
fn cases_are() -> u64 {
    let mut hash = Hash::default();
    for number in 0..RECORDED {
        let case = Case::new(number);
        hash.add(case.word.into());
        hash.add(u64::from(case.state.fpcr) << 32 | u64::from(case.state.fpsr));
        for value in case.registers.map(|n| case.state.v[n]) {
            hash.add(value as u64);
            hash.add((value >> 64) as u64);
        }
    }
    hash.0
}

/// The recording's file: the cases' number, and a byte for each.
#[must_use]
pub fn file(answers: &[u8]) -> Vec<u8> {
    [&cases_are().to_le_bytes(), answers].concat()
}

/// What the chip answered to the first [`RECORDED`] cases.
///
/// # Errors
/// If it is a recording of other cases.
pub fn recording() -> io::Result<&'static [u8]> {
    let bytes: &'static [u8] = include_bytes!("../answers/halves.bin");
    match bytes.split_first_chunk() {
        Some((which, answers))
            if u64::from_le_bytes(*which) == cases_are() && answers.len() == RECORDED as usize =>
        {
            Ok(answers)
        }
        _ => Err(io::Error::other(
            "halves.bin is a recording of other cases: record halves again",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_says_what_the_chip_did() {
        let answers = recording().unwrap();
        let wrong = (0..RECORDED).filter_map(|number| {
            let case = Case::new(number);
            let answer = case.answer();
            (digest(&case, &answer) != answers[number as usize])
                .then(|| (number, case.tell(&answer)))
        });
        let wrong: Vec<_> = wrong.collect();
        let first = wrong
            .first()
            .map(|(number, text)| format!("{number}: {text}"));
        assert!(
            wrong.is_empty(),
            "{} otherwise, first {first:?}",
            wrong.len()
        );
    }

    /// What is asked of the cases is that a wrong way shows, so there have to be enough of each hard kind.
    #[test]
    fn the_cases_are_hard() {
        let mut seen = [[0; 9]; 2];
        for number in 0..RECORDED {
            let case = Case::new(number);
            let [_, n, m, a] = case.registers;
            let format = if case.op.is_long {
                Format::Single
            } else {
                Format::Half
            };
            for i in 0..case.op.lanes {
                let two = if case.op.by_element {
                    case.element
                } else {
                    case.op.first + i
                };
                let one = parts(Format::Half, lane(case.state.v[n], case.op.first + i, 16));
                let two = parts(Format::Half, lane(case.state.v[m], two, 16));
                let bits = if case.op.is_long { 32 } else { 16 };
                let sum = parts(format, lane(case.state.v[a], i, bits));
                let seen = &mut seen[usize::from(case.op.is_long)];
                let is_finite = |p: &Parts| matches!(p.kind, Kind::Zero | Kind::Finite);
                if ![one, two, sum].iter().all(is_finite) {
                    seen[0] += 1;
                    continue;
                }
                if one.digits * two.digits == 0 {
                    continue;
                }
                let product = Wide::of(one.digits * two.digits, one.exponent + two.exponent);
                let addend = Wide::of(sum.digits, sum.exponent);
                let is_product_negative = one.negative ^ two.negative ^ case.op.negates_product;
                let exact = if is_product_negative == (sum.negative != case.op.negates_addend) {
                    addend.plus(product)
                } else if addend.is_less(&product) {
                    product.minus(addend)
                } else {
                    addend.minus(product)
                };
                let Some(top) = exact.top() else {
                    seen[1] += 1;
                    continue;
                };
                let (width, least) = (format.fraction() as i32, 1 - format.bias());
                let exponent = top as i32 + LEAST;
                let unit = (exponent.max(least) - width - LEAST) as usize;
                let half = unit > 0 && exact.bit(unit - 1);
                let ones = (0..unit.saturating_sub(1))
                    .filter(|&at| exact.bit(at))
                    .count();
                let lowest = (0..320).find(|&at| exact.bit(at)).unwrap_or(0);
                // Halfway; over that, and under it, by what a single has no room for.
                seen[2] += u32::from(half && ones == 0);
                seen[3] += u32::from(half && ones != 0 && top - lowest > 23);
                seen[4] +=
                    u32::from(!half && ones >= 8 && lowest + ones + 1 == unit && top - lowest > 23);
                // Denormal and inexact, next below the least normal number, and next to the largest.
                seen[5] += u32::from(exponent < least && (half || ones != 0));
                seen[6] +=
                    u32::from(exponent == least - 1 && (unit - 1..top).all(|at| exact.bit(at)));
                seen[7] += u32::from(exponent >= format.bias());
                // Most of the digits gone.
                let larger = addend.top().max(product.top()).unwrap_or(0);
                seen[8] += u32::from(top + 9 < larger);
            }
        }
        println!("{seen:?}");
        let [halves, singles] = seen;
        assert!(halves.iter().all(|&count| count > 200), "{halves:?}");
        // A sum with a half's product in it is never a denormal single.
        let of_singles = [0, 1, 2, 3, 4, 8];
        assert!(
            of_singles.iter().all(|&kind| singles[kind] > 200),
            "{singles:?}"
        );
    }
}
