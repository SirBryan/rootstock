//! One file for each program.

mod deep;
mod hash;
mod interp;
mod json;
mod library;
mod lz;
mod matrix;
mod msort;
mod nbody;
mod objc;
mod picture;
mod quantize;
mod scanner;
mod script;
mod sha256;
mod simd;
mod sort;
mod strmem;
mod text;
mod tree;
mod wide;

use crate::Program;
use text::{text_markup, text_patterns};

macro_rules! all {
    ($($name:ident)*) => {
        &[$(Program { name: stringify!($name), run: $name::run }),*]
    };
}

pub(crate) const ALL: &[Program] = all![deep hash interp json library lz matrix msort nbody objc picture quantize scanner script sha256 simd sort strmem text text_markup text_patterns tree wide];
