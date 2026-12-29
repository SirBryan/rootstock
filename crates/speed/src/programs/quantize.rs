//! Sums scaled to bytes, rounded and with no overflow, as neural networks, codecs and sound have it in their inner loops.

use crate::Room;
use crate::room::Random;

#[cfg(target_arch = "aarch64")]
mod block {
    #![expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each is unsafe only for a CPU without these registers"
    )]

    use core::arch::aarch64::*;

    /// Numbers in a block.
    pub(super) const SIZE: usize = 4;

    /// `from * scale / 2^by`, rounded.
    #[inline(always)]
    pub(super) fn scale(from: [i32; SIZE], scale: i32, by: i32) -> [i32; SIZE] {
        let mut to = [0; SIZE];
        // SAFETY: every ARM CPU of 64 bits has it, and both arrays have the four numbers that are read and written.
        unsafe {
            let product = vmulq_n_s32(vld1q_s32(from.as_ptr()), scale);
            vst1q_s32(to.as_mut_ptr(), vqrshlq_s32(product, vdupq_n_s32(-by)));
        }
        to
    }
}

#[cfg(target_arch = "x86_64")]
mod block {
    pub(super) const SIZE: usize = 8;

    #[inline(always)]
    pub(super) fn scale(from: [i32; SIZE], scale: i32, by: i32) -> [i32; SIZE] {
        from.map(|from| {
            let product = from.wrapping_mul(scale);
            (product >> by) + (product >> (by - 1) & 1)
        })
    }
}

use block::scale;

const COUNT: usize = 4096;

#[inline(never)]
fn to_bytes(to: &mut [u8], sums: &[i32], factor: i32, by: i32) {
    for (to, sums) in to.as_chunks_mut().0.iter_mut().zip(sums.as_chunks().0) {
        *to = scale(*sums, factor, by).map(|sum: i32| sum.clamp(0, 255) as u8);
    }
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let mut random = Random(5);
    let mut sums = [0i32; COUNT];
    for sum in &mut sums {
        *sum = (random.next() % 20_000) as i32 - 4_000;
    }
    let bytes = room.take::<u8>(COUNT);
    (0..10_000).fold(0, |all: u64, turn| {
        to_bytes(bytes, &sums, 1_000 + (turn & 7), 16);
        all.wrapping_mul(31) + u64::from(bytes[turn as usize % COUNT])
    })
}
