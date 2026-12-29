//! What the vCPUs do, in several ways each. Every way of a list keeps what the list says in that order, by
//! the ARM architecture's rules, but for the lists that say otherwise.
//!
//! A way may use `x8` to `x17` and `v0` to `v3`, and finds 0 in `x10` and `x11`, its answers. The comments
//! are what an assembler makes the words from.

use crate::Way;

/// Stores `x3` where `x6` points, and behind it `x4` where `x7` points.
pub(crate) const WW: &[Way] = &[
    Way {
        name: "dmb ishst",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd503_3abf, // dmb ishst
            0xf900_00e4, // str x4, [x7]
        ],
    },
    Way {
        name: "dmb ish",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd503_3bbf, // dmb ish
            0xf900_00e4, // str x4, [x7]
        ],
    },
    Way {
        name: "dsb ishst",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd503_3a9f, // dsb ishst
            0xf900_00e4, // str x4, [x7]
        ],
    },
    Way {
        name: "stlr",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xc89f_fce4, // stlr x4, [x7]
        ],
    },
    Way {
        name: "stlr w",
        words: &[
            0xb900_00c3, // str w3, [x6]
            0x889f_fce4, // stlr w4, [x7]
        ],
    },
    Way {
        name: "stlrb",
        words: &[
            0x3900_00c3, // strb w3, [x6]
            0x089f_fce4, // stlrb w4, [x7]
        ],
    },
    Way {
        name: "stlur",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd900_00e4, // stlur x4, [x7]
        ],
    },
    Way {
        name: "swpl",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xf864_80e8, // swpl x4, x8, [x7]
        ],
    },
    Way {
        name: "swpal",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xf8e4_80e8, // swpal x4, x8, [x7]
        ],
    },
    Way {
        name: "casl",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xf940_00e8, // ldr x8, [x7]
            0xaa08_03e9, // mov x9, x8
            0xc8a8_fce4, // casl x8, x4, [x7]
            0xeb09_011f, // cmp x8, x9
            0x54ff_ff81, // b.ne -4
        ],
    },
    Way {
        name: "caspl",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xa940_34ec, // ldp x12, x13, [x7]
            0xaa0c_03ee, // mov x14, x12
            0xaa0d_03ef, // mov x15, x13
            0xaa04_03f0, // mov x16, x4
            0xaa0d_03f1, // mov x17, x13
            0x482c_fcf0, // caspl x12, x13, x16, x17, [x7]
            0xeb0e_019f, // cmp x12, x14
            0xfa4f_01a0, // ccmp x13, x15, #0, eq
            0x54ff_ff01, // b.ne -8
        ],
    },
    Way {
        name: "stlxr",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xc85f_7ce8, // ldxr x8, [x7]
            0xc809_fce4, // stlxr w9, x4, [x7]
            0x35ff_ffc9, // cbnz w9, -2
        ],
    },
    Way {
        name: "stlxp",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xc87f_24e8, // ldxp x8, x9, [x7]
            0xc82c_a4e4, // stlxp w12, x4, x9, [x7]
            0x35ff_ffcc, // cbnz w12, -2
        ],
    },
    Way {
        name: "stp, stlr",
        words: &[
            0xa900_7cc3, // stp x3, xzr, [x6]
            0xc89f_fce4, // stlr x4, [x7]
        ],
    },
    Way {
        name: "str q, dmb ishst, stp",
        words: &[
            0x9e67_0060, // fmov d0, x3
            0x3d80_00c0, // str q0, [x6]
            0xd503_3abf, // dmb ishst
            0xa900_7ce4, // stp x4, xzr, [x7]
        ],
    },
    Way {
        name: "stp q, dmb ishst",
        words: &[
            0x9e67_0060, // fmov d0, x3
            0xad00_00c0, // stp q0, q0, [x6]
            0xd503_3abf, // dmb ishst
            0xf900_00e4, // str x4, [x7]
        ],
    },
    Way {
        name: "swp, dmb ishst",
        words: &[
            0xf823_80c8, // swp x3, x8, [x6]
            0xd503_3abf, // dmb ishst
            0xf900_00e4, // str x4, [x7]
        ],
    },
    Way {
        name: "stxr, dmb ishst",
        words: &[
            0xc85f_7cc8, // ldxr x8, [x6]
            0xc809_7cc3, // stxr w9, x3, [x6]
            0x35ff_ffc9, // cbnz w9, -2
            0xd503_3abf, // dmb ishst
            0xf900_00e4, // str x4, [x7]
        ],
    },
];

