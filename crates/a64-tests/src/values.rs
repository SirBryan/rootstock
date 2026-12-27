//! Operand values likely to show a mistake: carries, signs, saturation, special FP numbers, and FP
//! numbers that belong together, as rounding and underflow are decided between two.

use a64::Size;

use crate::random::Random;

/// What an operand is read as.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    /// An integer of this size.
    Int(Size),
    /// A floating-point number of this size.
    Fp(Size),
}

/// An FP format: H, S or D.
#[derive(Clone, Copy, Debug)]
struct Format {
    bits: u32,
    /// The width of the fraction.
    fraction: u32,
    /// The exponent field of 1.
    bias: i64,
}

impl Format {
    fn of(size: Size) -> Format {
        let (bits, fraction) = match size {
            Size::H => (16, 10),
            Size::S => (32, 23),
            _ => (64, 52),
        };
        let bias = (1 << (bits - fraction - 2)) - 1;
        Format {
            bits,
            fraction,
            bias,
        }
    }

    /// The fraction with its leading one, and the exponent field, which is 1 for a subnormal.
    fn split(self, value: u64) -> (u64, i64) {
        let exponent = (value >> self.fraction) as i64 & (2 * self.bias + 1);
        let fraction = value & self.ones();
        match exponent {
            0 => (fraction, 1),
            _ => (fraction | 1 << self.fraction, exponent),
        }
    }

    /// The fraction field, all ones.
    fn ones(self) -> u64 {
        (1 << self.fraction) - 1
    }

    /// The number of an exponent field and a fraction, moved by up to two units in the last place.
    fn near(self, random: &mut Random, exponent: i64, fraction: u64) -> u64 {
        let value = (exponent as u64) << self.fraction | fraction & self.ones();
        let magnitude = u64::MAX >> (65 - self.bits);
        value.wrapping_add(random.below(5)).wrapping_sub(2) & magnitude | self.sign(random)
    }

    fn sign(self, random: &mut Random) -> u64 {
        random.below(2) << (self.bits - 1)
    }
}

/// What the numbers of an FP operation have to do with each other in its hard cases.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pair {
    /// Their sum or difference loses most of its bits.
    Sum,
    /// Their product is next to the smallest normal number.
    Product,
    /// The first by the second is.
    Quotient,
}

/// A second operand for `n`, in the relation `pair`.
pub fn partner(random: &mut Random, size: Size, pair: Pair, n: u64) -> u64 {
    let format = Format::of(size);
    let (fraction, exponent) = format.split(n);
    if fraction >> format.fraction == 0 {
        return float(random, size);
    }
    let (fraction, exponent) = match pair {
        Pair::Sum => (fraction, exponent),
        // The reciprocal of the fraction, so that the product's is next to a power of two.
        Pair::Product => {
            let one = 1u128 << (2 * format.fraction + 1);
            let reciprocal = one.div_ceil(fraction.into()) as u64;
            (reciprocal, 2 * format.bias - exponent)
        }
        Pair::Quotient => (fraction, exponent + format.bias - 1),
    };
    let (fraction, exponent) = if fraction >> (format.fraction + 1) != 0 {
        (fraction >> 1, exponent + 1)
    } else {
        (fraction, exponent)
    };
    // The product is to have the exponent field 1, and 1.0 has the bias.
    let exponent = match pair {
        Pair::Product => exponent - format.bias,
        _ => exponent,
    };
    if !(1..=2 * format.bias).contains(&exponent) {
        return float(random, size);
    }
    format.near(random, exponent, fraction)
}

/// A number next to the product of `n` and `m`, so that a sum of the two loses most of it.
pub fn product(random: &mut Random, size: Size, n: u64, m: u64) -> u64 {
    let format = Format::of(size);
    let ((n, n_exponent), (m, m_exponent)) = (format.split(n), format.split(m));
    let fraction = ((u128::from(n) * u128::from(m)) >> format.fraction) as u64;
    let exponent = n_exponent + m_exponent - format.bias;
    let (fraction, exponent) = if fraction >> (format.fraction + 1) != 0 {
        (fraction >> 1, exponent + 1)
    } else {
        (fraction, exponent)
    };
    if fraction >> format.fraction != 1 || !(1..=2 * format.bias).contains(&exponent) {
        return float(random, size);
    }
    format.near(random, exponent, fraction)
}

/// A number that is denormal, or next to the least normal one, of its own format or of a narrower one, or an ordinary number that takes
/// another one there.
pub fn tiny(random: &mut Random, size: Size) -> u64 {
    let format = Format::of(size);
    let (fraction, bias) = (format.fraction, format.bias);
    let any = random.bits() & format.ones();
    let magnitude = match random.below(16) {
        0 => 0,
        1 => 1,
        2 => format.ones(),
        3 | 4 => any,
        5 => any >> random.below(fraction.into()),
        // The least normal number and those beside it, and some that are not far away.
        6..=8 => return format.near(random, 1, 0),
        9 | 10 => (1 + random.below(3)) << fraction | any,
        11..=13 => {
            let narrower = match (size, random.below(2)) {
                (Size::D, 0) => Size::S,
                _ => Size::H,
            };
            let narrower = Format::of(narrower);
            // From below half of its least denormal number to its least normal one.
            let below = random.below(u64::from(narrower.fraction) + 4) as i64;
            let exponent = (bias + 2 - narrower.bias - below).max(1);
            let few = any & !0 << (fraction - narrower.fraction).saturating_sub(2);
            let digits = [any, few, 0][random.below(3) as usize];
            return format.near(random, exponent, digits);
        }
        // From 0.25 to 4.
        _ => ((bias - 2) as u64 + random.below(4)) << fraction | any,
    };
    format.sign(random) | magnitude
}

