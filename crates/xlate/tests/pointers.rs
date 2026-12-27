//! Stubs through which one library calls another: a pointer from memory, and a branch to where it leads. A unit has a
//! straight way to where it led when the unit was made, and has to be right for every other one.
#![cfg(target_arch = "x86_64")]

use std::cell::RefCell;
use std::rc::Rc;

use a64_tests::case::Case;
use a64_tests::compare::{compare_changed, compare_program};
use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::Tester;
use runtime::{Hints, Host, Peek, Reach, Translate, Undone};
use state::{Cpu, Features, Plan, Vcpu};
use unit::{Ctx, Reloc, Stub, Unit};

/// Where the pointer is, in the window.
const POINTER: usize = 0x340;

/// `adrp`, from the word at `at` to the window's page.
fn adrp(register: u32, at: usize) -> u32 {
    let from = CODE_AT + at as u64 * 4;
    let pages = ((WINDOW_AT >> 12).wrapping_sub(from >> 12) & 0x1f_ffff) as u32;
    0x9000_0000 | (pages & 3) << 29 | (pages >> 2) << 5 | register
}

const fn add(to: u32, from: u32, imm: u32) -> u32 {
    0x9100_0000 | imm << 10 | from << 5 | to
}

const fn ldr(to: u32, base: u32, at: u32) -> u32 {
    0xf940_0000 | (at / 8) << 10 | base << 5 | to
}

const fn br(register: u32) -> u32 {
    0xd61f_0000 | register << 5
}

/// The stubs, at the word `at`: as programs have them, as libraries of arm64e do (`braa x16, x17`), the same with a selector
/// loaded first, as for a message of Objective-C, and with registers that may have a host register, the base's own too.
fn stubs(at: usize) -> [Vec<u32>; 5] {
    let offset = POINTER as u32;
    [
        vec![adrp(16, at), ldr(16, 16, offset), br(16)],
        vec![
            adrp(17, at),
            add(17, 17, offset),
            ldr(16, 17, 0),
            0xd71f_0a11,
        ],
        vec![
            adrp(1, at),
            ldr(1, 1, offset + 8),
            adrp(17, at + 2),
            add(17, 17, offset),
            ldr(16, 17, 0),
            0xd71f_0a11,
        ],
        vec![adrp(8, at), ldr(1, 8, offset), br(1)],
        vec![adrp(1, at), ldr(1, 1, offset), br(1)],
    ]
}

/// Calls a stub six times. X20 counts, and X21 and X22 are the pointers that are in memory in turn, each for two calls.
/// The first function adds 1 to X0, the second 16; X19 has the window's address.
/// The window's next page has another pointer at the same place, to as far behind the first function.
fn program(stub: usize) -> Case {
    let mut words = vec![
        0xd280_00d4, // mov x20, #6
        0x9400_0008, // loop: bl stub
        0x3600_00b4, // tbz x20, #0, over the swap
        0xf901_a276, // str x22, [x19, #POINTER]
        0xaa15_03f7, // mov x23, x21
        0xaa16_03f5, // mov x21, x22
        0xaa17_03f6, // mov x22, x23
        0xf100_0694, // subs x20, x20, #1
        0x5400_0000, // b.ne loop, below
    ];
    let end = words.len();
    words[end - 1] |= ((1 - (end as i32 - 1)) as u32 & 0x7_ffff) << 5 | 1;
    words.push(0); // b, to the end
    words[1] = 0x9400_0000 | (words.len() - 1) as u32;
    words.extend(&stubs(words.len())[stub]);
    let functions = words.len();
    for imm in [1, 16] {
        words.extend([add(0, 0, imm), 0xd65f_03c0]); // ret
    }
    words[end] = 0x1400_0000 | (words.len() - end) as u32;
    let mut state = State {
        x: core::array::from_fn(|n| n as u64 * 0x1_0001),
        sp: WINDOW_AT + 0x2000,
        pc: CODE_AT,
        nzcv: 0,
        v: [0; 32],
        fpcr: 0,
        fpsr: 0,
    };
    let at = |word: usize| CODE_AT + word as u64 * 4;
    let [one, two] = [at(functions), at(functions + 2)];
    (state.x[19], state.x[21], state.x[22]) = (WINDOW_AT, one, two);
    let mut memory = Box::new([0; WINDOW_BYTES]);
    memory[POINTER..][..8].copy_from_slice(&one.to_le_bytes());
    memory[POINTER + 4096..][..8].copy_from_slice(&(one + 4096).to_le_bytes());
    Case {
        words,
        state,
        memory,
    }
}

