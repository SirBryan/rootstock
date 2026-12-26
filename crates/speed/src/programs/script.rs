//! A hash of a text as a JavaScript engine makes it without a compiler: every number is a double, unless it is one of
//! the integers of 32 bits, which each result is tested for.

use core::hint::black_box;

use crate::Room;

#[derive(Clone, Copy)]
enum Number {
    Integer(i32),
    Double(f64),
}

/// ARM's conversion gives the nearest `i32` for what is no such number, and nothing says so but the way back.
#[inline(always)]
fn number(value: f64) -> Number {
    let integer = value as i32;
    if f64::from(integer) == value && (integer != 0 || value.is_sign_positive()) {
        Number::Integer(integer)
    } else {
        Number::Double(value)
    }
}

fn double(value: Number) -> f64 {
    match value {
        Number::Integer(value) => value.into(),
        Number::Double(value) => value,
    }
}

#[inline(never)]
fn multiply(a: Number, b: Number) -> Number {
    if let (Number::Integer(a), Number::Integer(b)) = (a, b)
        && let Some(product) = a.checked_mul(b)
    {
        return Number::Integer(product);
    }
    number(double(a) * double(b))
}

#[inline(never)]
fn add(a: Number, b: Number) -> Number {
    if let (Number::Integer(a), Number::Integer(b)) = (a, b)
        && let Some(sum) = a.checked_add(b)
    {
        return Number::Integer(sum);
    }
    number(double(a) + double(b))
}

/// Modulo 2 to the 32.
#[inline(never)]
fn or(a: Number, b: i32) -> Number {
    let low = match a {
        Number::Integer(a) => a,
        Number::Double(a) => a as i64 as i32,
    };
    Number::Integer(low | b)
}

pub(crate) fn run(_: &mut Room<'_>) -> u64 {
    let text = black_box(b"k4712k1905k3311k0042");
    let (mut hash, factor) = (Number::Integer(0), black_box(Number::Integer(31)));
    for _ in 0..200_000 {
        for &letter in text {
            let more = Number::Integer(letter.into());
            hash = or(add(multiply(hash, factor), more), 0);
        }
    }
    double(hash) as i64 as u64
}