/// An integer of `bits` bits, often at an edge.
pub fn integer(random: &mut Random, bits: u32) -> u64 {
    let mask = u64::MAX >> (64 - bits);
    let top = 1u64 << (bits - 1);
    let value = match random.below(16) {
        0 | 1 => 0,
        2 => 1,
        3 => mask,
        4 => top,
        5 => top - 1,
        // A small number, or its negative.
        6 => random.below(65),
        7 => random.below(65).wrapping_neg(),
        // Near an edge.
        8 => top.wrapping_add(random.below(5)).wrapping_sub(2),
        // One bit, or a run of ones.
        9 => 1 << random.below(bits.into()),
        10 => (1 << random.below(bits.into())) - 1,
        // The edges of half the width, for what widens and narrows.
        11 => (1 << (bits / 2)) - 1 + random.below(3),
        12 => (top >> (bits / 2))
            .wrapping_sub(random.below(3))
            .wrapping_neg(),
        // Any number of any magnitude.
        13 => random.bits() >> random.below(64),
        _ => random.bits(),
    };
    value & mask
}

/// A floating-point number, often a special one.
pub fn float(random: &mut Random, size: Size) -> u64 {
    let format = Format::of(size);
    let (fraction, bias) = (format.fraction, format.bias as u64);
    let ones = 2 * bias + 1;
    let any = random.bits() & ((1 << fraction) - 1);
    let make = |e: u64, f: u64| e << fraction | f;
    let magnitude = match random.below(28) {
        0 | 1 => 0,
        2 => make(ones, 0),
        // NaNs, quiet and signalling, with payloads.
        3 => make(ones, 1 << (fraction - 1) | any),
        4 => make(ones, any & ((1 << (fraction - 1)) - 1) | 1),
        // The smallest and largest subnormal, and any.
        5 => 1,
        6 => (1 << fraction) - 1,
        7 => any,
        // The smallest and largest normal.
        8 => make(1, random.below(2)),
        9 => make(ones - 1, (1 << fraction) - 1),
        10 | 11 => make(bias, 0),
        // A few of any sign of 1's neighbours, where rounding decides.
        12 => make(bias, random.below(4)),
        13 => make(bias - 1, (1 << fraction) - 1 - random.below(4)),
        // Halves and small integers: 0.5, 1.5, 2.5, 3.
        14 | 15 => make(
            bias - 1 + random.below(4),
            random.below(4) << (fraction - 2),
        ),
        // Around the ends of the integer ranges.
        16 => {
            let power = [7, 8, 15, 16, 31, 32, 63, 64][random.below(8) as usize];
            let edge = make((bias + power).min(ones - 1), 0);
            edge + random.below(3) - 1
        }
        // Of a magnitude where two of them add or multiply to something ordinary.
        17..=20 => make(bias - 4 + random.below(8), any),
        // An integer, or one and a half: what a conversion rounds.
        21 | 22 => {
            let power = random.below(65.min(bias));
            let kept = !0 << fraction.saturating_sub(power as u32 + 1);
            make(bias + power, any & kept)
        }
        // Few bits set, so that a result may be exact.
        23 => make(
            random.below(ones),
            any & !0 << random.below(fraction.into()),
        ),
        // A subnormal of any magnitude.
        24 => any >> random.below(fraction.into()),
        // Of any magnitude.
        _ => make(random.below(ones), any),
    };
    format.sign(random) | magnitude
}

/// The value of a vector register whose elements are read as `class`; now and then of any bits.
pub fn vector(random: &mut Random, class: Class) -> u128 {
    if random.below(8) == 0 {
        return u128::from(random.bits()) << 64 | u128::from(random.bits());
    }
    let (Class::Int(size) | Class::Fp(size)) = class;
    if size == Size::Q {
        return u128::from(integer(random, 64)) << 64 | u128::from(integer(random, 64));
    }
    (0..128 / size.bits()).fold(0, |value, lane| {
        let element = match class {
            Class::Fp(size) if size != Size::B => float(random, size),
            _ => integer(random, size.bits()),
        };
        value | u128::from(element) << (lane * size.bits())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partners_meet_at_the_smallest_normal_number_and_at_nothing() {
        let mut random = Random(1);
        let (mut products, mut quotients, mut sums, mut fused) = (0, 0, 0, 0);
        let near = |x: f64, y: f64| (x / y).abs() > 0.999_999 && (x / y).abs() < 1.000_001;
        for _ in 0..1000 {
            let n = float(&mut random, Size::D);
            let mut with = |pair| f64::from_bits(partner(&mut random, Size::D, pair, n));
            let (product_with, quotient_with) = (with(Pair::Product), with(Pair::Quotient));
            let sum_with = with(Pair::Sum);
            let value = f64::from_bits(n);
            products += u32::from(near(value * product_with, f64::MIN_POSITIVE));
            quotients += u32::from(near(value / quotient_with, f64::MIN_POSITIVE));
            sums += u32::from(near(value, sum_with));
            let m = float(&mut random, Size::D);
            let a = f64::from_bits(product(&mut random, Size::D, n, m));
            fused += u32::from(near(value * f64::from_bits(m), a));
        }
        // The rest have no such partner: zeros, subnormals, and numbers too large or too small.
        let counts = [products, quotients, sums, fused];
        assert!(counts.iter().all(|&count| count > 200), "{counts:?}");
    }
}
