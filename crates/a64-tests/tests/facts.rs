//! What the decoder says of an instruction, against the register fields and features Arm's table
//! gives each encoding, and against the instruction's own text, which `against-llvm` holds to
//! LLVM's.
//!
//! So no register is forgotten or made up. Whether a destination is read too, and which flags are,
//! neither of them says: `a64`'s own tests have examples of that.

use std::collections::{BTreeMap, BTreeSet};

use a64::{
    Addr, Auth, BranchOp, Inst, Mask, Need, Order, PstateField, Reg, Size, SysReg, V3LongOp, decode,
};
use a64_tests::random::Random;
use a64_tests::table::{Leaf, Table};

/// Instances of an encoding tried, its fields filled at random.
const TRIES: usize = 256;

/// Runs `check` on instances of all encodings the decoder has, without the words that are reserved
/// or belong to another encoding, and lists the encodings it finds something wrong with.
fn wrong(check: impl Fn(&Leaf, u32, Inst) -> Option<String>) -> Vec<String> {
    let table = Table::new();
    let mut wrong = BTreeMap::new();
    for leaf in table.leaves.iter().filter(|leaf| leaf.decoded()) {
        let mut random = Random(u64::from(leaf.value));
        for _ in 0..TRIES {
            let word = random.word() & !(leaf.mask | leaf.loose) | leaf.value;
            let inst = decode(word);
            let other = matches!(inst, Inst::Undefined(_) | Inst::Sme(_));
            if other || table.find(word).is_none_or(|found| found.name != leaf.name) {
                continue;
            }
            if let Some(what) = check(leaf, word, inst) {
                let what = format!("{} {word:08x} {inst}: {what}", leaf.name);
                wrong.entry(leaf.name).or_insert(what);
            }
        }
    }
    wrong.into_values().collect()
}

/// The register fields of a word: their names, and the registers they stand for, as bits.
fn registers(leaf: &Leaf, word: u32) -> impl Iterator<Item = (&'static str, u32)> {
    leaf.fields.split(' ').filter_map(move |field| {
        let (name, bits) = field.split_once(':')?;
        let (high, low) = bits.split_once(':')?;
        let is_register = matches!(name, "Rd" | "Rn" | "Rm" | "Ra" | "Rt" | "Rt2" | "Rs");
        if !is_register {
            return None;
        }
        let (high, low): (u32, u32) = (high.parse().ok()?, low.parse().ok()?);
        let set = 1 << (word >> low & ((1 << (high - low + 1)) - 1));
        // With an element, four bits: a fifth, `M`, is the register's or the index's.
        Some((
            name,
            if high - low == 3 {
                set | set << 16
            } else {
                set
            },
        ))
    })
}

/// General and vector registers as one set of numbers, since the table's fields don't say which.
fn numbers(mask: Mask) -> u32 {
    mask.x | mask.v
}