/// Loads `x10` from where `x6` points, and behind it `x11` from where `x7` points.
pub(crate) const RR: &[Way] = &[
    Way {
        name: "dmb ishld",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xd503_39bf, // dmb ishld
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "dmb ish",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xd503_3bbf, // dmb ish
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "dsb ishld",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xd503_399f, // dsb ishld
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "ldar",
        words: &[
            0xc8df_fcca, // ldar x10, [x6]
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "ldar w",
        words: &[
            0x88df_fcca, // ldar w10, [x6]
            0xb940_00eb, // ldr w11, [x7]
        ],
    },
    Way {
        name: "ldarb",
        words: &[
            0x08df_fcca, // ldarb w10, [x6]
            0x3940_00eb, // ldrb w11, [x7]
        ],
    },
    Way {
        name: "ldar, ldar",
        words: &[
            0xc8df_fcca, // ldar x10, [x6]
            0xc8df_fceb, // ldar x11, [x7]
        ],
    },
    Way {
        name: "ldapr",
        words: &[
            0xf8bf_c0ca, // ldapr x10, [x6]
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "ldapur",
        words: &[
            0xd940_00ca, // ldapur x10, [x6]
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "ldaxr",
        words: &[
            0xc85f_fcca, // ldaxr x10, [x6]
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "ldaxp",
        words: &[
            0xc87f_a0ca, // ldaxp x10, x8, [x6]
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "ldadda",
        words: &[
            0xf8bf_00ca, // ldadda xzr, x10, [x6]
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "ldsetal",
        words: &[
            0xf8ff_30ca, // ldsetal xzr, x10, [x6]
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "casa",
        words: &[
            0xd280_000a, // mov x10, #0
            0xc8ea_7cdf, // casa x10, xzr, [x6]
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "caspa",
        words: &[
            0xd280_0008, // mov x8, #0
            0xd280_0009, // mov x9, #0
            0x4868_7cc8, // caspa x8, x9, x8, x9, [x6]
            0xaa08_03ea, // mov x10, x8
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "address",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xca0a_0148, // eor x8, x10, x10
            0xf868_68eb, // ldr x11, [x7, x8]
        ],
    },
    Way {
        name: "isb",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xb400_002a, // cbz x10, 1
            0xd503_3fdf, // isb
            0xf940_00eb, // ldr x11, [x7]
        ],
    },
    Way {
        name: "ldp, dmb ishld, ldp",
        words: &[
            0xa940_20ca, // ldp x10, x8, [x6]
            0xd503_39bf, // dmb ishld
            0xa940_20eb, // ldp x11, x8, [x7]
        ],
    },
    Way {
        name: "ldr q, dmb ishld, ldr q",
        words: &[
            0x3dc0_00c0, // ldr q0, [x6]
            0xd503_39bf, // dmb ishld
            0x3dc0_00e1, // ldr q1, [x7]
            0x9e66_000a, // fmov x10, d0
            0x9e66_002b, // fmov x11, d1
        ],
    },
    Way {
        name: "ldar, ldr q",
        words: &[
            0xc8df_fcca, // ldar x10, [x6]
            0x3dc0_00e1, // ldr q1, [x7]
            0x9e66_002b, // fmov x11, d1
        ],
    },
];

/// Stores `x3` where `x6` points, and behind it loads `x10` from where `x7` points.
pub(crate) const WR: &[Way] = &[
    Way {
        name: "dmb ish",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd503_3bbf, // dmb ish
            0xf940_00ea, // ldr x10, [x7]
        ],
    },
    Way {
        name: "dsb ish",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd503_3b9f, // dsb ish
            0xf940_00ea, // ldr x10, [x7]
        ],
    },
    // Unlike `dmb ishst`: whichever accesses a DSB waits for, nothing behind it begins before it is done.
    Way {
        name: "dsb ishst",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd503_3a9f, // dsb ishst
            0xf940_00ea, // ldr x10, [x7]
        ],
    },
    Way {
        name: "dsb st",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd503_3e9f, // dsb st
            0xf940_00ea, // ldr x10, [x7]
        ],
    },
    Way {
        name: "stlr, ldar",
        words: &[
            0xc89f_fcc3, // stlr x3, [x6]
            0xc8df_fcea, // ldar x10, [x7]
        ],
    },
    Way {
        name: "stlrb, ldarb",
        words: &[
            0x089f_fcc3, // stlrb w3, [x6]
            0x08df_fcea, // ldarb w10, [x7]
        ],
    },
    Way {
        name: "stlur, ldar",
        words: &[
            0xd900_00c3, // stlur x3, [x6]
            0xc8df_fcea, // ldar x10, [x7]
        ],
    },
    Way {
        name: "stlr, ldaxr",
        words: &[
            0xc89f_fcc3, // stlr x3, [x6]
            0xc85f_fcea, // ldaxr x10, [x7]
        ],
    },
    Way {
        name: "stlr, ldadda",
        words: &[
            0xc89f_fcc3, // stlr x3, [x6]
            0xf8bf_00ea, // ldadda xzr, x10, [x7]
        ],
    },
    Way {
        name: "stlxr, ldar",
        words: &[
            0xc85f_7cc8, // ldxr x8, [x6]
            0xc809_fcc3, // stlxr w9, x3, [x6]
            0x35ff_ffc9, // cbnz w9, -2
            0xc8df_fcea, // ldar x10, [x7]
        ],
    },
    Way {
        name: "swpl, ldar",
        words: &[
            0xf863_80c8, // swpl x3, x8, [x6]
            0xc8df_fcea, // ldar x10, [x7]
        ],
    },
    Way {
        name: "caspl, ldar",
        words: &[
            0xd280_0008, // mov x8, #0
            0xd280_0009, // mov x9, #0
            0xaa03_03ec, // mov x12, x3
            0xd280_000d, // mov x13, #0
            0x4828_fccc, // caspl x8, x9, x12, x13, [x6]
            0xc8df_fcea, // ldar x10, [x7]
        ],
    },
    Way {
        name: "swpal elsewhere",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xf8e8_80a8, // swpal x8, x8, [x5]
            0xf940_00ea, // ldr x10, [x7]
        ],
    },
    Way {
        name: "stp, dmb ish, ldp",
        words: &[
            0xa900_7cc3, // stp x3, xzr, [x6]
            0xd503_3bbf, // dmb ish
            0xa940_20ea, // ldp x10, x8, [x7]
        ],
    },
    Way {
        name: "str q, dmb ish, ldr q",
        words: &[
            0x9e67_0060, // fmov d0, x3
            0x3d80_00c0, // str q0, [x6]
            0xd503_3bbf, // dmb ish
            0x3dc0_00e1, // ldr q1, [x7]
            0x9e66_002a, // fmov x10, d1
        ],
    },
    Way {
        name: "stxr, dmb ish, ldxr",
        words: &[
            0xc85f_7cc8, // ldxr x8, [x6]
            0xc809_7cc3, // stxr w9, x3, [x6]
            0x35ff_ffc9, // cbnz w9, -2
            0xd503_3bbf, // dmb ish
            0xc85f_7cea, // ldxr x10, [x7]
        ],
    },
];

/// The same, where the load may be done first.
pub(crate) const WR_LOOSE: &[Way] = &[
    Way {
        name: "nothing",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xf940_00ea, // ldr x10, [x7]
        ],
    },
    Way {
        name: "stlr, ldapr",
        words: &[
            0xc89f_fcc3, // stlr x3, [x6]
            0xf8bf_c0ea, // ldapr x10, [x7]
        ],
    },
    Way {
        name: "dmb ishst, dmb ishld",
        words: &[
            0xf900_00c3, // str x3, [x6]
            0xd503_3abf, // dmb ishst
            0xd503_39bf, // dmb ishld
            0xf940_00ea, // ldr x10, [x7]
        ],
    },
];

/// Loads `x10` from where `x6` points, and behind it stores `x3` where `x7` points.
pub(crate) const RW: &[Way] = &[
    Way {
        name: "dmb ishld",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xd503_39bf, // dmb ishld
            0xf900_00e3, // str x3, [x7]
        ],
    },
    Way {
        name: "dmb ish",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xd503_3bbf, // dmb ish
            0xf900_00e3, // str x3, [x7]
        ],
    },
    Way {
        name: "ldar",
        words: &[
            0xc8df_fcca, // ldar x10, [x6]
            0xf900_00e3, // str x3, [x7]
        ],
    },
    Way {
        name: "ldapr",
        words: &[
            0xf8bf_c0ca, // ldapr x10, [x6]
            0xf900_00e3, // str x3, [x7]
        ],
    },
    Way {
        name: "ldaxr",
        words: &[
            0xc85f_fcca, // ldaxr x10, [x6]
            0xf900_00e3, // str x3, [x7]
        ],
    },
    Way {
        name: "ldadda",
        words: &[
            0xf8bf_00ca, // ldadda xzr, x10, [x6]
            0xf900_00e3, // str x3, [x7]
        ],
    },
    Way {
        name: "stlr",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xc89f_fce3, // stlr x3, [x7]
        ],
    },
    Way {
        name: "stlxr",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xc85f_7ce8, // ldxr x8, [x7]
            0xc809_fce3, // stlxr w9, x3, [x7]
            0x35ff_ffc9, // cbnz w9, -2
        ],
    },
    Way {
        name: "swpl",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xf863_80e8, // swpl x3, x8, [x7]
        ],
    },
    Way {
        name: "address",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xca0a_0148, // eor x8, x10, x10
            0xf828_68e3, // str x3, [x7, x8]
        ],
    },
    Way {
        name: "data",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xca0a_0148, // eor x8, x10, x10
            0x8b03_0108, // add x8, x8, x3
            0xf900_00e8, // str x8, [x7]
        ],
    },
    Way {
        name: "branch",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xb400_002a, // cbz x10, 1
            0xf900_00e3, // str x3, [x7]
        ],
    },
    Way {
        name: "ldp, dmb ishld, stp",
        words: &[
            0xa940_20ca, // ldp x10, x8, [x6]
            0xd503_39bf, // dmb ishld
            0xa900_7ce3, // stp x3, xzr, [x7]
        ],
    },
];