fn tester() -> Result<Tester<Translator>, run_user::Error> {
    let plan = Plan::new(Features::default());
    Tester::new(Translator::new(plan.clone()), plan)
}

#[test]
fn a_stub_goes_where_its_pointer_leads_now() {
    let mut tester = tester().unwrap();
    for stub in 0..5 {
        let mut case = program(stub);
        let mut window = Window {
            at: WINDOW_AT,
            bytes: &mut case.memory,
        };
        let outcome = tester.run(&case.words, &mut case.state, &mut window);
        assert_eq!(outcome, Outcome::Done, "stub {stub}");
        assert_eq!(case.state.x[0], 4 + 2 * 16, "stub {stub}");
    }
}

#[test]
fn a_stub_can_be_left_and_entered_again_at_any_instruction() {
    let mut tester = tester().unwrap();
    for stub in 0..5 {
        assert_eq!(compare_program(&mut tester, &program(stub)), None);
    }
}

/// The unit has the pointer's address by its own ADRP. Who comes in behind that may bring another one, as after a jump into the
/// middle of the stub, and there may be a pointer that leads as far from its own place as the one that the unit knows.
#[test]
fn a_stub_that_is_entered_at_its_load_goes_by_the_base_register_that_is_there_then() {
    let mut tester = tester().unwrap();
    for stub in 0..5 {
        let mut case = program(stub);
        // Each place takes as long as all that comes before it, and the second call says no more than the first.
        case.words[0] = 0xd280_0034; // mov x20, #1
        assert_eq!(compare_changed(&mut tester, &case), None, "stub {stub}");
    }
}

/// Memory of which nothing is there yet.
struct Blind;

impl Peek for Blind {
    fn read(&mut self, _: i64, _: &mut [u8]) -> bool {
        false
    }
}

/// Translates as [`Translator`], and notes of each unit of a stub whether it asks for another one with another pointer.
struct Noting {
    translator: Translator,
    /// The first unit of a stub is made before the pointer's page is there.
    blind: bool,
    asks: Rc<RefCell<Vec<bool>>>,
}

impl Translate for Noting {
    fn translate(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        hints: &Hints<'_>,
        peek: &mut dyn Peek,
        out: &mut Unit,
    ) -> bool {
        let adrp = |word: u32| word & 0x9f00_0000 == 0x9000_0000;
        let is_stub = adrp(words[entry as usize]);
        let peek = if is_stub && self.blind && self.asks.borrow().is_empty() {
            &mut Blind
        } else {
            peek
        };
        let done = self
            .translator
            .translate(words, entry, ctx, hints, peek, out);
        let moved = |reloc: &Reloc| {
            matches!(
                reloc,
                Reloc::Stub {
                    id: Stub::Moved,
                    ..
                }
            )
        };
        if is_stub {
            self.asks.borrow_mut().push(out.relocs.iter().any(moved));
        }
        done
    }

    fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32) {
        self.translator.operate(number, cpu, word);
    }

    fn access(
        &mut self,
        number: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), Undone> {
        self.translator.access(number, vcpu, word, host)
    }

    fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
        self.translator.reach(vcpu, word)
    }
}

/// Runs a program with 40 calls of a stub, and gives which units of the stub asked for another one.
fn asks(stub: usize, blind: bool) -> Result<Vec<bool>, run_user::Error> {
    let plan = Plan::new(Features::default());
    let asks = Rc::<RefCell<Vec<bool>>>::default();
    let translator = Noting {
        translator: Translator::new(plan.clone()),
        blind,
        asks: asks.clone(),
    };
    let mut tester = Tester::new(translator, plan)?;
    let mut case = program(stub);
    case.words[0] = 0xd280_0514; // mov x20, #40
    let mut window = Window {
        at: WINDOW_AT,
        bytes: &mut case.memory,
    };
    let outcome = tester.run(&case.words, &mut case.state, &mut window);
    assert_eq!(outcome, Outcome::Done, "stub {stub}");
    assert_eq!(case.state.x[0], 20 + 20 * 16, "stub {stub}");
    Ok(asks.take())
}

#[test]
fn a_stub_whose_pointer_changes_again_and_again_is_made_again_once() {
    for stub in 0..5 {
        assert_eq!(asks(stub, false).unwrap(), [true, false], "stub {stub}");
    }
}

#[test]
fn a_stub_whose_pointer_was_not_there_when_it_was_made_is_made_again_once() {
    for stub in 0..5 {
        assert_eq!(asks(stub, true).unwrap(), [true, false], "stub {stub}");
    }
}
