//! Measures the decoder on one core, on instruction words from a file or on a mix of all encodings.
//!
//! ```sh
//! cargo run --profile dist -p a64-tests --bin decode-speed [FILE]
//! ```
//!
//! FILE is little-endian A64 code, such as the text of a compiled program.

use std::error::Error;
use std::hint::black_box;
use std::time::Instant;
use std::{env, fs};

use a64::decode;
use a64_tests::random::Random;
use a64_tests::table::Table;

const WORDS: usize = 1 << 20;
const ROUNDS: u32 = 64;

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<u32> = match env::args().nth(1) {
        Some(file) => {
            let bytes = fs::read(&file).map_err(|e| format!("reading {file}: {e}"))?;
            let words = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_le_bytes(*b));
            words.take(WORDS).collect()
        }
        None => {
            let table = Table::new();
            let known: Vec<_> = table.leaves.iter().filter(|leaf| leaf.decoded()).collect();
            let mut random = Random(1);
            let mut instance = || {
                let leaf = &known[random.below(known.len() as u64) as usize];
                random.word() & !(leaf.mask | leaf.loose) | leaf.value
            };
            (0..WORDS).map(|_| instance()).collect()
        }
    };
    let mut best = f64::INFINITY;
    for _ in 0..ROUNDS {
        let start = Instant::now();
        for &word in &words {
            black_box(decode(black_box(word)));
        }
        best = best.min(start.elapsed().as_secs_f64());
    }
    let each = best / words.len() as f64;
    println!(
        "{:.2} ns each, {:.0} million a second",
        each * 1e9,
        1e-6 / each
    );
    Ok(())
}