/// Stores `x3` where `x6` points.
pub(crate) const W: &[Way] = &[
    Way {
        name: "str",
        words: &[
            0xf900_00c3, // str x3, [x6]
        ],
    },
    Way {
        name: "stlr",
        words: &[
            0xc89f_fcc3, // stlr x3, [x6]
        ],
    },
    Way {
        name: "swp",
        words: &[
            0xf823_80c8, // swp x3, x8, [x6]
        ],
    },
    Way {
        name: "stxr",
        words: &[
            0xc85f_7cc8, // ldxr x8, [x6]
            0xc809_7cc3, // stxr w9, x3, [x6]
            0x35ff_ffc9, // cbnz w9, -2
        ],
    },
    Way {
        name: "stp",
        words: &[
            0xa900_7cc3, // stp x3, xzr, [x6]
        ],
    },
    Way {
        name: "str q",
        words: &[
            0x9e67_0060, // fmov d0, x3
            0x3d80_00c0, // str q0, [x6]
        ],
    },
    Way {
        name: "casp",
        words: &[
            0xa940_34cc, // ldp x12, x13, [x6]
            0xaa0c_03ee, // mov x14, x12
            0xaa0d_03ef, // mov x15, x13
            0xaa03_03f0, // mov x16, x3
            0xaa0d_03f1, // mov x17, x13
            0x482c_7cd0, // casp x12, x13, x16, x17, [x6]
            0xeb0e_019f, // cmp x12, x14
            0xfa4f_01a0, // ccmp x13, x15, #0, eq
            0x54ff_ff01, // b.ne -8
        ],
    },
];

