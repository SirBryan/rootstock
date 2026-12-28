extern crate std;

use std::collections::BTreeSet;
use std::string::{String, ToString};
use std::vec::Vec;

use a64::{Inst, Need, Reg, Size, SysReg, decode};
use a64_tests::answers::{Group, recording};
use a64_tests::compare::compare;
use a64_tests::table::{Leaf, Table};
use a64_tests::{Machine, Outcome, State, Window};
use state::{Flags, Vcpu, to_arm};
use unit::FlagsAt;

use crate::fate::{may_pass, passes};
use crate::loops::back;
use crate::*;

const PROGRAM: Guest = Guest {
    thread: Thread::Memory,
    code_tags: Tags {
        low: false,
        high: false,
    },
    data_tags: Tags {
        low: true,
        high: false,
    },
    same_fpcr: true,
    sees_clrex: false,
    has_other_view: true,
    whole_stores: false,
    kernel: None,
};
const KERNEL: Guest = Guest {
    kernel: Some(Kernel {
        register: |register| match register {
            SysReg::TPIDR_EL1 => Some(Register::At {
                offset: 0x1010,
                writable: u64::MAX,
            }),
            SysReg::SPSR_EL1 => Some(Register::At {
                offset: 0x1018,
                writable: 0xffff_ffff,
            }),
            SysReg::VBAR_EL1 => Some(Register::At {
                offset: 0x1020,
                writable: !0x7ff,
            }),
            SysReg::SP_EL0 => Some(Register::OtherStack { offset: 0x1028 }),
            SysReg::CURRENTEL => Some(Register::Is(4)),
            _ => None,
        },
        pstate: 0x1000,
        pending: 0x1004,
    }),
    ..PROGRAM
};
const PLACE: Place = Place {
    at: 0x40_0000,
    of: 0x50_0000,
    save: 0x60_0000,
};

/// Words of an encoding, with their free bits drawn at random.
fn words(leaf: &Leaf, count: u32) -> impl Iterator<Item = u32> {
    let (mask, value) = (leaf.mask, leaf.value);
    let mut seed = u64::from(value) << 1 | 1;
    (0..count).map(move |_| {
        seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
        value | (seed >> 32) as u32 & !mask
    })
}

fn text(stub: &Stub) -> Vec<String> {
    (0..stub.len())
        .map(|i| decode(stub.word(i, &PLACE).unwrap()).to_string())
        .collect()
}

fn stub(word: u32) -> Stub {
    stub_for(word, &PROGRAM)
}

fn stub_for(word: u32, guest: &Guest) -> Stub {
    match vet(word, guest) {
        Fate::Stub(stub) => stub,
        other => panic!("{word:#010x} is {other:?}"),
    }
}

/// The hints among the newer extensions are NOPs on an older CPU, which is what they are to do here.
fn is_hint(word: u32) -> bool {
    word & 0xffff_f01f == 0xd503_201f
}

#[test]
fn nothing_newer_than_the_cpu_stays() {
    let table = Table::new();
    let mut kept = 0;
    for leaf in &table.leaves {
        let newer: Vec<&str> = leaf
            .condition
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| word.starts_with("FEAT_"))
            // Prefetches of a kind that a CPU doesn't know do nothing, by the first ARMv8 already.
            .filter(|name| !["FEAT_FP", "FEAT_AdvSIMD", "FEAT_CRC32", "FEAT_RPRFM"].contains(name))
            .collect();
        for word in words(leaf, 500) {
            if table.find(word).map(|found| found.name) != Some(leaf.name) {
                continue;
            }
            if matches!(vet(word, &PROGRAM), Fate::Same) {
                kept += 1;
                assert!(
                    newer.is_empty() || is_hint(word),
                    "{}: {word:#010x} needs {newer:?}",
                    leaf.name
                );
            }
        }
    }
    assert!(kept > 200_000, "only {kept} words were looked at");
}

#[test]
fn what_stays_plainly_stays_when_it_is_looked_at() {
    let table = Table::new();
    let (mut plain, mut all) = (BTreeSet::new(), 0);
    for leaf in &table.leaves {
        for word in words(leaf, 3000) {
            if fate::stays_by_table(word) || fate::stays_plainly(word) {
                all += 1;
                plain.insert(leaf.name);
                for guest in [PROGRAM, KERNEL] {
                    let fate = vet(word, &guest);
                    assert!(matches!(fate, Fate::Same), "{word:#010x} {}", decode(word));
                }
            }
        }
    }
    assert!(plain.len() > 90, "{} encodings, {all} words", plain.len());
}

#[test]
fn a_page_is_vetted_as_its_words_are() {
    let table = Table::new();
    let check = [0xdac1_1928, 0xaa08_03e9, 0xdac1_47e9, 0xeb09_011f];
    let mut all: Vec<u32> = table
        .leaves
        .iter()
        .flat_map(|leaf| words(leaf, 1))
        .collect();
    all.extend(check);
    let strip = all.len() - 2;
    for (first, page) in (0..).step_by(PAGE_WORDS).zip(all.chunks(PAGE_WORDS)) {
        let mut told = std::vec![String::from("Same"); page.len()];
        vet_page(page, &KERNEL, |n, fate| {
            told[n] = std::format!("{fate:?}");
            true
        });
        for (n, told) in told.iter().enumerate() {
            let alone = match vet(page[n], &KERNEL) {
                _ if first + n == strip => Fate::Word(0xd503_201f),
                fate => fate,
            };
            assert_eq!(*told, std::format!("{alone:?}"), "{}", decode(page[n]));
        }
    }
}

