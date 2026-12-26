//! ARM's floating-point arithmetic, exactly and in integers, on the bits of one number at a time.
//!
//! What sets it apart from x86's, beside FPCR's modes: which operand's NaN a result takes over, the
//! sign of the NaN an invalid operation makes, underflow told from the value before rounding, and
//! conversions to integers that saturate.
//!
//! It follows the pseudocode of the Arm Architecture Reference Manual, with FPCR.AH, FIZ and NEP zero,
//! as the guest is not told of FEAT_AFP.

use core::cmp::Ordering;

pub(crate) mod fpsr {
    //! FPSR's cumulative bits.
    pub(crate) const INVALID: u32 = 1 << 0;
    pub(crate) const DIVISION_BY_ZERO: u32 = 1 << 1;
    pub(crate) const OVERFLOW: u32 = 1 << 2;
    pub(crate) const UNDERFLOW: u32 = 1 << 3;
    pub(crate) const INEXACT: u32 = 1 << 4;
    pub(crate) const INPUT_DENORMAL: u32 = 1 << 7;
}

pub(crate) mod fpcr {
    //! The bits of FPCR that this module follows, beside RMode at 22.
    /// Denormal half-precision numbers are zero.
    pub(crate) const FZ16: u32 = 1 << 19;
    /// The others are.
    pub(crate) const FZ: u32 = 1 << 24;
    /// Every NaN result is the default one.
    pub(crate) const DN: u32 = 1 << 25;
    /// Conversions take half precision for a format without infinities and NaNs.
    pub(crate) const AHP: u32 = 1 << 26;
}

/// A floating-point format.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Format {
    bits: u32,
    fraction: u32,
    /// The bit of FPCR that has its denormal numbers taken for zero.
    flushed_by: u32,
    /// Whether the largest exponent is kept for infinities and NaNs.
    special: bool,
}

pub(crate) const HALF: Format = Format {
    bits: 16,
    fraction: 10,
    flushed_by: fpcr::FZ16,
    special: true,
};
pub(crate) const SINGLE: Format = Format {
    bits: 32,
    fraction: 23,
    flushed_by: fpcr::FZ,
    special: true,
};
pub(crate) const DOUBLE: Format = Format {
    bits: 64,
    fraction: 52,
    flushed_by: fpcr::FZ,
    special: true,
};
pub(crate) const BFLOAT16: Format = Format {
    bits: 16,
    fraction: 7,
    flushed_by: fpcr::FZ,
    special: true,
};

impl Format {
    /// All bits.
    pub(crate) const fn mask(self) -> u64 {
        !0 >> (64 - self.bits)
    }

    pub(crate) const fn sign(self, negative: bool) -> u64 {
        (negative as u64) << (self.bits - 1)
    }

    const fn is_negative(self, bits: u64) -> bool {
        bits & self.sign(true) != 0
    }

    const fn largest_exponent(self) -> u64 {
        self.mask() >> (self.fraction + 1)
    }

    const fn bias(self) -> i32 {
        (self.largest_exponent() >> 1) as i32
    }

    const fn infinity(self, negative: bool) -> u64 {
        self.sign(negative) | self.largest_exponent() << self.fraction
    }

    const fn largest(self, negative: bool) -> u64 {
        self.infinity(negative) - 1
    }

    /// The bit that tells a quiet NaN from a signalling one.
    const fn quiet(self) -> u64 {
        1 << (self.fraction - 1)
    }

