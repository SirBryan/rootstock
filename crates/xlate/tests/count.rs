//! With the feature `count`, a unit says how often each of its instructions ran.
#![cfg(all(target_arch = "x86_64", feature = "count"))]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use by_hand::Translator;
use run_user::Tester;
use runtime::{Hints, Host, Peek, Reach, Translate, Undone};
use state::{Cpu, Features, Plan, Vcpu};
use unit::{Ctx, Unit};

/// Keeps the code and the rows of all units.
struct Keeps {
    translator: Translator,
    units: Rc<RefCell<Vec<Unit>>>,
}

impl Translate for Keeps {
    fn translate(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        hints: &Hints<'_>,
        peek: &mut dyn Peek,
        out: &mut Unit,
    ) -> bool {
        let done = self
            .translator
            .translate(words, entry, ctx, hints, peek, out);
        assert_eq!(out.check(), Ok(()));
        self.units.borrow_mut().push(Unit {
            code: out.code.clone(),
            side: out.side.clone(),
            ..Unit::default()
        });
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

/// Runs a program, and says for the words whose instructions have code of their own how often they ran. X0 and X1
/// are 1, X2 is 3, and X3 is the address of two blocks of 16 bytes without a zero and one with zeros.
fn counts(words: &[u32]) -> BTreeMap<u32, u64> {
    let units = Rc::default();
    let plan = Plan::new(Features::default());
    let translator = Keeps {
        translator: Translator::new(plan.clone()),
        units: Rc::clone(&units),
    };
    let Ok(mut tester) = Tester::new(translator, plan) else {
        return BTreeMap::new();
    };
    let mut memory = Box::new([0; WINDOW_BYTES]);
    memory[..32].fill(1);
    let mut state = State {
        x: [1; 31],
        sp: 0,
        pc: CODE_AT,
        nzcv: 0,
        v: [0; 32],
        fpcr: 0,
        fpsr: 0,
    };
    (state.x[2], state.x[3]) = (3, WINDOW_AT);
    let mut window = Window {
        at: WINDOW_AT,
        bytes: &mut memory,
    };
    assert_eq!(tester.run(words, &mut state, &mut window), Outcome::Done);
    let mut counts = BTreeMap::new();
    for unit in units.borrow().iter() {
        for row in unit.side.iter().filter(|row| row.len == 0) {
            // `movabs rax`: the instruction from its start.
            let code = &unit.code[row.host as usize..];
            let place = code.strip_prefix(&[0x48, 0xb8]);
            if let Some(place) = place.and_then(|rest| rest.first_chunk()) {
                let place = u64::from_le_bytes(*place);
                let place = ptr::with_exposed_provenance::<AtomicU64>(place as usize);
                // SAFETY: the translator made this number and never gives it back.
                let ran = unsafe { &*place }.load(Ordering::Relaxed);
                *counts.entry(row.word).or_default() += ran;
            }
        }
    }
    counts
}

#[test]
fn a_comparison_that_leaves_flags_from_a_constant_is_counted() {
    let words = [
        0xeb01_001f, // cmp x0, x1
        0xfa40_1800, // ccmp x0, #0, #0, ne
        0x5400_0080, // b.eq behind all
        0x1a9f_17e4, // cset w4, eq
        0xd100_0442, // sub x2, x2, #1
        0xb5ff_ff62, // cbnz x2 to the first
    ];
    // The branch is done with the CCMP.
    let counts = counts(&words);
    for word in [0, 1, 3, 4] {
        assert_eq!(counts.get(&word), Some(&3), "{word}: {counts:?}");
    }
}

#[test]
fn every_round_of_a_search_is_counted() {
    let words = [
        0x3cc1_0460, // ldr q0, [x3], #16
        0x6e31_a802, // uminv b2, v0.16b
        0x1e26_0049, // fmov w9, s2
        0x35ff_ffa9, // cbnz w9 to the first
    ];
    // All but the load are done with the UMINV.
    let counts = counts(&words);
    for word in [0, 1] {
        assert_eq!(counts.get(&word), Some(&3), "{word}: {counts:?}");
    }
}