/// Whether a stub's word accesses memory for the instruction, and not the save area: the area's are
/// plain accesses of borrowed registers, which the instruction does not name.
fn reaches(inst: &Inst, asked: &Inst) -> bool {
    let named = asked.uses() | asked.defs();
    let moved = inst.uses() | inst.defs();
    let ordered = matches!(
        inst,
        Inst::LoadEx { .. }
            | Inst::StoreEx { .. }
            | Inst::LoadExPair { .. }
            | Inst::StoreExPair { .. }
    );
    inst.access().is_some() && (ordered || moved.x & named.x != 0)
}

#[test]
fn every_replacement_is_made_of_what_the_cpu_has() {
    let table = Table::new();
    let mut stubs = BTreeSet::new();
    let whole = Guest {
        whole_stores: true,
        ..PROGRAM
    };
    let old = |word: u32| {
        let inst = decode(word);
        assert!(!matches!(inst, Inst::Undefined(_)), "{word:#010x}");
        assert!(
            matches!(inst.need(), Need::Base | Need::Crc32),
            "{word:#010x} {inst}"
        );
        inst
    };
    for leaf in &table.leaves {
        for (word, guest) in
            words(leaf, 300).flat_map(|word| [(word, PROGRAM), (word, KERNEL), (word, whole)])
        {
            match vet(word, &guest) {
                Fate::Same | Fate::Trap => {}
                Fate::Word(other) => {
                    assert!(matches!(vet(other, &guest), Fate::Same), "{other:#010x}");
                }
                Fate::Stub(stub) => {
                    stubs.insert(leaf.name);
                    let asked = decode(word);
                    for i in 0..stub.len() {
                        let word = stub.word(i, &PLACE).unwrap();
                        if word == 0 {
                            // The way to the host, which finds the instruction done or not begun.
                            continue;
                        }
                        let inst = old(word);
                        // What is the guest's is reached before any change. The save area is
                        // reached through a borrowed register alone.
                        let guests = asked.access().is_some() && reaches(&inst, &asked);
                        assert!(
                            !guests || stub.untouched(i),
                            "{asked}: {i} {inst}\n{:?}",
                            text(&stub)
                        );
                    }
                }
            }
        }
    }
    assert!(stubs.len() > 150, "{} encodings have stubs", stubs.len());
}

#[test]
fn an_ordered_atomic_is_a_loop_and_a_barrier() {
    // ldaddal x2, x3, [x1]
    assert_eq!(
        text(&stub(0xf8e2_0023)),
        [
            "msr TPIDR_EL0, x16",
            "adrp x16, #2097152",
            "stp x17, x15, [x16]",
            "ldaxr x17, [x1]",
            "add x15, x17, x2",
            "stlxr w16, x15, [x1]",
            "cbnz w16, #-12",
            "dmb ish",
            "orr x3, xzr, x17",
            "adrp x16, #2097152",
            "ldp x17, x15, [x16]",
            "mrs x16, TPIDR_EL0",
            "b #1048532",
        ]
    );
}

#[test]
fn a_store_of_16_bytes_is_one_where_the_guest_is_told_so() {
    let guest = Guest {
        whole_stores: true,
        ..PROGRAM
    };
    // stp x2, x3, [x1, #16]!
    let word = 0xa981_0c22;
    assert!(matches!(vet(word, &PROGRAM), Fate::Same));
    assert!(can_stay(word, &PROGRAM) && !can_stay(word, &guest));
    let one = stub_for(word, &guest);
    assert_eq!(
        text(&one)[3..12],
        [
            "add x16, x1, #16",
            "and w17, w16, #0xf",
            "cbnz w17, #24",
            "ldxp xzr, x17, [x16]",
            "stxp w17, x2, x3, [x16]",
            "cbnz w17, #-8",
            "add x1, x1, #16",
            "b #8",
            "stp x2, x3, [x1, #16]!",
        ]
    );
    // Once it has stored, the base register follows; before that nothing has happened.
    assert_eq!(one.leave(8, |_| 0), Some(Way::Finish));
    assert!(matches!(one.leave(8, |_| 1), Some(Way::Back(_, 0))));
    assert!(matches!(one.leave(11, |_| 1), Some(Way::Back(_, 0))));

    let mut kinds = BTreeSet::new();
    for leaf in &Table::new().leaves {
        for word in words(leaf, 200) {
            let is_frames = |rn: Reg| rn == Reg::SP || rn == Reg(29);
            let (inst, sees) = (decode(word), vet(word, &guest));
            let whole = matches!(inst, Inst::StorePair { size: Size::D, rn, .. } if !is_frames(rn));
            if whole {
                kinds.insert(leaf.name);
                assert!(matches!(sees, Fate::Stub(_)), "{inst}");
                assert!(!can_stay(word, &guest), "{inst}");
            } else {
                let as_ever = std::format!("{:?}", vet(word, &PROGRAM));
                assert_eq!(std::format!("{sees:?}"), as_ever, "{inst}");
            }
        }
    }
    assert_eq!(kinds.len(), 4, "{kinds:?}");
}