/// The same, in no more than 8 bytes.
pub(crate) const W_IN_8: &[Way] = &[
    Way {
        name: "str",
        words: &[
            0xf900_00c3, // str x3, [x6]
        ],
    },
    Way {
        name: "str w",
        words: &[
            0xb900_00c3, // str w3, [x6]
        ],
    },
    Way {
        name: "strb",
        words: &[
            0x3900_00c3, // strb w3, [x6]
        ],
    },
    Way {
        name: "stlr",
        words: &[
            0xc89f_fcc3, // stlr x3, [x6]
        ],
    },
    Way {
        name: "swp",
        words: &[
            0xf823_80c8, // swp x3, x8, [x6]
        ],
    },
    Way {
        name: "stxr",
        words: &[
            0xc85f_7cc8, // ldxr x8, [x6]
            0xc809_7cc3, // stxr w9, x3, [x6]
            0x35ff_ffc9, // cbnz w9, -2
        ],
    },
    Way {
        name: "str d",
        words: &[
            0x9e67_0060, // fmov d0, x3
            0xfd00_00c0, // str d0, [x6]
        ],
    },
];

/// Loads `x10` and then `x11` from the same place, where `x6` points.
pub(crate) const SAME: &[Way] = &[
    Way {
        name: "ldr, ldr",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xf940_00cb, // ldr x11, [x6]
        ],
    },
    Way {
        name: "ldr w, ldr",
        words: &[
            0xb940_00ca, // ldr w10, [x6]
            0xf940_00cb, // ldr x11, [x6]
        ],
    },
    Way {
        name: "ldr, ldrb",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0x3940_00cb, // ldrb w11, [x6]
        ],
    },
    Way {
        name: "ldp, ldr",
        words: &[
            0xa940_20ca, // ldp x10, x8, [x6]
            0xf940_00cb, // ldr x11, [x6]
        ],
    },
    Way {
        name: "ldr, ldp",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xa940_20cb, // ldp x11, x8, [x6]
        ],
    },
    Way {
        name: "ldr q, ldr",
        words: &[
            0x3dc0_00c0, // ldr q0, [x6]
            0xf940_00cb, // ldr x11, [x6]
            0x9e66_000a, // fmov x10, d0
        ],
    },
    Way {
        name: "ldxr, ldr",
        words: &[
            0xc85f_7cca, // ldxr x10, [x6]
            0xf940_00cb, // ldr x11, [x6]
        ],
    },
    Way {
        name: "ldr, ldar",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0xc8df_fccb, // ldar x11, [x6]
        ],
    },
];

/// Adds one where `x6` points, or tries to, where bit 0 is 0. `x10` is what was there.
pub(crate) const ADD: &[Way] = &[
    Way {
        name: "ldxr, stxr",
        words: &[
            0xc85f_7cca, // ldxr x10, [x6]
            0x9100_0548, // add x8, x10, #1
            0xc80b_7cc8, // stxr w11, x8, [x6]
        ],
    },
    Way {
        name: "ldaxr, stlxr w",
        words: &[
            0x885f_fcca, // ldaxr w10, [x6]
            0x1100_0548, // add w8, w10, #1
            0x880b_fcc8, // stlxr w11, w8, [x6]
        ],
    },
    Way {
        name: "ldxrb, stxrb",
        words: &[
            0x085f_7cca, // ldxrb w10, [x6]
            0x1100_0548, // add w8, w10, #1
            0x080b_7cc8, // stxrb w11, w8, [x6]
        ],
    },
    Way {
        name: "ldxp, stxp",
        words: &[
            0xc87f_24ca, // ldxp x10, x9, [x6]
            0x9100_0548, // add x8, x10, #1
            0xc82b_24c8, // stxp w11, x8, x9, [x6]
        ],
    },
    Way {
        name: "ldxp, stxp w",
        words: &[
            0x887f_24ca, // ldxp w10, w9, [x6]
            0x1100_0548, // add w8, w10, #1
            0x882b_24c8, // stxp w11, w8, w9, [x6]
        ],
    },
    Way {
        name: "ldr, cas",
        words: &[
            0xf940_00ca, // ldr x10, [x6]
            0x9100_0548, // add x8, x10, #1
            0xaa0a_03e9, // mov x9, x10
            0xc8a9_7cc8, // cas x9, x8, [x6]
        ],
    },
    Way {
        name: "ldrb, casb",
        words: &[
            0x3940_00ca, // ldrb w10, [x6]
            0x1100_0548, // add w8, w10, #1
            0x2a0a_03e9, // mov w9, w10
            0x08a9_7cc8, // casb w9, w8, [x6]
        ],
    },
    Way {
        name: "ldp, casp",
        words: &[
            0xa940_2cca, // ldp x10, x11, [x6]
            0xaa0a_03ec, // mov x12, x10
            0xaa0b_03ed, // mov x13, x11
            0x9100_0548, // add x8, x10, #1
            0xaa0b_03e9, // mov x9, x11
            0x482c_7cc8, // casp x12, x13, x8, x9, [x6]
        ],
    },
    Way {
        name: "ldadd",
        words: &[
            0xd280_0028, // mov x8, #1
            0xf828_00ca, // ldadd x8, x10, [x6]
        ],
    },
    Way {
        name: "ldset",
        words: &[
            0xd280_0028, // mov x8, #1
            0xf828_30ca, // ldset x8, x10, [x6]
        ],
    },
    Way {
        name: "ldeor",
        words: &[
            0xd280_0028, // mov x8, #1
            0xf828_20ca, // ldeor x8, x10, [x6]
        ],
    },
    Way {
        name: "stadd",
        words: &[
            0xd280_0028, // mov x8, #1
            0xf828_00df, // stadd x8, [x6]
            0xd280_008a, // mov x10, #4
        ],
    },
    Way {
        name: "stset",
        words: &[
            0xd280_0028, // mov x8, #1
            0xf828_30df, // stset x8, [x6]
            0xd280_008a, // mov x10, #4
        ],
    },
];