    const fn default_nan(self) -> u64 {
        self.infinity(false) | self.quiet()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rounding {
    /// To the nearest, of two as near to the even one.
    Even,
    Up,
    Down,
    Zero,
    /// To the nearest, of two as near to the one further from zero.
    Away,
}

impl Rounding {
    /// Whether to go to the next larger magnitude from one that is `odd`, where what was cut off has
    /// its highest bit set (`half`), or lower ones (`more`).
    const fn goes_up(self, negative: bool, odd: bool, half: bool, more: bool) -> bool {
        match self {
            Rounding::Even => half && (more || odd),
            Rounding::Away => half,
            Rounding::Up => !negative && (half || more),
            Rounding::Down => negative && (half || more),
            Rounding::Zero => false,
        }
    }
}

/// The format of an integer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Integer {
    pub(crate) signed: bool,
    /// 32 or 64.
    pub(crate) bits: u32,
}

impl Integer {
    const fn mask(self) -> u64 {
        !0 >> (64 - self.bits)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Magnitude {
    Zero,
    /// `m * 2^e`; `m` is not 0. Bit 0 of `m` may stand for everything below it, if there are at least
    /// two bits between it and the last one that is kept.
    Finite(u128, i32),
    Infinite,
}

/// Anything but a NaN.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Number {
    negative: bool,
    size: Magnitude,
}

/// A NaN's bits.
#[derive(Clone, Copy, Debug)]
struct Nan {
    bits: u64,
    quiet: bool,
}

type Value = Result<Number, Nan>;

const fn infinite(negative: bool) -> Number {
    Number {
        negative,
        size: Magnitude::Infinite,
    }
}

/// With the top bit of `m` at 125: that leaves room for a carry, and for the bits below a number that
/// is shifted down to be added to another.
const fn normal(m: u128, e: i32) -> (u128, i32) {
    let by = m.leading_zeros() as i32 - 2;
    (m << by, e - by)
}

/// Shifted down, with bit 0 set if anything was lost.
const fn shifted_down(m: u128, by: u32) -> u128 {
    if by > 127 {
        return (m != 0) as u128;
    }
    m >> by | (m & ((1 << by) - 1) != 0) as u128
}

/// `m >> by`, and of what was cut off whether the highest bit was set, and whether any other.
const fn cut(m: u128, by: u32) -> (u128, bool, bool) {
    match by {
        0 => (m, false, false),
        1..=127 => (
            m >> by,
            m >> (by - 1) & 1 != 0,
            m & ((1 << (by - 1)) - 1) != 0,
        ),
        _ => (0, false, m != 0),
    }
}

/// By value; the two zeros are equal.
fn order(a: Number, b: Number) -> Ordering {
    let key = |number: Number| match number.size {
        Magnitude::Zero => (0, 0, 0),
        Magnitude::Finite(m, e) => {
            let (m, e) = normal(m, e);
            (1, e, m)
        }
        Magnitude::Infinite => (2, 0, 0),
    };
    let is_negative = |number: Number| number.negative && number.size != Magnitude::Zero;
    match (is_negative(a), is_negative(b)) {
        (false, false) => key(a).cmp(&key(b)),
        (true, true) => key(b).cmp(&key(a)),
        (a, b) => b.cmp(&a),
    }
}

/// `n * m`; `None` for zero times infinity.
fn product(n: Number, m: Number) -> Option<Number> {
    let size = match (n.size, m.size) {
        (Magnitude::Infinite, Magnitude::Zero) | (Magnitude::Zero, Magnitude::Infinite) => {
            return None;
        }
        (Magnitude::Infinite, _) | (_, Magnitude::Infinite) => Magnitude::Infinite,
        (Magnitude::Zero, _) | (_, Magnitude::Zero) => Magnitude::Zero,
        (Magnitude::Finite(n, a), Magnitude::Finite(m, b)) => Magnitude::Finite(n * m, a + b),
    };
    Some(Number {
        negative: n.negative != m.negative,
        size,
    })
}

/// FPCR, and the FPSR bits that operations raised under it. Operands and results are the bits of
/// numbers in the format named; none may have others above.
#[derive(Debug)]
pub(crate) struct Env {
    fpcr: u32,
    pub(crate) raised: u32,
}

impl Env {
    pub(crate) const fn new(fpcr: u32) -> Env {
        Env { fpcr, raised: 0 }
    }

    /// The rounding FPCR asks for.
    pub(crate) const fn rounding(&self) -> Rounding {
        match self.fpcr >> 22 & 3 {
            0 => Rounding::Even,
            1 => Rounding::Up,
            2 => Rounding::Down,
            _ => Rounding::Zero,
        }
    }

    const fn has(&self, bits: u32) -> bool {
        self.fpcr & bits != 0
    }

    // ------------------------------------------------------------------ in and out

