//! Arm's table of A64 encodings, `spec/a64.tsv`.

/// One instruction encoding.
#[derive(Debug)]
pub struct Leaf {
    /// Arm's name: `ADD_64_addsub_imm`.
    pub name: &'static str,
    /// The groups it is in: `dpimm/addsub_imm`.
    pub group: &'static str,
    /// The bits that must have their value in [`Leaf::value`].
    pub mask: u32,
    /// What the fixed bits are.
    pub value: u32,
    /// Bits that should have their value in [`Leaf::value`], but whose others are not undefined.
    pub loose: u32,
    /// The fields, as `name:high bit:low bit`: `Rn:9:5 Rd:4:0`.
    pub fields: &'static str,
    /// The features and field values it needs.
    pub condition: &'static str,
}

/// Extensions the decoder leaves out: no CPU a guest here is shown has them. Their words decode to
/// `Undefined`, as they must where the ID registers don't list the extension.
const LEFT_OUT: &[&str] = &[
    "FEAT_CFLT",
    "FEAT_CHK",
    "FEAT_CMH",
    "FEAT_CMPBR",
    "FEAT_CPA",
    "FEAT_D128",
    "FEAT_F16F32DOT",
    "FEAT_F16F32MM",
    "FEAT_F16MM",
    "FEAT_F8F16MM",
    "FEAT_F8F32MM",
    "FEAT_FAMINMAX",
    "FEAT_FP8",
    "FEAT_FPRCVT",
    "FEAT_FPv2",
    "FEAT_GCS",
    "FEAT_HINTE",
    "FEAT_LRCPC3",
    "FEAT_LSC64B",
    "FEAT_LSCP",
    "FEAT_LSE128",
    "FEAT_LSFE",
    "FEAT_LSUI",
    "FEAT_LUT",
    "FEAT_MOPS",
    "FEAT_PAuth_LR",
    "FEAT_PCDPHINT",
    "FEAT_RLCS",
    "FEAT_S1POE2",
    "FEAT_SYSINSTR128",
    "FEAT_SYSREG128",
    "FEAT_TEV",
    "FEAT_THE",
];

impl Leaf {
    /// Whether `word` is this instruction, its field values apart.
    #[must_use]
    pub fn holds(&self, word: u32) -> bool {
        word & self.mask == self.value & self.mask
    }

    /// Whether the decoder knows its extension.
    #[must_use]
    pub fn decoded(&self) -> bool {
        !LEFT_OUT
            .iter()
            .any(|feature| self.condition.contains(feature))
    }
}

/// The table, with an index by bits 28 to 21.
#[derive(Debug)]
pub struct Table {
    /// Every encoding, in Arm's order.
    pub leaves: Vec<Leaf>,
    index: Vec<Vec<usize>>,
}

impl Table {
    /// Reads the table.
    #[must_use]
    pub fn new() -> Table {
        let text = include_str!("../../../spec/a64.tsv");
        let leaves: Vec<Leaf> = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(leaf)
            .collect();
        let index = (0..256u32).map(|n| {
            let (mask, value) = (0xff << 21, n << 21);
            let meets = |l: &Leaf| (l.value ^ value) & l.mask & mask == 0;
            (0..leaves.len()).filter(|&i| meets(&leaves[i])).collect()
        });
        Table {
            index: index.collect(),
            leaves,
        }
    }

    /// The most particular encoding that holds `word`: some are cut out of others.
    #[must_use]
    pub fn find(&self, word: u32) -> Option<&Leaf> {
        let candidates = &self.index[(word >> 21 & 0xff) as usize];
        let holding = candidates
            .iter()
            .map(|&i| &self.leaves[i])
            .filter(|l| l.holds(word));
        holding.max_by_key(|l| l.mask.count_ones())
    }
}

impl Default for Table {
    fn default() -> Table {
        Table::new()
    }
}

fn leaf(line: &'static str) -> Option<Leaf> {
    let mut fields = line.split('\t');
    let (name, group) = (fields.next()?, fields.next()?);
    let mut hex = || u32::from_str_radix(fields.next()?, 16).ok();
    let (mask, value, loose) = (hex()?, hex()?, hex()?);
    Some(Leaf {
        name,
        group,
        mask,
        value,
        loose,
        fields: fields.next()?,
        condition: fields.next()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whole_table_is_read_and_found_by_its_words() {
        let table = Table::new();
        assert_eq!(table.leaves.len(), 2241);
        assert_eq!(
            table.find(0x9100_43e0).map(|l| l.name),
            Some("ADD_64_addsub_imm")
        );
        // NOP is cut out of HINT.
        assert_eq!(
            table.find(0xd503_201f).map(|l| l.name),
            Some("NOP_HI_hints")
        );
        assert!(table.find(0x0001_0000).is_none());
    }
}