/// The same, and keeps the 8 bytes behind it as it found them.
pub(crate) const ADD_16: &[Way] = &[
    Way {
        name: "ldxp, stxp",
        words: &[
            0xc87f_24ca, // ldxp x10, x9, [x6]
            0x9100_0548, // add x8, x10, #1
            0xc82b_24c8, // stxp w11, x8, x9, [x6]
        ],
    },
    Way {
        name: "ldaxp, stlxp",
        words: &[
            0xc87f_a4ca, // ldaxp x10, x9, [x6]
            0x9100_0548, // add x8, x10, #1
            0xc82b_a4c8, // stlxp w11, x8, x9, [x6]
        ],
    },
    Way {
        name: "ldp, casp",
        words: &[
            0xa940_2cca, // ldp x10, x11, [x6]
            0xaa0a_03ec, // mov x12, x10
            0xaa0b_03ed, // mov x13, x11
            0x9100_0548, // add x8, x10, #1
            0xaa0b_03e9, // mov x9, x11
            0x482c_7cc8, // casp x12, x13, x8, x9, [x6]
        ],
    },
    Way {
        name: "ldp, caspal",
        words: &[
            0xa940_2cca, // ldp x10, x11, [x6]
            0xaa0a_03ec, // mov x12, x10
            0xaa0b_03ed, // mov x13, x11
            0x9100_0548, // add x8, x10, #1
            0xaa0b_03e9, // mov x9, x11
            0x486c_fcc8, // caspal x12, x13, x8, x9, [x6]
        ],
    },
];

/// Stores `x3` where `x6` points, then 1 where `x7` does, zeros the block of the first, and stores 2 where `x7`
/// points.
pub(crate) const ZERO: &[Way] = &[
    Way {
        name: "dc zva",
        words: &[
            0xd280_0028, // mov x8, #1
            0xd280_0049, // mov x9, #2
            0xf900_00c3, // str x3, [x6]
            0xc89f_fce8, // stlr x8, [x7]
            0xd503_3abf, // dmb ishst
            0xd50b_7426, // dc zva, x6
            0xd503_3abf, // dmb ishst
            0xf900_00e9, // str x9, [x7]
        ],
    },
    Way {
        name: "dc zva, stlr",
        words: &[
            0xd280_0028, // mov x8, #1
            0xd280_0049, // mov x9, #2
            0xf900_00c3, // str x3, [x6]
            0xc89f_fce8, // stlr x8, [x7]
            0xd503_3abf, // dmb ishst
            0xd50b_7426, // dc zva, x6
            0xc89f_fce9, // stlr x9, [x7]
        ],
    },
];