    fn unpack(&mut self, f: Format, bits: u64) -> Value {
        let negative = f.is_negative(bits);
        let exponent = bits >> f.fraction & f.largest_exponent();
        let fraction = bits & ((1 << f.fraction) - 1);
        let lowest = 1 - f.bias() - f.fraction as i32;
        let size = if exponent == 0 {
            let flushed = self.has(f.flushed_by);
            if flushed && fraction != 0 && f.flushed_by == fpcr::FZ {
                self.raised |= fpsr::INPUT_DENORMAL;
            }
            if flushed || fraction == 0 {
                Magnitude::Zero
            } else {
                Magnitude::Finite(fraction.into(), lowest)
            }
        } else if exponent == f.largest_exponent() && f.special {
            if fraction != 0 {
                let quiet = bits & f.quiet() != 0;
                return Err(Nan { bits, quiet });
            }
            Magnitude::Infinite
        } else {
            Magnitude::Finite(
                (fraction | 1 << f.fraction).into(),
                lowest + exponent as i32 - 1,
            )
        };
        Ok(Number { negative, size })
    }

    /// The operands as numbers, or the NaN that is the result: the first signalling one, or else the
    /// first.
    fn numbers<const N: usize>(
        &mut self,
        f: Format,
        operands: [Value; N],
    ) -> Result<[Number; N], u64> {
        let mut numbers = [infinite(false); N];
        let mut nan: Option<Nan> = None;
        for (to, operand) in numbers.iter_mut().zip(operands) {
            match operand {
                Ok(number) => *to = number,
                Err(new) => {
                    if nan.is_none_or(|old| old.quiet && !new.quiet) {
                        nan = Some(new);
                    }
                }
            }
        }
        let Some(nan) = nan else {
            return Ok(numbers);
        };
        if !nan.quiet {
            self.raised |= fpsr::INVALID;
        }
        Err(if self.has(fpcr::DN) {
            f.default_nan()
        } else {
            nan.bits | f.quiet()
        })
    }

    fn invalid(&mut self, f: Format) -> u64 {
        self.raised |= fpsr::INVALID;
        f.default_nan()
    }

    /// A number in the format, rounded as FPCR says.
    fn pack(&mut self, f: Format, number: Number) -> u64 {
        let by = self.rounding();
        self.pack_by(f, number, by)
    }

    fn pack_by(&mut self, f: Format, Number { negative, size }: Number, by: Rounding) -> u64 {
        let (m, e) = match size {
            Magnitude::Zero => return f.sign(negative),
            Magnitude::Infinite => return f.infinity(negative),
            Magnitude::Finite(m, e) => (m, e),
        };
        let exponent = e + 127 - m.leading_zeros() as i32;
        let least = 1 - f.bias();
        // ARM looks at the value before it is rounded, and so does flushing.
        let tiny = exponent < least;
        if tiny && self.has(f.flushed_by) {
            self.raised |= fpsr::UNDERFLOW;
            return f.sign(negative);
        }
        let last = exponent.max(least) - f.fraction as i32;
        let (kept, half, more) = if last < e {
            (m << (e - last), false, false)
        } else {
            cut(m, (last - e) as u32)
        };
        let inexact = half || more;
        let kept = kept + u128::from(by.goes_up(negative, kept & 1 != 0, half, more));
        // The leading 1 adds one to the exponent, and so does a carry out of the fraction.
        let below = (exponent.max(least) - least) as u128;
        let bits = kept + (below << f.fraction);
        if tiny && inexact {
            self.raised |= fpsr::UNDERFLOW;
        }
        if !f.special {
            if bits >= 1 << (f.bits - 1) {
                self.raised |= fpsr::INVALID;
                return f.sign(negative) | f.mask() >> 1;
            }
        } else if bits >= f.infinity(false).into() {
            self.raised |= fpsr::OVERFLOW | fpsr::INEXACT;
            // What goes up from any magnitude goes past the largest too.
            return if by.goes_up(negative, true, true, true) {
                f.infinity(negative)
            } else {
                f.largest(negative)
            };
        }
        if inexact {
            self.raised |= fpsr::INEXACT;
        }
        f.sign(negative) | bits as u64
    }

    // ------------------------------------------------------------------ arithmetic

    pub(crate) fn add(&mut self, f: Format, n: u64, m: u64) -> u64 {
        let operands = [self.unpack(f, n), self.unpack(f, m)];
        match self.numbers(f, operands) {
            Ok([n, m]) => self.sum(f, n, m),
            Err(nan) => nan,
        }
    }

    pub(crate) fn sub(&mut self, f: Format, n: u64, m: u64) -> u64 {
        let operands = [self.unpack(f, n), self.unpack(f, m)];
        match self.numbers(f, operands) {
            Ok([n, m]) => {
                let negative = !m.negative;
                self.sum(f, n, Number { negative, ..m })
            }
            Err(nan) => nan,
        }
    }

