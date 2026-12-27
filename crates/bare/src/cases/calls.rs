//! A program that calls its kernel and does nothing else, by `svc`: the example of a case.
use crate::cases::{Samples, now};
use crate::cpu::{SVC, enter, user};
use crate::mmu::{Granule, MEMORY, READ_ONLY, Tables, USER, climb, fresh, reach, use_low};

const LOW: u64 = 0x10_0000_0000;
const CALLS: u64 = 1000;
/// `svc #0`, and back to it.
const CODE: [u32; 2] = [0xd400_0001, 0x17ff_ffff];

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let tables = Tables::new(Granule::K16);
    let page = fresh(1);
    for (at, word) in (page..).step_by(4).zip(CODE) {
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(at).write_volatile(word) };
    }
    maintain!("dc cvau", reach::<u8>(page) as u64);
    maintain!("ic ialluis");
    tables.map(LOW, 3, page, MEMORY | USER | READ_ONLY);
    use_low(tables.root);

    let mut frame = user(LOW, 0, 0);
    let mut calls = || {
        let since = now();
        for _ in 0..CALLS {
            enter(&mut frame);
        }
        assert!(frame.class() == SVC, "the program did something else");
        now() - since
    };
    calls();
    let mut samples = Samples::begin("a call of the kernel, with all registers");
    while !samples.is_full() {
        samples.add(calls(), CALLS);
    }
    samples.tell();
}