/// Stores 8 bytes of ones and of zeros by turns where `x6` points. `x3` is -1.
pub(crate) const STORE_8: &[Way] = &[
    Way {
        name: "str",
        words: &[
            0xd280_0107, // mov x7, #8
            0xf900_00c3, // str x3, [x6]
            0xf900_00df, // str xzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "stlr",
        words: &[
            0xd280_0107, // mov x7, #8
            0xc89f_fcc3, // stlr x3, [x6]
            0xc89f_fcdf, // stlr xzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    // Of a pair of 32 bits each, too, FEAT_LSE2 promises all 8 bytes at once.
    Way {
        name: "stp w",
        words: &[
            0xd280_0107, // mov x7, #8
            0x2900_0cc3, // stp w3, w3, [x6]
            0x2900_7cdf, // stp wzr, wzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "str d",
        words: &[
            0x9e67_0060, // fmov d0, x3
            0x2f00_e401, // movi d1, #0
            0xd280_0107, // mov x7, #8
            0xfd00_00c0, // str d0, [x6]
            0xfd00_00c1, // str d1, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "swp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xf823_80c8, // swp x3, x8, [x6]
            0xf83f_80c8, // swp xzr, x8, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "ldset, ldclr",
        words: &[
            0xd280_0107, // mov x7, #8
            0xf823_30c8, // ldset x3, x8, [x6]
            0xf823_10c8, // ldclr x3, x8, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "ldxr, stxr",
        words: &[
            0xd280_0107, // mov x7, #8
            0xc85f_7cc8, // ldxr x8, [x6]
            0xc809_7cc3, // stxr w9, x3, [x6]
            0xc85f_7cc8, // ldxr x8, [x6]
            0xc809_7cdf, // stxr w9, xzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    // These two take both words of 32 bits at once, with LSE2 or without.
    Way {
        name: "ldxp w, stxp w",
        words: &[
            0xd280_0107, // mov x7, #8
            0x887f_24c8, // ldxp w8, w9, [x6]
            0x882c_0cc3, // stxp w12, w3, w3, [x6]
            0x887f_24c8, // ldxp w8, w9, [x6]
            0x882c_7cdf, // stxp w12, wzr, wzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "casp w",
        words: &[
            0xd280_000c, // mov x12, #0
            0xd280_000d, // mov x13, #0
            0xaa03_03ee, // mov x14, x3
            0xaa03_03ef, // mov x15, x3
            0xd280_0010, // mov x16, #0
            0xd280_0011, // mov x17, #0
            0xd280_0107, // mov x7, #8
            0x082c_7cce, // casp w12, w13, w14, w15, [x6]
            0xaa0e_03ec, // mov x12, x14
            0xaa0f_03ed, // mov x13, x15
            0x082c_7cd0, // casp w12, w13, w16, w17, [x6]
            0xaa10_03ec, // mov x12, x16
            0xaa11_03ed, // mov x13, x17
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff27, // cbnz x7, -7
        ],
    },
];

/// Loads 8 bytes several times from where `x6` points. `x10` counts those that are neither ones nor zeros.
pub(crate) const LOAD_8: &[Way] = &[
    Way {
        name: "ldr",
        words: &[
            0xd280_0107, // mov x7, #8
            0xf940_00c8, // ldr x8, [x6]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "ldar",
        words: &[
            0xd280_0107, // mov x7, #8
            0xc8df_fcc8, // ldar x8, [x6]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "ldp w",
        words: &[
            0xd280_0107, // mov x7, #8
            0x2940_24c8, // ldp w8, w9, [x6]
            0xaa09_8108, // orr x8, x8, x9, lsl #32
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff47, // cbnz x7, -6
        ],
    },
    Way {
        name: "ldr d",
        words: &[
            0xd280_0107, // mov x7, #8
            0xfd40_00c0, // ldr d0, [x6]
            0x9e66_0008, // fmov x8, d0
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff47, // cbnz x7, -6
        ],
    },
    Way {
        name: "ldxr",
        words: &[
            0xd280_0107, // mov x7, #8
            0xc85f_7cc8, // ldxr x8, [x6]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "ldadd",
        words: &[
            0xd280_0107, // mov x7, #8
            0xf83f_00c8, // ldadd xzr, x8, [x6]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "ldxp w",
        words: &[
            0xd280_0107, // mov x7, #8
            0x887f_24c8, // ldxp w8, w9, [x6]
            0xaa09_8108, // orr x8, x8, x9, lsl #32
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff47, // cbnz x7, -6
        ],
    },
    Way {
        name: "casp w",
        words: &[
            0xd280_0107, // mov x7, #8
            0xd280_0008, // mov x8, #0
            0xd280_0009, // mov x9, #0
            0x0828_7cc8, // casp w8, w9, w8, w9, [x6]
            0xaa09_8108, // orr x8, x8, x9, lsl #32
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff07, // cbnz x7, -8
        ],
    },
];

/// The same with 4 bytes, and with 4 behind them.
pub(crate) const STORE_4: &[Way] = &[
    Way {
        name: "str w",
        words: &[
            0xd280_0107, // mov x7, #8
            0xb900_00c3, // str w3, [x6]
            0xb900_00df, // str wzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "stlr w",
        words: &[
            0xd280_0107, // mov x7, #8
            0x889f_fcc3, // stlr w3, [x6]
            0x889f_fcdf, // stlr wzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "stp w",
        words: &[
            0xd280_0107, // mov x7, #8
            0x2900_0cc3, // stp w3, w3, [x6]
            0x2900_7cdf, // stp wzr, wzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "str s",
        words: &[
            0x9e67_0060, // fmov d0, x3
            0x2f00_e401, // movi d1, #0
            0xd280_0107, // mov x7, #8
            0xbd00_00c0, // str s0, [x6]
            0xbd00_00c1, // str s1, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "stp s",
        words: &[
            0x9e67_0060, // fmov d0, x3
            0x2f00_e401, // movi d1, #0
            0xd280_0107, // mov x7, #8
            0x2d00_00c0, // stp s0, s0, [x6]
            0x2d00_04c1, // stp s1, s1, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "swp w",
        words: &[
            0xd280_0107, // mov x7, #8
            0xb823_80c8, // swp w3, w8, [x6]
            0xb83f_80c8, // swp wzr, w8, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
];

/// The same with the first 4 bytes.
pub(crate) const LOAD_4: &[Way] = &[
    Way {
        name: "ldrsw",
        words: &[
            0xd280_0107, // mov x7, #8
            0xb980_00c8, // ldrsw x8, [x6]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "ldar w",
        words: &[
            0xd280_0107, // mov x7, #8
            0x88df_fcc8, // ldar w8, [x6]
            0x9340_7d08, // sxtw x8, w8
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff47, // cbnz x7, -6
        ],
    },
    Way {
        name: "ldpsw",
        words: &[
            0xd280_0107, // mov x7, #8
            0x6940_24c8, // ldpsw x8, x9, [x6]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "ldp w",
        words: &[
            0xd280_0107, // mov x7, #8
            0x2940_24c8, // ldp w8, w9, [x6]
            0x9340_7d08, // sxtw x8, w8
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff47, // cbnz x7, -6
        ],
    },
    Way {
        name: "ldp s",
        words: &[
            0xd280_0107, // mov x7, #8
            0x2d40_04c0, // ldp s0, s1, [x6]
            0x1e26_0008, // fmov w8, s0
            0x9340_7d08, // sxtw x8, w8
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff27, // cbnz x7, -7
        ],
    },
];

/// The same with 2 bytes.
pub(crate) const STORE_2: &[Way] = &[
    Way {
        name: "strh",
        words: &[
            0xd280_0107, // mov x7, #8
            0x7900_00c3, // strh w3, [x6]
            0x7900_00df, // strh wzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "stlrh",
        words: &[
            0xd280_0107, // mov x7, #8
            0x489f_fcc3, // stlrh w3, [x6]
            0x489f_fcdf, // stlrh wzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "swph",
        words: &[
            0xd280_0107, // mov x7, #8
            0x7823_80c8, // swph w3, w8, [x6]
            0x783f_80c8, // swph wzr, w8, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
];

/// The same with 2 bytes.
pub(crate) const LOAD_2: &[Way] = &[
    Way {
        name: "ldrsh",
        words: &[
            0xd280_0107, // mov x7, #8
            0x7980_00c8, // ldrsh x8, [x6]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "ldarh",
        words: &[
            0xd280_0107, // mov x7, #8
            0x48df_fcc8, // ldarh w8, [x6]
            0x9340_3d08, // sxth x8, w8
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff47, // cbnz x7, -6
        ],
    },
];

/// The same with 16 bytes.
pub(crate) const STORE_16: &[Way] = &[
    Way {
        name: "stp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xa900_0cc3, // stp x3, x3, [x6]
            0xa900_7cdf, // stp xzr, xzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "stnp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xa800_0cc3, // stnp x3, x3, [x6]
            0xa800_7cdf, // stnp xzr, xzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "ldxp, stxp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xc87f_24c8, // ldxp x8, x9, [x6]
            0xc82c_0cc3, // stxp w12, x3, x3, [x6]
            0xc87f_24c8, // ldxp x8, x9, [x6]
            0xc82c_7cdf, // stxp w12, xzr, xzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff67, // cbnz x7, -5
        ],
    },
    Way {
        name: "casp",
        words: &[
            0xd280_000c, // mov x12, #0
            0xd280_000d, // mov x13, #0
            0xaa03_03ee, // mov x14, x3
            0xaa03_03ef, // mov x15, x3
            0xd280_0010, // mov x16, #0
            0xd280_0011, // mov x17, #0
            0xd280_0107, // mov x7, #8
            0x482c_7cce, // casp x12, x13, x14, x15, [x6]
            0xaa0e_03ec, // mov x12, x14
            0xaa0f_03ed, // mov x13, x15
            0x482c_7cd0, // casp x12, x13, x16, x17, [x6]
            0xaa10_03ec, // mov x12, x16
            0xaa11_03ed, // mov x13, x17
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff27, // cbnz x7, -7
        ],
    },
];

/// The same with 16 bytes.
pub(crate) const LOAD_16: &[Way] = &[
    Way {
        name: "ldp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xa940_24c8, // ldp x8, x9, [x6]
            0xeb09_011f, // cmp x8, x9
            0x9a8a_054a, // cinc x10, x10, ne
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff27, // cbnz x7, -7
        ],
    },
    Way {
        name: "ldnp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xa840_24c8, // ldnp x8, x9, [x6]
            0xeb09_011f, // cmp x8, x9
            0x9a8a_054a, // cinc x10, x10, ne
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff27, // cbnz x7, -7
        ],
    },
    Way {
        name: "ldxp, stxp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xc87f_24c8, // ldxp x8, x9, [x6]
            0xc82c_24c8, // stxp w12, x8, x9, [x6]
            0x35ff_ffcc, // cbnz w12, -2
            0xeb09_011f, // cmp x8, x9
            0x9a8a_054a, // cinc x10, x10, ne
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_fee7, // cbnz x7, -9
        ],
    },
    Way {
        name: "casp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xd280_0008, // mov x8, #0
            0xd280_0009, // mov x9, #0
            0x4828_7cc8, // casp x8, x9, x8, x9, [x6]
            0xeb09_011f, // cmp x8, x9
            0x9a8a_054a, // cinc x10, x10, ne
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_fee7, // cbnz x7, -9
        ],
    },
];

/// Stores as `STORE_16` does, where only each 8 bytes are one access.
pub(crate) const STORE_HALVES: &[Way] = &[
    Way {
        name: "stp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xa900_0cc3, // stp x3, x3, [x6]
            0xa900_7cdf, // stp xzr, xzr, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "str q",
        words: &[
            0x4e08_0c60, // dup v0.2d, x3
            0x6f00_e401, // movi v1.2d, #0000000000000000
            0xd280_0107, // mov x7, #8
            0x3d80_00c0, // str q0, [x6]
            0x3d80_00c1, // str q1, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "stp q",
        words: &[
            0x4e08_0c60, // dup v0.2d, x3
            0x6f00_e401, // movi v1.2d, #0000000000000000
            0xd280_0107, // mov x7, #8
            0xad00_00c0, // stp q0, q0, [x6]
            0xad00_04c1, // stp q1, q1, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "stp d",
        words: &[
            0x4e08_0c60, // dup v0.2d, x3
            0x6f00_e401, // movi v1.2d, #0000000000000000
            0xd280_0107, // mov x7, #8
            0x6d00_00c0, // stp d0, d0, [x6]
            0x6d00_04c1, // stp d1, d1, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
    Way {
        name: "st1",
        words: &[
            0x4e08_0c60, // dup v0.2d, x3
            0x6f00_e401, // movi v1.2d, #0000000000000000
            0xd280_0107, // mov x7, #8
            0x4c00_7cc0, // st1 { v0.2d }, [x6]
            0x4c00_7cc1, // st1 { v1.2d }, [x6]
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ffa7, // cbnz x7, -3
        ],
    },
];

/// The same.
pub(crate) const LOAD_HALVES: &[Way] = &[
    Way {
        name: "ldp",
        words: &[
            0xd280_0107, // mov x7, #8
            0xa940_24c8, // ldp x8, x9, [x6]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0x9100_0529, // add x9, x9, #1
            0xf100_053f, // cmp x9, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_ff07, // cbnz x7, -8
        ],
    },
    Way {
        name: "ldr q",
        words: &[
            0xd280_0107, // mov x7, #8
            0x3dc0_00c0, // ldr q0, [x6]
            0x4e08_3c08, // mov x8, v0.d[0]
            0x4e18_3c09, // mov x9, v0.d[1]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0x9100_0529, // add x9, x9, #1
            0xf100_053f, // cmp x9, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_fec7, // cbnz x7, -10
        ],
    },
    Way {
        name: "ldp q",
        words: &[
            0xd280_0107, // mov x7, #8
            0xad40_04c0, // ldp q0, q1, [x6]
            0x4e08_3c08, // mov x8, v0.d[0]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0x4e18_3c08, // mov x8, v0.d[1]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0x4e08_3c28, // mov x8, v1.d[0]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0x4e18_3c28, // mov x8, v1.d[1]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_fdc7, // cbnz x7, -18
        ],
    },
    Way {
        name: "ldp d",
        words: &[
            0xd280_0107, // mov x7, #8
            0x6d40_04c0, // ldp d0, d1, [x6]
            0x9e66_0008, // fmov x8, d0
            0x9e66_0029, // fmov x9, d1
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0x9100_0529, // add x9, x9, #1
            0xf100_053f, // cmp x9, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_fec7, // cbnz x7, -10
        ],
    },
    Way {
        name: "ld1",
        words: &[
            0xd280_0107, // mov x7, #8
            0x4c40_7cc0, // ld1 { v0.2d }, [x6]
            0x4e08_3c08, // mov x8, v0.d[0]
            0x4e18_3c09, // mov x9, v0.d[1]
            0x9100_0508, // add x8, x8, #1
            0xf100_051f, // cmp x8, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0x9100_0529, // add x9, x9, #1
            0xf100_053f, // cmp x9, #1
            0x9a8a_954a, // cinc x10, x10, hi
            0xd100_04e7, // sub x7, x7, #1
            0xb5ff_fec7, // cbnz x7, -10
        ],
    },
];

/// Stores `x3` where `x6` points and in the 8 bytes behind it, and then `x4` where `x7` points.
pub(crate) const BULK: &[Way] = &[
    Way {
        name: "stp, stlr",
        words: &[
            0xa900_0cc3, // stp x3, x3, [x6]
            0xc89f_fce4, // stlr x4, [x7]
        ],
    },
    Way {
        name: "str q, dmb ishst",
        words: &[
            0x4e08_0c60, // dup v0.2d, x3
            0x3d80_00c0, // str q0, [x6]
            0xd503_3abf, // dmb ishst
            0xf900_00e4, // str x4, [x7]
        ],
    },
    Way {
        name: "stp q, dmb ishst",
        words: &[
            0x4e08_0c60, // dup v0.2d, x3
            0xad00_00c0, // stp q0, q0, [x6]
            0xd503_3abf, // dmb ishst
            0xf900_00e4, // str x4, [x7]
        ],
    },
    Way {
        name: "st1, stlr",
        words: &[
            0x4e08_0c60, // dup v0.2d, x3
            0x4e08_0c61, // dup v1.2d, x3
            0x4c00_acc0, // st1 { v0.2d, v1.2d }, [x6]
            0xc89f_fce4, // stlr x4, [x7]
        ],
    },
];