#[test]
fn signed_code_needs_no_stub() {
    for (word, other) in [
        (0xd65f_0bff, "ret x30"),           // retaa
        (0xd65f_0fff, "ret x30"),           // retab
        (0xd71f_0902, "br x8"),             // braa x8, x2
        (0xd63f_091f, "blr x8"),            // blraaz x8
        (0xdac1_1844, "nop"),               // autda x4, x2
        (0xdac1_0020, "nop"),               // pacia x0, x1
        (0xf820_0420, "ldr x0, [x1]"),      // ldraa x0, [x1]
        (0xf87f_f420, "ldr x0, [x1, #-8]"), // ldraa x0, [x1, #-8]
        (0xf820_1c20, "ldr x0, [x1, #8]!"), // ldraa x0, [x1, #8]!
        (0xf8bf_c020, "ldar x0, [x1]"),     // ldapr x0, [x1]
    ] {
        let Fate::Word(found) = vet(word, &PROGRAM) else {
            panic!("{} is not one word", decode(word));
        };
        assert_eq!(decode(found).to_string(), other);
    }
    // pacibsp: a hint, which does nothing here by itself.
    assert!(matches!(vet(0xd503_237f, &PROGRAM), Fate::Same));
}

#[test]
fn a_stub_too_far_from_what_it_reaches_has_no_words() {
    let stub = stub(0xf8e2_0023);
    let last = stub.len() - 1;
    let far = Place {
        of: PLACE.at + (1 << 28),
        ..PLACE
    };
    assert_eq!(stub.word(last, &far), None);
    let far = Place {
        save: 1 << 40,
        ..PLACE
    };
    assert_eq!(stub.word(1, &far), None);
    assert_eq!(stub.word(last + 1, &PLACE), None);
}

#[test]
fn a_comparison_that_fails_stores_what_was_there() {
    // casa w17, w13, [x12]. Without the second store it would not fault where memory can't be written.
    assert_eq!(
        text(&stub(0x88f1_7d8d))[3..12],
        [
            "ldaxr w15, [x12]",
            "eor w16, w15, w17",
            "cbnz w16, #16",
            "stxr w16, w13, [x12]",
            "cbnz w16, #-16",
            "b #12",
            "stxr w16, w15, [x12]",
            "cbnz w16, #-28",
            "orr w17, wzr, w15",
        ]
    );
}

#[test]
fn a_loop_that_has_stored_is_finished_and_one_that_has_not_is_begun_again() {
    let stub = stub(0xf8e2_0023);
    let at = |index, status| stub.leave(index, |_| status).unwrap();
    let restored = |way: Way| match way {
        Way::Back(restore, of) => Some((restore.first(), restore.others().to_vec(), of)),
        Way::Finish | Way::Asks => None,
    };
    assert_eq!(restored(at(0, 0)), Some((None, Vec::new(), 0)));
    assert_eq!(restored(at(2, 0)), Some((Some(Reg(16)), Vec::new(), 0)));
    let lent = |of| Some((Some(Reg(16)), Vec::from([Reg(17), Reg(15)]), of));
    let all = lent(0);
    assert_eq!(restored(at(3, 0)), all);
    // At the branch behind the store: STXR says 1 where it has not stored.
    assert_eq!(restored(at(6, 1)), all);
    assert_eq!(at(6, 0), Way::Finish);
    assert_eq!(at(7, 1), Way::Finish);
    // From the first word that gives registers back the instruction is done, up to the branch back.
    assert_eq!((9..12).find(|&index| stub.ends(6, index)), Some(9));
    for index in 9..12 {
        assert_eq!(restored(at(index, 0)), lent(1));
    }
    assert_eq!(restored(at(12, 0)), Some((None, Vec::new(), 1)));
    assert_eq!(stub.leave(stub.len(), |_| 0), None);
}

#[test]
fn the_registers_that_answer_for_the_host_are_looked_for() {
    for word in [
        0xd503_20ff, // xpaclri
        0xd53b_d040, // mrs x0, tpidr_el0
        0xd51b_d040, // msr tpidr_el0, x0
        0xd53b_4400, // mrs x0, fpcr
        0xd538_0600, // mrs x0, id_aa64isar0_el1
        0xd50b_7520, // ic ivau, x0
    ] {
        assert!(silent(word), "{}", decode(word));
        let guest = Guest {
            same_fpcr: false,
            ..PROGRAM
        };
        assert!(!matches!(vet(word, &guest), Fate::Same));
    }
    assert!(matches!(vet(0xd53b_4400, &PROGRAM), Fate::Same));
    // mrs x0, nzcv; mrs x0, cntvct_el0; mrs x0, dczid_el0; dc zva, x0; retaa, which traps by itself
    for word in [
        0xd53b_4200,
        0xd53b_e040,
        0xd53b_00e0,
        0xd50b_7420,
        0xd65f_0bff,
    ] {
        assert!(!silent(word), "{}", decode(word));
    }
}

