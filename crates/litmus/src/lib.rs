//! Litmus tests: small programs for two to four vCPUs that share memory, and what they may not find there
//! by ARM's rules for the order of memory.
//!
//! A [`Shape`] says who stores and loads what, and which outcome is wrong. Each vCPU has several [`Way`]s to
//! do its part, one for every instruction that keeps the order the shape needs, and any of them goes with
//! any of the others: [`Shape::variants`] of them. What a shape forbids follows from the architecture's
//! rules alone; a real chip shows only that it was not too strict.
//!
//! Whoever runs one gives each vCPU [`Shape::code`] and [`Shape::registers`], starts them all, and looks at
//! the [`Round`]s they leave. In every round the vCPUs meet, wait some instructions, each its own number of
//! them, and do their parts at once.
#![no_std]

mod shapes;
mod ways;

pub use shapes::SHAPES;

/// At most so many vCPUs take part.
pub const VCPUS: usize = 4;

/// One way to do what a list of `ways` says.
pub struct Way {
    pub name: &'static str,
    words: &'static [u32],
}

/// The places in memory. Each but `XHigh` has cache lines of its own.
#[derive(Clone, Copy)]
enum Place {
    X,
    /// The 8 bytes behind the first 8 of `X`.
    XHigh,
    Y,
    Z,
}

/// What one vCPU does: `x6` is `first`, `x7` is `second`, and `x3` and `x4` are the values.
struct Part {
    first: Place,
    second: Place,
    values: [u64; 2],
    ways: &'static [Way],
}

/// What a round left: the answers of each vCPU, `x10` and `x11`, and then what is in memory.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Round {
    pub answers: [[u64; 2]; VCPUS],
    pub x: [u64; 2],
    pub y: u64,
    pub z: u64,
}

pub struct Shape {
    pub name: &'static str,
    parts: &'static [Part],
    /// Where `X` is, in bytes from the start of its cache line of 128, the last of a page.
    offsets: &'static [u8],
    /// Whether an outcome is the one that the shape asks about.
    pub is_it: fn(&Round) -> bool,
    /// ARM allows that outcome. So it says whether the vCPUs meet at all, not whether they are right.
    pub allowed: bool,
}

/// The bytes of memory that a run has. They start as zeros, and as [`BEFORE_END`] says.
pub const SHARED: usize = 2048;
/// So many bytes before the end of a page the memory begins: `X`'s line is the last one there, and what goes over its end is in the
/// next page.
pub const BEFORE_END: usize = LINE as usize;

const Y: u64 = 256;
const Z: u64 = 512;
/// A line for each vCPU that nobody else uses.
const OWN: u64 = 768;
/// How often each vCPU has come to a point where all meet.
const TURNS: u64 = 1280;
const LINE: u64 = 128;

/// Where a vCPU reaches the memory.
#[derive(Clone, Copy)]
pub struct Reach {
    /// The memory of [`SHARED`] bytes, for what the vCPUs need to meet.
    pub shared: u64,
    /// The same memory for what is tested, maybe at another address.
    pub tested: u64,
    /// The first of as many [`Round`]s as there are to be.
    pub rounds: u64,
}

/// How a vCPU starts: X0 to X27.
pub type Registers = [u64; 28];

/// The most words that [`Shape::code`] gives.
pub const WORDS: usize = 128;

/// One choice of the ways, from 0 to [`Shape::variants`].
type Choice = usize;

impl Shape {
    #[must_use]
    pub fn vcpus(&self) -> usize {
        self.parts.len()
    }

    #[must_use]
    pub fn variants(&self) -> usize {
        self.parts
            .iter()
            .map(|part| part.ways.len())
            .product::<usize>()
            * self.offsets.len()
    }

    /// Up to `most` of the variants, different ones for each `first`.
    pub fn some(&self, most: usize, first: usize) -> impl Iterator<Item = Choice> + use<> {
        let all = self.variants();
        let step = golden(all);
        (0..most.min(all)).map(move |n| (first * most + n) * step % all)
    }

