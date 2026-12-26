//! Five bodies that attract each other, in `f64`.

use core::hint::black_box;

use crate::Room;

#[derive(Clone, Copy)]
struct Body {
    at: [f64; 3],
    speed: [f64; 3],
    mass: f64,
}

const fn body(at: [f64; 3], speed: [f64; 3], mass: f64) -> Body {
    Body { at, speed, mass }
}

const BODIES: [Body; 5] = [
    body([0.0; 3], [0.0; 3], 39.478),
    body([4.841, -1.160, -0.103], [0.606, 2.811, -0.025], 0.0376),
    body([8.343, 4.124, -0.403], [-1.010, 1.825, 0.0084], 0.0112),
    body([12.894, -15.111, -0.223], [1.082, 0.868, -0.0108], 0.0017),
    body([15.379, -25.919, 0.179], [0.979, 0.594, -0.0347], 0.0020),
];

/// By Newton's method, as `core` has no square root.
#[inline(always)]
fn root(x: f64) -> f64 {
    let mut root = f64::from_bits((x.to_bits() >> 1) + 0x1ff7_a3bf_c55d_1234);
    for _ in 0..3 {
        root = 0.5 * (root + x / root);
    }
    root
}

#[inline(never)]
fn advance(bodies: &mut [Body; 5], time: f64, steps: u32) {
    for _ in 0..steps {
        for i in 0..5 {
            for j in i + 1..5 {
                let (a, b) = (bodies[i], bodies[j]);
                let apart = [0, 1, 2].map(|k| a.at[k] - b.at[k]);
                let square = apart[0] * apart[0] + apart[1] * apart[1] + apart[2] * apart[2];
                let pull = time / (square * root(square));
                for (k, apart) in apart.into_iter().enumerate() {
                    bodies[i].speed[k] -= apart * b.mass * pull;
                    bodies[j].speed[k] += apart * a.mass * pull;
                }
            }
        }
        for body in &mut *bodies {
            for (at, speed) in body.at.iter_mut().zip(body.speed) {
                *at += time * speed;
            }
        }
    }
}

pub(crate) fn run(_: &mut Room<'_>) -> u64 {
    let mut bodies = black_box(BODIES);
    advance(&mut bodies, 0.01, 200_000);
    let sum = bodies
        .iter()
        .fold(0.0, |sum, body| sum + body.at[0] * 3.0 + body.speed[1]);
    (sum * 1e6) as i64 as u64
}