#[test]
fn a_clrex_traps_once_an_exclusive_load_was_done_by_hand() {
    let after = Guest {
        sees_clrex: true,
        ..PROGRAM
    };
    // clrex, and with another number; dmb ish stays
    for (word, traps) in [
        (0xd503_3f5f, true),
        (0xd503_305f, true),
        (0xd503_3bbf, false),
    ] {
        assert!(can_stay(word, &PROGRAM));
        assert!(matches!(vet(word, &PROGRAM), Fate::Same));
        assert_eq!(can_stay(word, &after), !traps);
        assert_eq!(matches!(vet(word, &after), Fate::Trap), traps);
    }
}

#[test]
fn a_pointer_keeps_its_tag_in_the_half_that_has_tags() {
    // xpacd x0, then xpaci x0: low half first, then the high one
    assert_eq!(
        text(&stub(0xdac1_47e0)),
        [
            "tbnz x0, #55, #12",
            "and x0, x0, #0xff807fffffffffff",
            "b #1048572",
            "orr x0, x0, #0xffff800000000000",
            "b #1048564",
        ]
    );
    assert_eq!(text(&stub(0xdac1_43e0))[1], "and x0, x0, #0x7fffffffffff");
}

#[test]
fn a_pointer_is_stripped_for_nothing_only_behind_its_check() {
    let autda = 0xdac1_1928; // autda x8, x9
    let [mov, xpacd, cmp] = [0xaa08_03e9, 0xdac1_47e9, 0xeb09_011f];
    assert!(is_check(&[autda, mov, xpacd, cmp], 2));
    // autibsp, for x30
    let of_the_link = [0xd503_23ff, 0xaa1e_03f0, 0xdac1_43f0, 0xeb10_03df];
    assert!(is_check(&of_the_link, 2));
    // Signed, not checked; another pointer copied; another one stripped; another one compared.
    for other in [
        [0xdac1_0928, mov, xpacd, cmp],
        [autda, 0xaa07_03e9, xpacd, cmp],
        [autda, mov, 0xdac1_47ea, cmp],
        [autda, mov, xpacd, 0xeb0a_011f],
    ] {
        assert!(!is_check(&other, 2));
    }
    // Not all of it is there.
    assert!(!is_check(&[mov, xpacd, cmp], 1));
    assert!(!is_check(&[autda, mov, xpacd], 2));
}

#[test]
fn a_check_that_a_branch_goes_into_is_none() {
    let check = [0xdac1_1928, 0xaa08_03e9, 0xdac1_47e9, 0xeb09_011f];
    // b.eq to the word this many words on
    let to = |words: u32| 0x5400_0000 | words << 5;
    let after = |branch: u32| {
        let [a, b, c, d] = check;
        is_check(&[branch, a, b, c, d], 3)
    };
    assert!(after(to(1)), "it does all of it");
    for into in 2..=4 {
        assert!(!after(to(into)), "{into}");
    }
    assert!(after(to(5)), "past it");
}

#[test]
fn a_kernels_register_is_a_word_in_memory() {
    let text = |word| text(&stub_for(word, &KERNEL));
    // mrs x3, tpidr_el1: the register itself holds the address.
    assert_eq!(
        text(0xd538_d083),
        ["adrp x3, #2097152", "ldr x3, [x3, #4112]", "b #1048572"]
    );
    // msr spsr_el1, x3
    assert_eq!(
        text(0xd518_4003),
        [
            "msr TPIDR_EL0, x16",
            "adrp x16, #2097152",
            "str w3, [x16, #4120]",
            "mrs x16, TPIDR_EL0",
            "b #1048564",
        ]
    );
    // mrs x3, sp_el0: undefined where it is the stack pointer in use, and then x3 is what it was.
    let other_stack = stub_for(0xd538_4103, &KERNEL);
    assert_eq!(
        self::text(&other_stack),
        [
            "msr TPIDR_EL0, x3",
            "adrp x3, #2097152",
            "ldr w3, [x3, #4096]",
            "tbnz w3, #0, #8",
            "undefined 0x00000000",
            "adrp x3, #2097152",
            "ldr x3, [x3, #4136]",
            "b #1048552",
        ]
    );
    let Some(Way::Back(restore, 0)) = other_stack.leave(4, |_| 0) else {
        panic!("it does not go back");
    };
    assert_eq!(restore.first(), Some(Reg(3)));
    assert_eq!(other_stack.leave(6, |_| 0), Some(Way::Finish));
    // msr vbar_el1, x3: not all bits keep what is written.
    assert!(matches!(vet(0xd518_c003, &KERNEL), Fate::Trap));
    // mrs x3, CurrentEL
    assert!(matches!(vet(0xd538_4243, &KERNEL), Fate::Word(word)
        if decode(word).to_string() == "movz x3, #4"));
}

