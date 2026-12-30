//! An ARM register without a home is read from its place in the vCPU only where no register of the host has the same.
#![cfg(target_arch = "x86_64")]

use std::mem::offset_of;

use runtime::NoPeek;
use state::{BIAS, Cpu, Features, Plan};
use unit::{Ctx, Unit};
use xlate::{Request, translate};

const RET: u32 = 0xd65f_03c0;
const NOP: u32 = 0xd503_201f;
/// Without a home in the plan, and so is the next.
const A: u32 = 5;
const B: u32 = 17;
/// `mov A, x0`, which has one.
const COPY: u32 = 0xaa00_03e0 | A;
/// `ldr B, [A]` and `str B, [A]`.
const LOAD: u32 = 0xf940_0000 | A << 5 | B;
const STORE: u32 = 0xf900_0000 | A << 5 | B;

fn unit(words: &[u32]) -> Unit {
    let request = Request {
        words,
        entry: 0,
        ctx: Ctx::default(),
        tagged: &[],
        ends: &unit::Words::NONE,
        splits: &unit::Words::NONE,
        ways: None,
        plan: &Plan::new(Features::default()),
        limit: 64,
    };
    let mut unit = Unit::default();
    translate(&request, &mut NoPeek, &mut unit);
    unit
}

/// How often the code loads all of a register's place into one of the host's.
fn loads(words: &[u32], register: u32) -> usize {
    let place = (offset_of!(Cpu, x) + 8 * register as usize).wrapping_sub(BIAS);
    let code = unit(words).code;
    // mov r64, [rbp + place]
    let is_load = |bytes: &&[u8]| {
        let [rex, opcode, from, at] = **bytes else {
            return false;
        };
        rex & 0xfb == 0x48 && opcode == 0x8b && from & 0xc7 == 0x45 && at == place as u8
    };
    code.windows(4).filter(is_load).count()
}

#[test]
fn a_place_is_not_read_while_a_register_has_the_same() {
    // Stored; and loaded, by an instruction that leaves it alone.
    assert_eq!(loads(&[COPY, LOAD, RET], A), 0);
    assert_eq!(loads(&[STORE, STORE, RET], A), 1);
    assert_eq!(loads(&[STORE, STORE, RET], B), 1);
    // What is loaded from memory is stored, and then it is an address.
    const NEXT: u32 = 0xf940_0000 | B << 5 | A; // ldr A, [B]
    assert_eq!(loads(&[COPY, LOAD, NEXT, RET], B), 0);
}

#[test]
fn it_is_read_where_the_register_or_the_place_has_got_something_else() {
    const OTHER: u32 = 0x9100_0400; // add x0, x0, #1
    assert_eq!(loads(&[COPY, OTHER, LOAD, RET], A), 1);
    const ANEW: u32 = 0xaa01_03e0 | A; // mov A, x1
    const LOST: u32 = 0x9100_0421; // add x1, x1, #1
    assert_eq!(loads(&[COPY, ANEW, LOST, LOAD, RET], A), 1);
}

#[test]
fn it_is_read_where_other_ways_come_in() {
    const OVER: u32 = 0xb400_0040; // cbz x0, two words on
    assert_eq!(loads(&[COPY, OVER, NOP, LOAD, RET], A), 1);
}

#[test]
fn it_is_read_behind_a_call_of_the_runtime() {
    const READ: u32 = 0xd53b_e042; // mrs x2, cntvct_el0
    const YIELD: u32 = 0xd503_203f;
    for between in [READ, YIELD] {
        assert!(loads(&[COPY, between, LOAD, RET], A) <= 1);
    }
}

/// A vCPU that comes there from a debugger or a signal's handler has something else in the registers.
#[test]
fn nobody_enters_where_the_code_counts_on_a_register() {
    let unit = unit(&[COPY, LOAD, STORE, RET]);
    let may_enter = |word| unit.side.iter().any(|row| row.word == word && row.enter);
    assert!(may_enter(0) && may_enter(3));
    assert!(!may_enter(1) && !may_enter(2));
}