    fn sum(&mut self, f: Format, n: Number, m: Number) -> u64 {
        // The sign of a zero that is the sum of two unlike numbers.
        let down = self.rounding() == Rounding::Down;
        let sum = match (n.size, m.size) {
            (Magnitude::Infinite, Magnitude::Infinite) if n.negative != m.negative => {
                return self.invalid(f);
            }
            (Magnitude::Infinite, _) => n,
            (_, Magnitude::Infinite) => m,
            (Magnitude::Zero, Magnitude::Zero) => Number {
                negative: if n.negative == m.negative {
                    n.negative
                } else {
                    down
                },
                size: Magnitude::Zero,
            },
            (_, Magnitude::Zero) => n,
            (Magnitude::Zero, _) => m,
            (Magnitude::Finite(a, d), Magnitude::Finite(b, e)) => {
                let ((a, d), (b, e)) = (normal(a, d), normal(b, e));
                let (a, b, e) = if d >= e {
                    (a, shifted_down(b, (d - e) as u32), d)
                } else {
                    (shifted_down(a, (e - d) as u32), b, e)
                };
                let (negative, size) = if n.negative == m.negative {
                    (n.negative, a + b)
                } else if a > b {
                    (n.negative, a - b)
                } else if b > a {
                    (m.negative, b - a)
                } else {
                    return f.sign(down);
                };
                Number {
                    negative,
                    size: Magnitude::Finite(size, e),
                }
            }
        };
        self.pack(f, sum)
    }

    pub(crate) fn mul(&mut self, f: Format, n: u64, m: u64) -> u64 {
        let operands = [self.unpack(f, n), self.unpack(f, m)];
        match self.numbers(f, operands) {
            Ok([n, m]) => match product(n, m) {
                Some(product) => self.pack(f, product),
                None => self.invalid(f),
            },
            Err(nan) => nan,
        }
    }

    /// `a + n * m`, rounded once.
    pub(crate) fn mul_add(&mut self, f: Format, a: u64, n: u64, m: u64) -> u64 {
        let operands = [self.unpack(f, a), self.unpack(f, n), self.unpack(f, m)];
        if let [Err(Nan { quiet: true, .. }), Ok(n), Ok(m)] = operands
            && product(n, m).is_none()
        {
            // The one place where an invalid operation wins over a NaN.
            return self.invalid(f);
        }
        match self.numbers(f, operands) {
            Ok([a, n, m]) => match product(n, m) {
                Some(product) => self.sum(f, a, product),
                None => self.invalid(f),
            },
            Err(nan) => nan,
        }
    }

    pub(crate) fn div(&mut self, f: Format, n: u64, m: u64) -> u64 {
        let operands = [self.unpack(f, n), self.unpack(f, m)];
        let [n, m] = match self.numbers(f, operands) {
            Ok(numbers) => numbers,
            Err(nan) => return nan,
        };
        let size = match (n.size, m.size) {
            (Magnitude::Infinite, Magnitude::Infinite) | (Magnitude::Zero, Magnitude::Zero) => {
                return self.invalid(f);
            }
            (Magnitude::Infinite, _) => Magnitude::Infinite,
            (Magnitude::Zero, _) | (_, Magnitude::Infinite) => Magnitude::Zero,
            (Magnitude::Finite(..), Magnitude::Zero) => {
                self.raised |= fpsr::DIVISION_BY_ZERO;
                Magnitude::Infinite
            }
            (Magnitude::Finite(a, d), Magnitude::Finite(b, e)) => {
                // `b` has 53 bits at most, so the quotient has more than 70.
                let (a, d) = normal(a, d);
                let lost = u128::from(!a.is_multiple_of(b));
                Magnitude::Finite((a / b) | lost, d - e)
            }
        };
        let negative = n.negative != m.negative;
        self.pack(f, Number { negative, size })
    }