#[test]
fn who_lets_interrupts_in_asks_for_one_that_waits() {
    // msr daifclr, #2
    let clear = stub_for(0xd503_42ff, &KERNEL);
    assert_eq!(
        text(&clear),
        [
            "msr TPIDR_EL0, x16",
            "adrp x16, #2097152",
            "str x17, [x16]",
            "ldr w17, [x16, #4096]",
            "and w17, w17, #0xffffff7f",
            "str w17, [x16, #4096]",
            "ldr w17, [x16, #4100]",
            "cbnz w17, #16",
            "ldr x17, [x16]",
            "mrs x16, TPIDR_EL0",
            "b #1048540",
            "ldr x17, [x16]",
            "mrs x16, TPIDR_EL0",
            "undefined 0x00000000",
        ]
    );
    assert!(matches!(clear.leave(5, |_| 0), Some(Way::Back(_, 0))));
    assert!(matches!(clear.leave(6, |_| 0), Some(Way::Back(_, 1))));
    assert_eq!(clear.leave(13, |_| 0), Some(Way::Asks));
    // msr daif, x3
    assert_eq!(
        text(&stub_for(0xd51b_4223, &KERNEL))[4..7],
        [
            "eor w17, w17, w3",
            "and w17, w17, #0xfffffc3f",
            "eor w17, w17, w3",
        ]
    );
    // msr daifset, #15; mrs x3, daif
    assert_eq!(
        text(&stub_for(0xd503_4fdf, &KERNEL))[4],
        "orr w17, w17, #0x3c0"
    );
    assert_eq!(
        text(&stub_for(0xd53b_4223, &KERNEL))[2],
        "and w3, w3, #0x3c0"
    );
}

#[test]
fn an_access_as_a_program_is_a_plain_one_in_the_low_half() {
    // ldtr x3, [x1, #8]
    assert_eq!(
        text(&stub_for(0xf840_8823, &KERNEL)),
        [
            "tbz x1, #55, #8",
            "undefined 0x00000000",
            "ldr x3, [x1, #8]",
            "b #1048568",
        ]
    );
    // Below address 0 is the high half: ldtr x16, [x1, #-8]
    assert_eq!(
        text(&stub_for(0xf85f_8830, &KERNEL)),
        [
            "msr TPIDR_EL0, x17",
            "sub x17, x1, #8",
            "tbz x17, #55, #8",
            "undefined 0x00000000",
            "ldr x16, [x17]",
            "mrs x17, TPIDR_EL0",
            "b #1048556",
        ]
    );
    // From SP.
    assert!(matches!(vet(0xf840_8be3, &KERNEL), Fate::Trap));
    // A program's own is a plain one anyway.
    assert!(matches!(vet(0xf840_8823, &PROGRAM), Fate::Same));
}

/// A kernel's copy to a program is a loop that borrows nothing.
#[test]
fn a_copy_to_a_program_is_done_whole() {
    // ldp x7, x8, [x1], #16; sttr x7, [x0]; sttr x8, [x0, #8]; add x0, x0, #16; subs x2, x2, #16; b.ge to the first
    let copy = [
        0xa8c1_2027,
        0xf800_0807,
        0xf800_8808,
        0x9100_4000,
        0xf100_4042,
        0x54ff_ff6a,
    ];
    let around = |guest: &Guest| loop_around(&copy, 1, guest, |_| false);
    let found = around(&KERNEL).unwrap();
    assert_eq!(found.words, 0..6);
    let place = Place {
        of: 0x10_0000,
        ..PLACE
    };
    let words: Vec<String> = (0..found.stub.len())
        .map(|i| decode(found.stub.word(i, &place).unwrap()).to_string())
        .collect();
    assert_eq!(
        words,
        [
            "ldp x7, x8, [x1], #16",
            "tbz x0, #55, #8",
            "undefined 0x00000000",
            "str x7, [x0]",
            "tbz x0, #55, #8",
            "undefined 0x00000000",
            "str x8, [x0, #8]",
            "add x0, x0, #16",
            "subs x2, x2, #16",
            "b.ge #-36",
            "b #-3145744",
        ]
    );
    // Before the second store the first is done, and no register is away.
    let Some(Way::Back(restore, 2)) = found.stub.leave(5, |_| 0) else {
        panic!("{:?}", found.stub.leave(5, |_| 0));
    };
    assert_eq!(restore.first(), None);
    // For a program these are plain stores, which have no stub.
    assert!(around(&PROGRAM).is_none());
}

/// `ldp q1, q2, [x0], #32`; `sdot v0.4s, v1.16b, v2.16b`; `subs x1, x1, #1`; `b.ne` to the first.
const DOTS: [u32; 4] = [0xacc1_0801, 0x4e82_9420, 0xf100_0421, 0x54ff_ffa1];