    /// Each vCPU's way, and the offset of `X`.
    fn chosen(&self, mut choice: Choice) -> ([Option<&'static Way>; VCPUS], u64) {
        let offset = self.offsets.get(choice % self.offsets.len());
        choice /= self.offsets.len();
        let mut ways = [None; VCPUS];
        for (part, way) in self.parts.iter().zip(&mut ways) {
            *way = part.ways.get(choice % part.ways.len());
            choice /= part.ways.len();
        }
        (ways, offset.copied().unwrap_or(0).into())
    }

    /// The names of the ways, and the offset.
    #[must_use]
    pub fn describe(&self, choice: Choice) -> ([&'static str; VCPUS], u64) {
        let (ways, offset) = self.chosen(choice);
        (ways.map(|way| way.map_or("", |way| way.name)), offset)
    }

    /// Writes what this vCPU runs, and returns how many words it is. It returns by RET.
    pub fn code(&self, choice: Choice, vcpu: usize, to: &mut [u32; WORDS]) -> usize {
        let way = self.chosen(choice).0.get(vcpu).copied().flatten();
        let own = way.map_or(&[][..], |way| way.words);
        let all = DRIVER.iter().chain(own).chain(&[RET]);
        to.iter_mut().zip(all).map(|(to, word)| *to = *word).count()
    }

    /// The registers it starts with. `count` is how many rounds, not 0.
    #[must_use]
    pub fn registers(&self, choice: Choice, vcpu: usize, count: u64, reach: Reach) -> Registers {
        let offset = self.chosen(choice).1;
        let Reach { shared, tested, .. } = reach;
        let number = vcpu as u64;
        let at = |place| match place {
            Place::X => tested + offset,
            Place::XHigh => tested + offset + 8,
            Place::Y => tested + Y,
            Place::Z => tested + Z,
        };
        let mut x = [0; 28];
        (x[0], x[1], x[2]) = (shared + offset, shared + Y, shared + Z);
        if let Some(part) = self.parts.get(vcpu) {
            [x[3], x[4]] = part.values;
            (x[6], x[7]) = (at(part.first), at(part.second));
        }
        x[5] = tested + OWN + number * LINE;
        x[19] = count;
        x[20] = reach.rounds + number * 16;
        // Any but 0, and another for each vCPU.
        x[21] = (number + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ choice as u64;
        x[22] = shared + TURNS + number * LINE;
        x[23] = shared + TURNS;
        x[25] = self.parts.len() as u64;
        x[26] = number;
        x[27] = shared;
        x
    }
}

const RET: u32 = 0xd65f_03c0;

/// What is around each way, which it calls: the round's start and end. The comments are what an assembler
/// makes the words from.
///
/// The first vCPU zeroes the memory; then some of the CPUs read some of it, so that it is in one cache or
/// in several; then all go on together, each after a random wait.
const DRIVER: &[u32] = &[
    0xaa1e_03fc, // mov x28, x30
    0xd280_0018, // mov x24, #0
    0xb500_017a, // cbnz x26, 11
    0xa900_7f7f, // stp xzr, xzr, [x27]
    0xa901_7f7f, // stp xzr, xzr, [x27, #16]
    0xa902_7f7f, // stp xzr, xzr, [x27, #32]
    0xa903_7f7f, // stp xzr, xzr, [x27, #48]
    0xa904_7f7f, // stp xzr, xzr, [x27, #64]
    0xa905_7f7f, // stp xzr, xzr, [x27, #80]
    0xa906_7f7f, // stp xzr, xzr, [x27, #96]
    0xa907_7f7f, // stp xzr, xzr, [x27, #112]
    0xa900_7c3f, // stp xzr, xzr, [x1]
    0xa900_7c5f, // stp xzr, xzr, [x2]
    0x9400_001d, // bl 29
    0xca15_36b5, // eor x21, x21, x21, lsl #13
    0xca55_1eb5, // eor x21, x21, x21, lsr #7
    0xca15_46b5, // eor x21, x21, x21, lsl #17
    0x36a0_0055, // tbz x21, #20, 2
    0xf940_0009, // ldr x9, [x0]
    0x36a8_0055, // tbz x21, #21, 2
    0xf940_0029, // ldr x9, [x1]
    0x36b0_0055, // tbz x21, #22, 2
    0xf940_0049, // ldr x9, [x2]
    0x9400_0013, // bl 19
    0xd360_96a9, // ubfx x9, x21, #32, #6
    0xf100_0529, // subs x9, x9, #1
    0x54ff_ffe5, // b.pl -1
    0xd280_000a, // mov x10, #0
    0xd280_000b, // mov x11, #0
    0x9400_001a, // bl 26
    0xa900_2e8a, // stp x10, x11, [x20]
    0x9400_000b, // bl 11
    0xb500_00da, // cbnz x26, 6
    0xa940_2809, // ldp x9, x10, [x0]
    0xf940_002b, // ldr x11, [x1]
    0xf940_004c, // ldr x12, [x2]
    0xa904_2a89, // stp x9, x10, [x20, #64]
    0xa905_328b, // stp x11, x12, [x20, #80]
    0x9101_8294, // add x20, x20, #96
    0xf100_0673, // subs x19, x19, #1
    0x54ff_fb41, // b.ne -38
    0xd65f_0380, // ret x28
    0xd503_3bbf, // dmb ish
    0x9100_0718, // add x24, x24, #1
    0xc89f_fed8, // stlr x24, [x22]
    0xaa17_03ec, // mov x12, x23
    0xaa19_03ed, // mov x13, x25
    0xc8df_fd8e, // ldar x14, [x12]
    0xeb18_01df, // cmp x14, x24
    0x54ff_ffc3, // b.lo -2
    0x9102_018c, // add x12, x12, #128
    0xf100_05ad, // subs x13, x13, #1
    0x54ff_ff61, // b.ne -5
    0xd503_3bbf, // dmb ish
    0xd65f_03c0, // ret
];

/// The golden section of `all`, or the first number behind it that has no factor in common with `all`. By such steps none
/// comes twice, and the first few lie evenly among all, so that each vCPU's ways are all among them. By one prime for every shape the
/// steps of some fell beside each other: of the 20 pairs of loads for a message, the programs of `bare` never ran 13.
fn golden(all: usize) -> usize {
    let mut step = all * 618 / 1000 + 1;
    while !has_no_common_factor(step, all) {
        step += 1;
    }
    step
}

fn has_no_common_factor(mut a: usize, mut b: usize) -> bool {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_round_is_as_long_as_the_code_takes_it_for() {
        assert_eq!(size_of::<Round>(), 96);
    }

    #[test]
    fn all_code_has_room() {
        for shape in SHAPES {
            for choice in 0..shape.variants() {
                for vcpu in 0..shape.vcpus() {
                    let mut words = [0; WORDS];
                    let count = shape.code(choice, vcpu, &mut words);
                    assert_eq!(words[count - 1], RET, "{}", shape.name);
                }
            }
        }
    }

    /// `order` is eight programs, and each runs 12 variants of a shape.
    #[test]
    fn the_programs_of_bare_run_every_way_and_place() {
        extern crate std;
        use std::collections::BTreeSet;
        for shape in SHAPES {
            let chosen = (0..8).flat_map(|program| shape.some(12, program));
            let chosen: std::vec::Vec<_> = chosen.map(|choice| shape.chosen(choice)).collect();
            let places: BTreeSet<_> = chosen.iter().map(|&(_, offset)| offset).collect();
            assert_eq!(places.len(), shape.offsets.len(), "{}", shape.name);
            for (vcpu, part) in shape.parts.iter().enumerate() {
                let ways = chosen.iter().filter_map(|(ways, _)| ways[vcpu]);
                let ways: BTreeSet<_> = ways.map(core::ptr::from_ref).collect();
                assert_eq!(ways.len(), part.ways.len(), "{}, {vcpu}", shape.name);
            }
        }
    }

    #[test]
    fn no_variant_comes_twice() {
        extern crate std;
        for shape in SHAPES {
            let all = shape.variants();
            let some: std::collections::BTreeSet<_> = shape.some(all, 0).collect();
            assert_eq!(some.len(), all, "{}", shape.name);
        }
    }
}
