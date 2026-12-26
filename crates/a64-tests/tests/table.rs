//! The decoder against Arm's own table of encodings. `against-llvm` checks more, word by word, but
//! needs LLVM and minutes.

use a64::{Inst, decode};
use a64_tests::random::Random;
use a64_tests::table::{Leaf, Table};

/// Instances of an encoding tried, its fields filled at random.
const TRIES: usize = 4096;

fn instances(leaf: &Leaf) -> impl Iterator<Item = u32> {
    let mut random = Random(u64::from(leaf.value));
    let fixed = leaf.mask | leaf.loose;
    (0..TRIES).map(move |_| random.word() & !fixed | leaf.value)
}

fn known(word: u32) -> bool {
    !matches!(decode(word), Inst::Undefined(_))
}

#[test]
fn every_encoding_of_the_extensions_we_have_decodes() {
    // SMSTART and SMSTOP are MSR's; HINT's own word is a hint without a name.
    let table = Table::new();
    let missing: Vec<_> = table
        .leaves
        .iter()
        .filter(|leaf| leaf.decoded() && !instances(leaf).any(known))
        .map(|leaf| leaf.name)
        .collect();
    assert_eq!(missing, ["UDF_only_perm_undef"]);
}

#[test]
fn no_encoding_of_the_extensions_left_out_decodes() {
    let table = Table::new();
    for leaf in table.leaves.iter().filter(|leaf| !leaf.decoded()) {
        // Some are cut out of an encoding we have, as a hint with a new name is.
        let own = |word: &u32| table.find(*word).is_some_and(|l| l.name == leaf.name);
        let wrong = instances(leaf).filter(own).find(|&word| known(word));
        let named = wrong.map(decode);
        assert!(
            matches!(named, None | Some(Inst::Hint { .. })),
            "{}: {wrong:08x?} is {named:?}",
            leaf.name
        );
    }
}

#[test]
fn nothing_decodes_that_arm_does_not_know() {
    let table = Table::new();
    let mut random = Random(1);
    for _ in 0..1 << 22 {
        let word = random.word();
        match decode(word) {
            Inst::Undefined(_) | Inst::Sve(_) | Inst::Sme(_) | Inst::Amx(_) => {}
            inst => assert!(table.find(word).is_some(), "{word:08x} decodes to {inst:?}"),
        }
    }
}