#[test]
fn a_loop_borrows_its_registers_once() {
    let stub = loop_around(&DOTS, 1, &PROGRAM, |_| false).unwrap().stub;
    let text: Vec<String> = (0..stub.len())
        .map(|i| decode(stub.word(i, &PLACE).unwrap()).to_string())
        .collect();
    assert_eq!(
        text,
        [
            "msr TPIDR_EL0, x16",
            "adrp x16, #2097152",
            "stp q31, q30, [x16, #64]",
            "ldp q1, q2, [x0], #32",
            "smull v31.8h, v1.8b, v2.8b",
            "smull2 v30.8h, v1.16b, v2.16b",
            "saddlp v30.4s, v30.8h",
            "saddlp v31.4s, v31.8h",
            "addp v31.4s, v31.4s, v30.4s",
            "add v0.4s, v0.4s, v31.4s",
            "subs x1, x1, #1",
            "b.ne #-32",
            "adrp x16, #2097152",
            "ldp q31, q30, [x16, #64]",
            "mrs x16, TPIDR_EL0",
            "b #1048532",
        ]
    );
    let left = |index| match stub.leave(index, |_| 0) {
        Some(Way::Back(restore, of)) => Some((restore.vectors().len(), of)),
        _ => None,
    };
    // Each word is a part of its instruction. Behind the loop the registers come back.
    let expected = [
        (0, 0),
        (0, 0),
        (0, 0),
        (2, 0),
        (2, 1),
        (2, 1),
        (2, 1),
        (2, 1),
        (2, 1),
        (2, 1),
        (2, 2),
        (2, 3),
        (2, 4),
        (2, 4),
        (2, 4),
        (0, 4),
    ];
    for (index, expected) in expected.into_iter().enumerate() {
        assert_eq!(left(index), Some(expected), "{index}");
    }
}

#[test]
fn a_loop_is_left_where_it_branches_out() {
    // 0: cbz x5, 6; 1: casa w17, w13, [x12]; 2: cbnz w17, 1; 3: ldaddal x2, x3, [x1]; 4: tbz x3, #0, -2; 5: b 0
    let page = [
        0xb400_00c5,
        0x88f1_7d8d,
        0x35ff_fff1,
        0xf8e2_0023,
        0x3607_ff43,
        0x17ff_fffb,
    ];
    let found = loop_around(&page, 1, &PROGRAM, |_| false).unwrap();
    assert_eq!(found.words, 0..6);
    // The same one from any of its words that borrow, and none from a word that no branch goes back over.
    assert_eq!(
        loop_around(&page, 3, &PROGRAM, |_| false).unwrap().words,
        0..6
    );
    assert!(loop_around(&page[..2], 1, &PROGRAM, |_| false).is_none());
    // Where each branch goes by the guest's words.
    let stub = found.stub;
    let mut goes = Vec::new();
    for index in 0..stub.len() {
        let Some(Way::Back(_, of)) = stub.leave(index, |_| 1) else {
            continue;
        };
        let by = match decode(stub.word(index, &PLACE).unwrap()) {
            Inst::Cbz { off, .. } | Inst::Tbz { off, .. } => off,
            Inst::B { off } if off < 0 => off,
            _ => continue,
        };
        let to = index.checked_add_signed(by as isize / 4).unwrap();
        let Some(Way::Back(restore, to)) = stub.leave(to, |_| 1) else {
            panic!("{index} goes into the middle of an instruction");
        };
        assert!(restore.first().is_some());
        goes.push((of, to));
    }
    // Those of the two atomics stay in them.
    assert_eq!(
        goes,
        [
            (0, 6),
            (1, 1),
            (1, 1),
            (1, 1),
            (2, 1),
            (3, 3),
            (4, -2),
            (5, 0)
        ]
    );
}

#[test]
fn a_loop_that_depends_on_its_place_stays_where_it_is() {
    let [load, dot, count, back] = DOTS;
    let around = |page: &[u32], at| loop_around(page, at, &PROGRAM, |_| false).is_some();
    // One round more to the front.
    let back = back - (1 << 5);
    assert!(around(&[0xd503_201f, load, dot, count, back], 2));
    for bound in [
        0x9000_0003, // adrp x3, #0
        0x9400_0010, // bl
        0xd63f_0060, // blr x3
        0x5800_0043, // ldr x3, #8
        0xd400_0001, // svc #0
        0xdac1_0c20, // pacdb x0, x1: it becomes another word, and that can stand anywhere
        0x0000_0000, // undefined
    ] {
        let moves = decode(bound).to_string().starts_with("pacdb");
        assert_eq!(
            around(&[bound, load, dot, count, back], 2),
            moves,
            "{}",
            decode(bound)
        );
    }
    // No words that need registers, and no registers left.
    assert!(!around(&[load, count, 0x54ff_ffc1], 0));
    let all = [
        0xa900_0400u32,
        0xa900_0c02,
        0xa900_1404,
        0xa900_1c06,
        0xa900_2408,
        0xa900_2c0a,
        0xa900_340c,
        0xa900_3c0e,
        0xa900_4410,
    ];
    let page: Vec<u32> = all.into_iter().chain([dot, 0x54ff_fec1]).collect();
    assert!(!around(&page, 9));
}

/// A machine that has [`operate`] and no CPU.
struct Rust;

