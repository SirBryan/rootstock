//! 32 calls deep and back.

use crate::Room;

macro_rules! chain {
    ($name:ident $depth:literal) => {
        #[inline(never)]
        fn $name(x: u64) -> u64 { x ^ $depth }
    };
    ($name:ident $depth:literal, $next:ident $below:literal $($rest:tt)*) => {
        #[inline(never)]
        fn $name(x: u64) -> u64 { $next(x.wrapping_add($depth)).wrapping_mul(3).wrapping_add(x) }
        chain!($next $below $($rest)*);
    };
}

chain!(first 32, f31 31, f30 30, f29 29, f28 28, f27 27, f26 26, f25 25, f24 24, f23 23, f22 22, f21 21, f20 20,
    f19 19, f18 18, f17 17, f16 16, f15 15, f14 14, f13 13, f12 12, f11 11, f10 10, f9 9, f8 8, f7 7, f6 6, f5 5,
    f4 4, f3 3, f2 2, f1 1, f0 0);

pub(crate) fn run(_: &mut Room<'_>) -> u64 {
    (0..1_000_000).fold(0, |r: u64, i| r.wrapping_add(first(r.wrapping_add(i))))
}
