//! The product of two matrices of `f32`, as libraries for it do it: four rows by two blocks of columns at a
//! time stay in registers, and every step is a multiplication and an addition rounded once. Each CPU has
//! vector registers of its own size.

use crate::Room;
use crate::room::Random;

#[cfg(target_arch = "aarch64")]
mod block {
    use core::arch::aarch64::*;

    pub(super) type Block = float32x4_t;
    /// Numbers in a block.
    pub(super) const SIZE: usize = 4;

    #[inline(always)]
    pub(super) fn all(number: f32) -> Block {
        // SAFETY: every ARM CPU of 64 bits has it.
        unsafe { vdupq_n_f32(number) }
    }

    /// `sum + a * b`
    #[inline(always)]
    pub(super) fn add_product(sum: Block, a: Block, b: Block) -> Block {
        // SAFETY: as above.
        unsafe { vfmaq_f32(sum, a, b) }
    }
}

#[cfg(target_arch = "x86_64")]
mod block {
    use core::arch::x86_64::*;

    pub(super) type Block = __m256;
    pub(super) const SIZE: usize = 8;

    #[inline(always)]
    pub(super) fn all(number: f32) -> Block {
        // SAFETY: the program is built for a CPU that has AVX2 and FMA.
        unsafe { _mm256_set1_ps(number) }
    }

    #[inline(always)]
    pub(super) fn add_product(sum: Block, a: Block, b: Block) -> Block {
        // SAFETY: as above.
        unsafe { _mm256_fmadd_ps(a, b, sum) }
    }
}

use block::{Block, SIZE, add_product, all};

/// Rows and columns.
const COUNT: usize = 64;
/// Rows of the product that are made at once.
const ROWS: usize = 4;

/// The product's `ROWS` rows from the first of `to`, and its two blocks of columns from `column` on.
#[inline(never)]
fn multiply(
    to: &mut [[f32; COUNT]; ROWS],
    a: &[[f32; COUNT]; ROWS],
    b: &[[f32; COUNT]],
    column: usize,
) {
    let block = |from: &[f32; COUNT], at: usize| -> Block {
        let from: &[f32; SIZE] = from[at..at + SIZE].as_array().unwrap_or(&[0.0; SIZE]);
        // SAFETY: a block is as large, and any bits are one.
        unsafe { from.as_ptr().cast::<Block>().read_unaligned() }
    };
    let mut sums = [[all(0.0); 2]; ROWS];
    for (k, row) in b.iter().enumerate().take(COUNT) {
        let columns = [block(row, column), block(row, column + SIZE)];
        for (sums, a) in sums.iter_mut().zip(a) {
            let factor = all(a[k]);
            for (sum, column) in sums.iter_mut().zip(columns) {
                *sum = add_product(*sum, column, factor);
            }
        }
    }
    for (to, sums) in to.iter_mut().zip(sums) {
        // SAFETY: two blocks are as large, and are any bits.
        let sums: [f32; 2 * SIZE] = unsafe { core::mem::transmute(sums) };
        to[column..column + 2 * SIZE].copy_from_slice(&sums);
    }
}

pub(crate) fn run(_: &mut Room<'_>) -> u64 {
    let mut random = Random(9);
    let mut matrix = || {
        let mut matrix = [[0.0; COUNT]; COUNT];
        for number in matrix.as_flattened_mut() {
            *number = (random.next() % 1000) as f32 * 0.0005;
        }
        matrix
    };
    let (mut a, b, mut product) = (matrix(), matrix(), matrix());
    for _ in 0..3_000 {
        for (to, a) in product.as_chunks_mut().0.iter_mut().zip(a.as_chunks().0) {
            for column in (0..COUNT).step_by(2 * SIZE) {
                multiply(to, a, &b, column);
            }
        }
        // The next one's factor, no larger.
        for (a, product) in a.as_flattened_mut().iter_mut().zip(product.as_flattened()) {
            *a = product * 0.0625;
        }
    }
    let sum: u64 = product
        .as_flattened()
        .iter()
        .map(|n| u64::from(n.to_bits()))
        .sum();
    sum
}