impl Machine for Rust {
    fn run(&mut self, words: &[u32], state: &mut State, _: &mut Window<'_>) -> Outcome {
        let &[word] = words else {
            return Outcome::Undefined;
        };
        if !matches!(vet(word, &PROGRAM), Fate::Trap | Fate::Stub(_)) {
            return Outcome::Undefined;
        }
        let mut cpu = Vcpu::RESET.cpu;
        (cpu.x, cpu.sp, cpu.pc) = (state.x, state.sp, state.pc);
        cpu.v = state.v.map(|v| [v as u64, (v >> 64) as u64]);
        cpu.flags = Flags::from_arm(state.nzcv);
        cpu.fpcr = state.fpcr;
        cpu.set_fpsr(state.fpsr);
        if !operate(&mut cpu, true, word) {
            return Outcome::Undefined;
        }
        (state.x, state.sp, state.pc) = (cpu.x, cpu.sp, cpu.pc + 4);
        state.v = cpu
            .v
            .map(|[low, high]| u128::from(high) << 64 | u128::from(low));
        state.nzcv = to_arm(FlagsAt::Saved, cpu.flags, 0);
        (state.fpcr, state.fpsr) = (cpu.fpcr, cpu.fpsr());
        Outcome::Done
    }
}

/// Of all but loads, stores and system instructions: those need a machine.
#[test]
fn what_traps_is_done_in_rust_as_the_chip_does_it() {
    let table = Table::new();
    let mut traps = 0;
    for group in [Group::Integer, Group::Float, Group::Vector] {
        let scores = compare(&mut Rust, recording(group), &table, |name| {
            let leaf = table.leaves.iter().find(|leaf| leaf.name == name).unwrap();
            let system = leaf.group.starts_with("control/");
            // PACGA gives a value of our own.
            let by_hand = |word| matches!(vet(word, &PROGRAM), Fate::Trap | Fate::Stub(_));
            !system && !name.starts_with("PACGA") && words(leaf, 100).all(by_hand)
        });
        for score in scores.unwrap() {
            traps += 1;
            let example = score.example.unwrap_or_default();
            assert_eq!(
                (score.wrong, score.unknown),
                (0, 0),
                "{}: {example}",
                score.name
            );
        }
    }
    assert!(traps > 100, "only {traps} encodings trap");
}

/// Where there is no room for a stub, and before a page has a copy, its instruction is done by hand.
#[test]
fn what_has_a_stub_can_be_done_without_it() {
    for leaf in &Table::new().leaves {
        for word in words(leaf, 100) {
            let inst = decode(word);
            // The host does these with its own registers and memory.
            let is_hosts = inst.access().is_some()
                || matches!(
                    inst,
                    Inst::Mrs { .. } | Inst::Msr { .. } | Inst::MsrImm { .. }
                );
            if !is_hosts && matches!(vet(word, &PROGRAM), Fate::Stub(_)) {
                let mut cpu = Vcpu::RESET.cpu;
                assert!(operate(&mut cpu, true, word), "{inst}");
            }
        }
    }
}

/// By hand PACGA gives what its stub does: the checksums are those of iSCSI, whose of nine digits is well known.
#[test]
fn the_checksum_is_the_one_that_the_cpu_has() {
    let bytes = *b"12345678";
    let sum = done::checksum(u32::MAX, u64::from_le_bytes(bytes));
    let last = (0..8).fold(sum ^ u32::from(b'9'), |sum, _| {
        sum >> 1 ^ if sum & 1 != 0 { 0x82f6_3b78 } else { 0 }
    });
    assert_eq!(!last, 0xe306_9283);
}

/// The quick looks say what the slow ones do, for every encoding there is.
#[test]
fn quick_looks_find_all_that_slow_ones_do() {
    let mut passing = 0;
    for leaf in &Table::new().leaves {
        for word in words(leaf, 200) {
            for guest in [&PROGRAM, &KERNEL] {
                if passes(word, guest) {
                    passing += 1;
                    assert!(may_pass(word), "{}", decode(word));
                }
            }
            let slow = match decode(word) {
                Inst::B { off } | Inst::BCond { off, .. } => Some(off),
                Inst::Cbz { off, .. } | Inst::Tbz { off, .. } => Some(off),
                _ => None,
            };
            let slow = slow.filter(|&off| off <= 0);
            let words = slow.map(|off| off.unsigned_abs() as usize / 4);
            assert_eq!(back(word), words, "{}", decode(word));
        }
    }
    assert!(passing > 0);
}

/// The words of the stub for this load, with the way back from each: how many borrowed registers it gives back, the register
/// that is turned, and the instruction.
fn through(word: u32) -> Vec<(String, usize, Option<u8>, i64)> {
    let stub = load_through(word, &PROGRAM, PLACE.of).unwrap();
    (0..stub.len())
        .map(|i| {
            let Some(Way::Back(restore, of)) = stub.leave(i, |_| 0) else {
                panic!("{i} has no way back")
            };
            let text = decode(stub.word(i, &PLACE).unwrap()).to_string();
            let general = usize::from(restore.first().is_some());
            (
                text,
                general,
                restore.turned().map(|register| register.0),
                of,
            )
        })
        .collect()
}