    pub(crate) fn sqrt(&mut self, f: Format, n: u64) -> u64 {
        let operand = self.unpack(f, n);
        let [n] = match self.numbers(f, [operand]) {
            Ok(numbers) => numbers,
            Err(nan) => return nan,
        };
        let size = match n.size {
            Magnitude::Zero => Magnitude::Zero,
            _ if n.negative => return self.invalid(f),
            Magnitude::Infinite => Magnitude::Infinite,
            Magnitude::Finite(m, e) => {
                // An operand has 53 bits, so those that are shifted out are zeros.
                let (m, e) = normal(m, e);
                let odd = e & 1;
                let (m, e) = (m >> odd, e + odd);
                let root = m.isqrt();
                let lost = u128::from(root * root != m);
                Magnitude::Finite(root | lost, e / 2)
            }
        };
        self.pack(f, Number { size, ..n })
    }

    /// The larger or the smaller of two. `number`: a quiet NaN gives way to a number.
    pub(crate) fn extreme(&mut self, f: Format, n: u64, m: u64, max: bool, number: bool) -> u64 {
        let mut operands = [self.unpack(f, n), self.unpack(f, m)];
        if number {
            let quiet = operands.map(|operand| matches!(operand, Err(Nan { quiet: true, .. })));
            if quiet[0] != quiet[1] {
                operands[usize::from(quiet[1])] = Ok(infinite(max));
            }
        }
        let [n, m] = match self.numbers(f, operands) {
            Ok(numbers) => numbers,
            Err(nan) => return nan,
        };
        let first = match order(n, m) {
            // The zeros differ in their signs.
            Ordering::Equal => n.negative != max,
            Ordering::Greater => max,
            Ordering::Less => !max,
        };
        self.pack(f, if first { n } else { m })
    }

    /// `None`: they are unordered. `signal`: a quiet NaN is invalid too.
    pub(crate) fn compare(&mut self, f: Format, n: u64, m: u64, signal: bool) -> Option<Ordering> {
        let operands = [self.unpack(f, n), self.unpack(f, m)];
        if let [Ok(n), Ok(m)] = operands {
            return Some(order(n, m));
        }
        let signals = |operand| matches!(operand, Err(Nan { quiet: false, .. }));
        if signal || operands.into_iter().any(signals) {
            self.raised |= fpsr::INVALID;
        }
        None
    }

    // ------------------------------------------------------------------ to integers and back

    /// A finite magnitude as an integer, and whether that is inexact. One that no integer format holds
    /// is only as large as that.
    fn whole(number: Number, by: Rounding) -> (u128, bool) {
        let (m, e) = match number.size {
            Magnitude::Zero => return (0, false),
            Magnitude::Infinite => return (u128::MAX, false),
            Magnitude::Finite(m, e) => (m, e),
        };
        if e >= 0 {
            return (if e > 64 { u128::MAX } else { m << e }, false);
        }
        let (kept, half, more) = cut(m, e.unsigned_abs());
        let up = by.goes_up(number.negative, kept & 1 != 0, half, more);
        (kept + u128::from(up), half || more)
    }

    /// An integer that the format holds.
    fn pack_whole(&mut self, f: Format, negative: bool, whole: u128) -> u64 {
        let size = if whole == 0 {
            Magnitude::Zero
        } else {
            Magnitude::Finite(whole, 0)
        };
        self.pack(f, Number { negative, size })
    }

    /// The nearest integer, in the same format. `exact`: tells of an inexact result.
    pub(crate) fn round(&mut self, f: Format, n: u64, by: Rounding, exact: bool) -> u64 {
        let operand = self.unpack(f, n);
        let number = match self.numbers(f, [operand]) {
            Ok([number]) => number,
            Err(nan) => return nan,
        };
        match number.size {
            Magnitude::Finite(_, e) if e < 0 => {
                let (whole, inexact) = Env::whole(number, by);
                if exact && inexact {
                    self.raised |= fpsr::INEXACT;
                }
                self.pack_whole(f, number.negative, whole)
            }
            // An integer already.
            _ => self.pack(f, number),
        }
    }

    /// The nearest integer if it is one of `bits` bits with a sign, else the least of those.
    pub(crate) fn round_within(&mut self, f: Format, n: u64, by: Rounding, bits: u32) -> u64 {
        let least = 1 << (bits - 1);
        let Ok(number) = self.unpack(f, n) else {
            self.raised |= fpsr::INVALID;
            return self.pack_whole(f, true, least);
        };
        let (whole, inexact) = Env::whole(number, by);
        if whole > least || whole == least && !number.negative {
            self.raised |= fpsr::INVALID;
            return self.pack_whole(f, true, least);
        }
        if inexact {
            self.raised |= fpsr::INEXACT;
        }
        self.pack_whole(f, number.negative, whole)
    }