#[test]
fn the_registers_of_every_encoding_are_named() {
    let wrong = wrong(|leaf, word, inst| {
        // The Rt of a prefetch is the operation. The Rm of a comparison with zero is not read.
        if matches!(
            inst,
            Inst::Prefetch { .. } | Inst::PrefetchLit { .. } | Inst::FcmpZero { .. }
        ) {
            return None;
        }
        let (uses, defs) = (numbers(inst.uses()), numbers(inst.defs()));
        registers(leaf, word).find_map(|(name, set)| {
            // 31 may be ZR, and the Rm of a write-back by the bytes transferred.
            let has = |named: u32| set == 1 << 31 || named & set != 0;
            let named = match name {
                "Rn" | "Rm" | "Ra" => has(uses),
                // What WFET and WFIT call Rd is the time they wait for.
                "Rd" if !matches!(inst, Inst::WaitUntil { .. }) => has(defs),
                _ => has(uses | defs),
            };
            (!named).then(|| format!("{name} is missing"))
        })
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The registers an instruction's text names. Those it stands for without a word are added.
fn printed(inst: Inst) -> Mask {
    let text = inst.to_string();
    // Without the mnemonic: `b`, `sb` and others look like registers or their beginnings.
    let operands = text.split_once(' ').map_or("", |(_, operands)| operands);
    let mut mask = Mask::default();
    for word in operands.split(|c: char| !c.is_ascii_alphanumeric() && c != '#') {
        let number = word.get(1..).and_then(|n| n.parse::<u32>().ok());
        match (word.chars().next(), number) {
            _ if word == "sp" || word == "wsp" => mask.x |= 1 << 31,
            (Some('x' | 'w'), Some(n)) => mask.x |= 1 << n,
            (Some('b' | 'h' | 's' | 'd' | 'q' | 'v'), Some(n)) => mask.v |= 1 << n,
            _ => {}
        }
    }
    mask.x |= match inst {
        Inst::Bl { .. }
        | Inst::BranchReg {
            op: BranchOp::Blr, ..
        } => 1 << 30,
        Inst::BranchReg {
            op: BranchOp::Ret,
            auth: Auth::With { .. },
            ..
        } => 1 << 31 | 1 << 30,
        Inst::Eret { key: Some(_) } => 1 << 31,
        Inst::Pac {
            hint: true,
            rd,
            modifier,
            ..
        } if modifier != Reg::ZR => 1 << rd.0 | 1 << modifier.0,
        Inst::Pac { hint: true, rd, .. } | Inst::Xpac { hint: true, rd, .. } => 1 << rd.0,
        Inst::Load64 { rt, .. } | Inst::Store64 { rt, .. } | Inst::Store64Status { rt, .. } => {
            0xff << rt.0
        }
        // Another stack pointer takes the place of this one.
        Inst::MsrImm {
            field: PstateField::SpSel,
            ..
        }
        | Inst::Msr {
            reg: SysReg::SPSEL, ..
        } => 1 << 31,
        _ => 0,
    };
    mask
}

#[test]
fn the_registers_named_are_those_of_the_text() {
    let wrong = wrong(|_, _, inst| {
        let (named, printed) = (inst.uses() | inst.defs(), printed(inst));
        let same = (named.x, named.v) == (printed.x, printed.v);
        (!same).then(|| format!("{named:x?}, but {printed:x?} in the text"))
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn every_load_and_store_has_an_access_and_nothing_else_does() {
    let wrong = wrong(|leaf, _, inst| {
        if matches!(
            inst,
            Inst::Prefetch { .. } | Inst::PrefetchLit { .. } | Inst::Sys { .. }
        ) {
            return None;
        }
        let accesses = inst.access().is_some();
        (accesses != leaf.group.starts_with("ldst/")).then(|| format!("access is {accesses}"))
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_float_unit_is_needed_by_the_vector_classes_and_no_others() {
    let wrong = wrong(|leaf, word, inst| {
        // Bit 26 of every load and store says which registers it is about.
        let vector = leaf.group.starts_with("simd_dp")
            || leaf.group.starts_with("ldst") && word >> 26 & 1 != 0;
        let system = match inst {
            Inst::Mrs { reg, .. } | Inst::Msr { reg, .. } => {
                [SysReg::FPCR, SysReg::FPSR].contains(&reg)
            }
            _ => false,
        };
        (inst.needs_float() != (vector || system)).then(|| leaf.group.to_owned())
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
    // mrs x0, fpcr; msr fpsr, x0; mrs x0, nzcv
    for (word, needed) in [
        (0xd53b_4400, true),
        (0xd51b_4420, true),
        (0xd53b_4200, false),
    ] {
        assert_eq!(decode(word).needs_float(), needed, "{word:#x}");
    }
}

#[test]
fn every_encoding_needs_the_extension_the_table_gives_it() {
    // Part of every CPU here, or a hint, which any CPU takes for a NOP.
    const BASE: [&str; 9] = [
        "FEAT_AdvSIMD",
        "FEAT_FP",
        "FEAT_BTI",
        "FEAT_CLRBHB",
        "FEAT_DGH",
        "FEAT_RAS",
        "FEAT_RPRFM",
        "FEAT_SPE",
        "FEAT_TRF",
    ];
    let wrong = wrong(|leaf, _, inst| {
        // Where the table does not say: fixed-point conversions of half precision, PMULL of D
        // elements, the fields of PSTATE. And where the hint forms are NOPs without the extension,
        // or two forms are one instruction here and count as the older.
        let apart = match inst {
            Inst::VFixed { esz: Size::H, .. } => Some(Need::Fp16),
            Inst::V3Long {
                op: V3LongOp::Pmull,
                esz: Size::D,
                ..
            } => Some(Need::Pmull),
            Inst::MsrImm { .. } => return None,
            Inst::Pac { hint: true, .. } | Inst::Xpac { hint: true, .. } | Inst::VImm { .. } => {
                Some(Need::Base)
            }
            Inst::Store {
                order: Order::Strong,
                addr: Addr::Imm { off: 0, .. },
                ..
            } => Some(Need::Base),
            _ => None,
        };
        if apart == Some(inst.need()) {
            return None;
        }
        let words = leaf
            .condition
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        let table: BTreeSet<String> = words
            .filter(|word| word.starts_with("FEAT_") && !BASE.contains(word))
            .map(|word| word["FEAT_".len()..].replace('_', "").to_uppercase())
            .collect();
        let ours: BTreeSet<String> = match inst.need() {
            Need::Base => BTreeSet::new(),
            need => [format!("{need:?}").to_uppercase()].into(),
        };
        (ours != table).then(|| format!("needs {ours:?}, in the table {table:?}"))
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}