#[test]
fn a_load_goes_through_the_other_view_without_a_register_of_its_own() {
    let line = |text: &str, general, turned, of| (text.to_string(), general, turned, of);
    // ldr x4, [x15], #8
    assert_eq!(
        through(0xf840_85e4),
        [
            line("eor x15, x15, #0x800000000000", 0, None, 0),
            line("ldr x4, [x15], #8", 0, Some(15), 0),
            line("eor x15, x15, #0x800000000000", 0, Some(15), 1),
            line("b #1048568", 0, None, 1),
        ]
    );
    // ldp x1, x2, [x1]: its base is gone.
    assert_eq!(through(0xa940_0821).len(), 3);
    // ldr w4, [x12, w3, uxtw #2]
    assert_eq!(
        through(0xb863_5984),
        [
            line("msr TPIDR_EL0, x4", 0, None, 0),
            line("add x4, x12, w3, uxtw #2", 1, None, 0),
            line("eor x4, x4, x12", 1, None, 0),
            line("tbz x4, #47, #8", 1, None, 0),
            line("undefined 0x00000000", 1, None, 0),
            line("eor x12, x12, #0x800000000000", 1, None, 0),
            line("ldr w4, [x12, w3, uxtw #2]", 1, Some(12), 0),
            line("eor x12, x12, #0x800000000000", 0, Some(12), 1),
            line("b #1048548", 0, None, 1),
        ]
    );
    // ldrsw x8, [x9, x8, lsl #2]: a table of jumps.
    assert_eq!(
        through(0xb8a8_7928),
        [
            line("msr TPIDR_EL0, x8", 0, None, 0),
            line("add x8, x9, x8, uxtx #2", 1, None, 0),
            line("eor x8, x8, #0x800000000000", 1, None, 0),
            line("ldrsw x8, [x8]", 1, None, 0),
            line("b #1048564", 0, None, 1),
        ]
    );
    // ldr x3, #-0x2000
    assert_eq!(
        through(0x58ff_0003),
        [
            line("msr TPIDR_EL0, x3", 0, None, 0),
            line("adrp x3, #1040384", 1, None, 0),
            line("add x3, x3, #0", 1, None, 0),
            line("eor x3, x3, #0x800000000000", 1, None, 0),
            line("ldr x3, [x3]", 1, None, 0),
            line("b #1048560", 0, None, 1),
        ]
    );
    // ldr q0, [x1, x2]
    assert_eq!(through(0x3ce2_6820).len(), 6);
}

#[test]
fn only_plain_loads_go_through_the_other_view() {
    let table = Table::new();
    let mut found = BTreeSet::new();
    for leaf in &table.leaves {
        for word in words(leaf, 300) {
            let inst = decode(word);
            let Some(stub) = load_through(word, &PROGRAM, PLACE.of) else {
                continue;
            };
            found.insert(leaf.name);
            let access = inst.access().unwrap();
            assert!(access.load && !access.store && !access.user, "{inst}");
            let loads = (0..stub.len()).filter(|&i| stub.goes_through(i));
            let loads: Vec<Inst> = loads
                .map(|i| decode(stub.word(i, &PLACE).unwrap()))
                .collect();
            let [load] = loads[..] else {
                panic!("{inst}: {:?}", text(&stub))
            };
            let what = load.access().unwrap();
            assert_eq!(
                (what.bytes, what.load),
                (access.bytes, true),
                "{inst}: {load}"
            );
            assert_eq!(load.defs().v, inst.defs().v, "{inst}: {load}");
            // Its registers are those that the guest's load writes.
            let bases = load.uses().x & !inst.uses().x;
            assert_eq!(
                load.defs().x & !bases,
                inst.defs().x & !bases,
                "{inst}: {load}"
            );
        }
    }
    assert!(found.len() > 50, "{} encodings: {found:?}", found.len());
    let without = Guest {
        has_other_view: false,
        ..PROGRAM
    };
    assert!(load_through(0xf840_85e4, &without, PLACE.of).is_none());
    // ldr x4, [sp, #8]; ldr x1, [x1], #8; str x4, [x15]; ldaddal; ldxr; ld1 with a register added
    for word in [
        0xf940_07e4,
        0xf840_8421,
        0xf900_01e4,
        0xf8e2_0023,
        0xc85f_7c20,
        0x4cc2_7020,
    ] {
        assert!(
            load_through(word, &PROGRAM, PLACE.of).is_none(),
            "{word:#x}"
        );
    }
}

#[test]
fn a_loop_goes_through_the_other_view_with_registers_borrowed_once() {
    // ldrb w2, [x0], #1; ldr w4, [x12, x2, lsl #2]; sdot v0.4s, v1.16b, v2.16b; cbnz w4, -3
    let page = [0x3840_1402, 0xb862_7984, 0x4e82_9420, 0x35ff_ffa4];
    let stub = loop_around(&page, 2, &PROGRAM, |n| n < 2).unwrap().stub;
    let text: Vec<String> = (0..stub.len())
        .map(|i| decode(stub.word(i, &PLACE).unwrap()).to_string())
        .collect();
    assert_eq!(
        text.iter().filter(|text| text.contains("TPIDR")).count(),
        2,
        "{text:?}"
    );
    let behind = |i: &usize| {
        matches!(stub.leave(*i, |_| 0), Some(Way::Back(restore, of))
            if restore.turned() == Some(Reg(12)) && of == 2 && restore.first() == Some(Reg(16)))
    };
    assert_eq!((0..stub.len()).filter(behind).count(), 1, "{text:?}");
}
