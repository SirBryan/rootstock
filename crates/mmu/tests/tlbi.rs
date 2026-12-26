//! Each `TLBI` of EL1, put together field by field as the manual writes them, against what `tlbi`
//! makes of it.
#[cfg(test)]
mod tests {
    use mmu::{Op, Regime, Registers, tlbi};

    /// 4 KiB pages in the low half and 16 KiB ones in the high half, both of 47 bits.
    fn regime() -> Regime {
        Regime::new(&Registers {
            sctlr: 1,
            tcr: 17 | 17 << 16 | 1 << 30,
            pa_bits: 40,
            ..Registers::default()
        })
        .unwrap()
    }

    const LOW: u64 = 0x0000_1234_5678_9000;
    const HIGH: u64 = 0xffff_8a5a_5a5a_4000;

    /// CRm, and whether it is for all vCPUs: `...OS`, `...IS` and the one without either.
    const BY_PAGE: [(u16, bool); 3] = [(1, true), (3, true), (7, false)];
    const BY_RANGE: [(u16, bool); 3] = [(5, true), (2, true), (6, false)];

    #[test]
    fn all_and_one_space() {
        for (crm, all) in BY_PAGE {
            assert_eq!(tlbi(crm, 0, 0, &regime()), Some((Op::All, all)));
            let space = tlbi(crm, 2, 0xabcd << 48, &regime());
            assert_eq!(space, Some((Op::Space(0xabcd), all)));
        }
    }

    #[test]
    fn a_page_by_its_address() {
        for (crm, all) in BY_PAGE {
            for (va, len) in [(LOW, 0x1000), (HIGH, 0x4000)] {
                // The level is a hint, and bits below the page are nothing.
                for noise in [0, 0xf << 44, (len >> 12) - 1] {
                    let value = 0xabcd << 48 | (va >> 12 & ((1 << 44) - 1)) | noise;
                    // VAE1, VALE1, then VAAE1, VAALE1.
                    for (op2, asid) in [(1, Some(0xabcd)), (5, Some(0xabcd)), (3, None), (7, None)]
                    {
                        let op = Op::Range { asid, va, len };
                        assert_eq!(tlbi(crm, op2, value, &regime()), Some((op, all)));
                    }
                }
            }
        }
    }

    #[test]
    fn a_page_of_unknown_size_is_the_largest() {
        let off = Regime::new(&Registers::default()).unwrap();
        let op = Op::Range {
            asid: None,
            va: LOW & !0xffff,
            len: 0x1_0000,
        };
        assert_eq!(tlbi(3, 3, LOW >> 12, &off), Some((op, true)));
    }

    #[test]
    fn a_range_of_pages() {
        for (crm, all) in BY_RANGE {
            for (size, page) in [(1, 12), (2, 14), (3, 16)] {
                for va in [LOW, HIGH, 0, !0] {
                    let first = va >> page;
                    for (scale, num, pages) in [
                        (0, 0, 2),
                        (0, 31, 64),
                        (1, 0, 64),
                        (2, 3, 4 * 2048),
                        (3, 31, 32 * 65536),
                    ] {
                        let value = 0xabcd << 48
                            | size << 46
                            | scale << 44
                            | num << 39
                            | 3 << 37
                            | first & ((1 << 37) - 1);
                        for (op2, asid) in
                            [(1, Some(0xabcd)), (5, Some(0xabcd)), (3, None), (7, None)]
                        {
                            let op = Op::Range {
                                asid,
                                va: first << page,
                                len: pages << page,
                            };
                            assert_eq!(tlbi(crm, op2, value, &regime()), Some((op, all)));
                        }
                    }
                }
            }
            // No page size.
            assert_eq!(tlbi(crm, 1, 0, &regime()), None);
        }
    }

    #[test]
    fn what_there_is_none_of() {
        for (crm, op2) in [
            (0, 1),
            (4, 1),
            (8, 0),
            (3, 4),
            (3, 6),
            (2, 0),
            (2, 2),
            (6, 4),
        ] {
            assert_eq!(tlbi(crm, op2, 1 << 46, &regime()), None, "{crm} {op2}");
        }
    }
}
