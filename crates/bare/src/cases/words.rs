//! What it takes to translate a large program's code, for each of its instructions: 32 Ki that nobody has run before, each time
//! others.
//!
//! The code is [real](CODE), so that it has the instructions, the blocks and the registers in use that compiled programs have, and it
//! never changes, so that counts of years apart compare. As nearly nothing of it runs, nothing else is timed: each function begins with a
//! `cbz` to the `ret` that begins its page, and is called with 0. Which way that goes a translator can't know, so it takes on the
//! function behind it as for any other call.
use crate::cases::common::{DATA, END, PAGE, Program, TEXT, frame_of, run_el0, write};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh, reach};

/// 128 KiB of Rootstock's own monitor for arm64 hosts as the compiler made it, but for two words: the first of each page of 16 KiB is
/// `ret`, and the first of each function `cbz x0` to that.
static CODE: &[u8] = include_bytes!("words.bin");
/// How often: so many copies take 8 MiB, which every translator has room for.
const TIMES: usize = 64;

/// Calls each function of the list at `x0`, whose entries are bytes from `x1`, up to one of 0.
const CALLS: [u32; 9] = [
    0xaa00_03f3, // mov x19, x0
    0xaa01_03f4, // mov x20, x1
    0xf840_8670, // ldr x16, [x19], #8
    0xd280_0000, // mov x0, #0
    0xb400_0090, // cbz x16, the end
    0x8b10_0290, // add x16, x20, x16
    0xd63f_0200, // blr x16
    0x17ff_fffb, // b, the ldr
    END,
];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// The words of the code and where they are.
fn words() -> impl Iterator<Item = (u64, u32)> {
    let (words, _) = CODE.as_chunks::<4>();
    (0..)
        .step_by(4)
        .zip(words.iter().map(|&word| u32::from_le_bytes(word)))
}

/// Whether this word is `cbz x0` to the beginning of its page.
const fn is_begin(at: u64, word: u32) -> bool {
    let words = (at % PAGE / 4) as u32;
    words != 0 && word == 0xb400_0000 | (words.wrapping_neg() & 0x7_ffff) << 5
}

extern "C" fn main() {
    let len = CODE.len() as u64;
    let program = Program::new(1);
    let (calls, list) = (TEXT - PAGE, fresh(1));
    program.code(calls, frame_of(0, &CALLS));
    program.data(DATA, list);
    let begins = words().filter(|&(at, word)| is_begin(at, word));
    for (to, (at, _)) in (list..list + PAGE - 8).step_by(8).zip(begins) {
        write(to, &[at as u32]);
    }

    let copies = (TEXT..).step_by(CODE.len()).zip(0..=TIMES as u32);
    for (copy, number) in copies.clone() {
        let memory = fresh(len / PAGE);
        for (at, word) in words() {
            // Words behind a `ret` that are those of no other copy: no two pages are the same.
            let is_second = at % PAGE == 4;
            write(memory + at, &[if is_second { number } else { word }]);
        }
        for at in (0..len).step_by(PAGE as usize) {
            program.code(copy + at, memory + at);
        }
        for at in (0..len).step_by(64) {
            maintain!("dc cvau", reach::<u8>(memory + at) as u64);
        }
    }
    maintain!("ic ialluis");
    program.go_first();

    let mut each = copies.map(|(copy, _)| {
        let since = now();
        run_el0(calls, DATA, copy);
        now() - since
    });
    // The first is for what is done once.
    each.next();
    let mut samples = Samples::begin("32 Ki instructions, each");
    each.for_each(|took| samples.add(took, len / 4));
    samples.tell();
}