    /// `n * 2^point` as an integer, or the nearest there is. A NaN gives 0.
    pub(crate) fn integer_of(
        &mut self,
        f: Format,
        n: u64,
        by: Rounding,
        to: Integer,
        point: u32,
    ) -> u64 {
        let Ok(mut number) = self.unpack(f, n) else {
            self.raised |= fpsr::INVALID;
            return 0;
        };
        if let Magnitude::Finite(_, e) = &mut number.size {
            *e += point as i32;
        }
        let (whole, inexact) = Env::whole(number, by);
        let half = 1 << (to.bits - 1);
        let largest = match (to.signed, number.negative) {
            (true, true) => half,
            (true, false) => half - 1,
            (false, true) => 0,
            (false, false) => to.mask().into(),
        };
        if whole > largest {
            self.raised |= fpsr::INVALID;
        } else if inexact {
            self.raised |= fpsr::INEXACT;
        }
        let whole = whole.min(largest) as u64;
        let signed = if number.negative {
            whole.wrapping_neg()
        } else {
            whole
        };
        signed & to.mask()
    }

    /// `x * 2^-point`; of `x` only the integer's bits count.
    pub(crate) fn float_of(&mut self, f: Format, x: u64, from: Integer, point: u32) -> u64 {
        let x = x & from.mask();
        let negative = from.signed && x >> (from.bits - 1) != 0;
        let whole = if negative {
            x.wrapping_neg() & from.mask()
        } else {
            x
        };
        let size = if whole == 0 {
            Magnitude::Zero
        } else {
            Magnitude::Finite(whole.into(), -(point as i32))
        };
        self.pack(f, Number { negative, size })
    }

    /// The low 32 bits of a double's integer part, and whether they are all of its value.
    pub(crate) fn low_integer_of(&mut self, n: u64) -> (u32, bool) {
        let Ok(number) = self.unpack(DOUBLE, n) else {
            self.raised |= fpsr::INVALID;
            return (0, false);
        };
        let Magnitude::Finite(_, e) = number.size else {
            if number.size == Magnitude::Infinite {
                self.raised |= fpsr::INVALID;
            }
            // Neither infinity, nor -0, nor a number flushed to zero is the integer 0.
            return (0, n == 0);
        };
        let (whole, inexact) = Env::whole(number, Rounding::Zero);
        let half = 1 << 31;
        let fits = whole < half || whole == half && number.negative;
        if !fits {
            self.raised |= fpsr::INVALID;
        } else if inexact {
            self.raised |= fpsr::INEXACT;
        }
        // From 2^32 on the last bit counts for more than an integer has.
        let low = if e >= 32 { 0 } else { whole as u32 };
        let low = if number.negative {
            low.wrapping_neg()
        } else {
            low
        };
        (low, fits && !inexact)
    }

    // ------------------------------------------------------------------ between formats

    pub(crate) fn convert(&mut self, from: Format, to: Format, bits: u64) -> u64 {
        let (from, to) = (self.converted(from), self.converted(to));
        let negative = from.is_negative(bits);
        match self.unpack(from, bits) {
            Err(nan) => {
                if !nan.quiet || !to.special {
                    self.raised |= fpsr::INVALID;
                }
                if !to.special {
                    return to.sign(negative);
                }
                if self.has(fpcr::DN) {
                    return to.default_nan();
                }
                // The highest bits stay the highest.
                let fraction = bits << (64 - from.fraction) >> (64 - to.fraction);
                to.sign(negative) | to.default_nan() | fraction
            }
            Ok(Number {
                size: Magnitude::Infinite,
                ..
            }) if !to.special => {
                self.raised |= fpsr::INVALID;
                to.sign(negative) | to.mask() >> 1
            }
            Ok(number) => self.pack(to, number),
        }
    }

    /// The format as conversions between formats see it: half precision is never flushed, and may be
    /// the alternative one.
    fn converted(&self, f: Format) -> Format {
        if f.flushed_by != fpcr::FZ16 {
            return f;
        }
        Format {
            flushed_by: 0,
            special: !self.has(fpcr::AHP),
            ..f
        }
    }
}

#[cfg(test)]
mod tests;
