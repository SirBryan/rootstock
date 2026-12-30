//! Loops over arrays that a compiler makes vectors of.

use crate::Room;
use crate::room::Random;

const COUNT: usize = 4096;
const WIDTH: usize = 256;
const HEIGHT: usize = 66;

#[inline(never)]
fn scale_and_add(to: &mut [f32], from: &[f32], by: f32) {
    for (to, from) in to.iter_mut().zip(from) {
        *to += by * from;
    }
}

#[inline(never)]
fn transform(to: &mut [f32], from: &[f32], matrix: &[f32; 16]) {
    for (to, from) in to
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(from.as_chunks::<4>().0)
    {
        for (k, to) in to.iter_mut().enumerate() {
            *to = matrix[k] * from[0]
                + matrix[4 + k] * from[1]
                + matrix[8 + k] * from[2]
                + matrix[12 + k] * from[3];
        }
    }
}

#[inline(never)]
fn blur(to: &mut [u8], from: &[u8]) {
    for y in 1..HEIGHT - 1 {
        let row = |y: usize| &from[y * WIDTH..][..WIDTH];
        let (above, here, below) = (row(y - 1), row(y), row(y + 1));
        let to = &mut to[y * WIDTH..][..WIDTH];
        for x in 1..WIDTH - 1 {
            let sum = u32::from(here[x - 1])
                + 2 * u32::from(here[x])
                + u32::from(here[x + 1])
                + u32::from(above[x])
                + u32::from(below[x]);
            to[x] = ((sum + 3) / 6) as u8;
        }
    }
}

#[inline(never)]
fn blend(to: &mut [u32], from: &[u32]) -> u32 {
    to.iter_mut().zip(from).fold(0, |sum: u32, (to, &from)| {
        let (alpha, below) = (from >> 24, *to);
        let mix = |mask: u32| {
            ((from & mask).wrapping_mul(alpha))
                .wrapping_add((below & mask).wrapping_mul(255 - alpha))
                >> 8
                & mask
        };
        *to = mix(0xff_00ff) | mix(0xff00) | 0xff00_0000;
        sum.wrapping_add(*to)
    })
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let mut random = Random(3);
    let [a, b, c] = [0; 3].map(|_| room.take::<f32>(COUNT));
    for (a, b) in a.iter_mut().zip(&mut *b) {
        *a = (random.next() % 1000) as f32 * 0.001;
        *b = (random.next() % 1000) as f32 * 0.002;
    }
    let matrix =
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15].map(|i: u8| f32::from(i + 1) * 0.05);
    let [image, blurred] = [0; 2].map(|_| room.take::<u8>(WIDTH * HEIGHT));
    let [layer, screen] = [0; 2].map(|_| room.take::<u32>(COUNT));
    for byte in &mut *image {
        *byte = random.next() as u8;
    }
    for pixel in &mut *layer {
        *pixel = random.next() as u32;
    }
    let mut sum = 0u64;
    for _ in 0..4_000 {
        scale_and_add(a, b, 0.0001);
        transform(c, a, &matrix);
        blur(blurred, image);
        sum += u64::from(blend(screen, layer)) + u64::from(blurred[300]);
    }
    let sum = c
        .iter()
        .fold(sum, |sum, value| sum + (value * 1000.0) as u64);
    // All of the picture, once: in the loop above one byte does, for the time that it takes.
    blurred.iter().fold(sum, |sum, &byte| {
        sum.wrapping_mul(31).wrapping_add(u64::from(byte))
    })
}
