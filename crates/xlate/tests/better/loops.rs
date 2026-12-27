//! How long loops take in their quick and in their second version, for whoever changes one:
//!
//! `cargo test -p xlate --profile dist --test better -- --ignored --nocapture how_long`

/// A loop: its name, the word that is its head, and its words. X0 is the address of 8 KiB, and X2 counts the turns.
pub(super) const LOOPS: &[(&str, u16, &[u32])] = &[
    (
        "scan",
        2,
        &[
            0xaa00_03e4, // mov x4, x0
            0xd280_2005, // mov x5, #0x100
            0x3cc1_0480, // ldr q0, [x4], #0x10
            0x6e27_8c01, // cmeq.16b v1, v0, v7
            0x6e30_a821, // umaxv.16b b1, v1
            0x1e26_0026, // fmov w6, s1
            0x3500_0066, // cbnz w6, word 9
            0xf100_04a5, // subs x5, x5, #0x1
            0x54ff_ff41, // b.ne word 2
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_fec1, // b.ne _scan
        ],
    ),
    (
        "copy",
        3,
        &[
            0xaa00_03e4, // mov x4, x0
            0x9140_0407, // add x7, x0, #0x1, lsl #12
            0xd280_0805, // mov x5, #0x40
            0xad40_0480, // ldp q0, q1, [x4]
            0xad41_0c82, // ldp q2, q3, [x4, #0x20]
            0xad00_04e0, // stp q0, q1, [x7]
            0xad01_0ce2, // stp q2, q3, [x7, #0x20]
            0x9101_0084, // add x4, x4, #0x40
            0x9101_00e7, // add x7, x7, #0x40
            0xf100_04a5, // subs x5, x5, #0x1
            0x54ff_ff21, // b.ne word 3
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_fe81, // b.ne _copy
        ],
    ),
    (
        "chain",
        0,
        &[
            0xf940_0004, // ldr x4, [x0]
            0xdac1_47e4, // xpacd x4
            0xf940_0485, // ldr x5, [x4, #0x8]
            0xb940_1086, // ldr w6, [x4, #0x10]
            0xf100_00bf, // cmp x5, #0x0
            0x7a47_18c4, // ccmp w6, #0x7, #0x4, ne
            0x5400_0040, // b.eq word 8
            0x8b05_0108, // add x8, x8, x5
            0xd53b_d069, // mrs x9, TPIDRRO_EL0
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_fec1, // b.ne _chain
        ],
    ),
    (
        "digits",
        3,
        &[
            0xd280_0149, // mov x9, #0xa
            0xaa03_03e4, // mov x4, x3
            0x5280_00ca, // mov w10, #0x6
            0x9ac9_0885, // udiv x5, x4, x9
            0x9b09_90a6, // msub x6, x5, x9, x4
            0x8b06_0108, // add x8, x8, x6
            0xaa05_03e4, // mov x4, x5
            0x7100_054a, // subs w10, w10, #0x1
            0x54ff_ff61, // b.ne word 3
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_fee1, // b.ne word 1
        ],
    ),
    (
        "long",
        0,
        &[
            0xa940_1404, // ldp x4, x5, [x0]
            0xa941_1c06, // ldp x6, x7, [x0, #0x10]
            0xab04_014a, // adds x10, x10, x4
            0xba05_016b, // adcs x11, x11, x5
            0xba06_018c, // adcs x12, x12, x6
            0x9a07_01ad, // adc x13, x13, x7
            0x9b03_7d44, // mul x4, x10, x3
            0x9bc3_7d45, // umulh x5, x10, x3
            0x8b04_01ce, // add x14, x14, x4
            0xca05_01ef, // eor x15, x15, x5
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_fea1, // b.ne _long
        ],
    ),
    (
        "count",
        0,
        &[
            0x9101_0004, // add x4, x0, #0x40
            0x5280_0025, // mov w5, #0x1
            0xb825_0086, // ldadd w5, w6, [x4]
            0xb8e5_0086, // ldaddal w5, w6, [x4]
            0x5100_04c6, // sub w6, w6, #0x1
            0x3400_0066, // cbz w6, word 8
            0x1280_0025, // mov w5, #-0x2
            0xb865_0087, // ldaddl w5, w7, [x4]
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_fee1, // b.ne _count
        ],
    ),
    (
        "dot",
        2,
        &[
            0xaa00_03e4, // mov x4, x0
            0xd280_2005, // mov x5, #0x100
            0xfc40_8480, // ldr d0, [x4], #0x8
            0xfd44_0081, // ldr d1, [x4, #0x800]
            0x1f41_0802, // fmadd d2, d0, d1, d2
            0xf100_04a5, // subs x5, x5, #0x1
            0x54ff_ff81, // b.ne word 2
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_ff01, // b.ne _dot
        ],
    ),
    (
        "hash",
        1,
        &[
            0x5280_0205, // mov w5, #0x10
            0x3dc0_0004, // ldr q4, [x0]
            0x4eb0_8485, // add.4s v5, v4, v16
            0x4ea0_1c03, // mov.16b v3, v0
            0x5e05_4020, // sha256h.4s q0, q1, v5
            0x5e05_5061, // sha256h2.4s q1, q3, v5
            0x5e28_28c4, // sha256su0.4s v4, v6
            0x5e10_60e4, // sha256su1.4s v4, v7, v16
            0x7100_04a5, // subs w5, w5, #0x1
            0x54ff_ff01, // b.ne word 1
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_fea1, // b.ne _hash
        ],
    ),
    (
        "greatest",
        2,
        &[
            0xaa00_03e4, // mov x4, x0
            0xd280_2005, // mov x5, #0x100
            0xfc40_8480, // ldr d0, [x4], #0x8
            0x1e61_2000, // fcmp d0, d1
            0x1e61_cc01, // fcsel d1, d0, d1, gt
            0xf100_04a5, // subs x5, x5, #0x1
            0x54ff_ff81, // b.ne word 2
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_ff01, // b.ne _greatest
        ],
    ),
    (
        "calls",
        17,
        &[
            0xaa00_03f3, // mov x19, x0
            0x1400_0010, // b word 17
            0xf940_0408, // ldr x8, [x0, #0x8]
            0x8b01_0100, // add x0, x8, x1
            0xd65f_03c0, // ret
            0xa9be_57f4, // stp x20, x21, [sp, #-0x20]!
            0xa901_7bfd, // stp x29, x30, [sp, #0x10]
            0x9100_43fd, // add x29, sp, #0x10
            0xaa00_03f4, // mov x20, x0
            0xf940_0a95, // ldr x21, [x20, #0x10]
            0xf940_0e81, // ldr x1, [x20, #0x18]
            0x97ff_fff7, // bl word 2
            0x8b15_0000, // add x0, x0, x21
            0xf900_1280, // str x0, [x20, #0x20]
            0xa941_7bfd, // ldp x29, x30, [sp, #0x10]
            0xa8c2_57f4, // ldp x20, x21, [sp], #0x20
            0xd65f_03c0, // ret
            0xaa13_03e0, // mov x0, x19
            0x97ff_fff3, // bl word 5
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_ffa1, // b.ne word 17
        ],
    ),
    (
        "message",
        28,
        &[
            0xaa00_03f3, // mov x19, x0
            0x9101_0009, // add x9, x0, #0x40
            0xf900_0009, // str x9, [x0]
            0x9102_000a, // add x10, x0, #0x80
            0x5280_01eb, // mov w11, #0xf
            0xa900_2d2a, // stp x10, x11, [x9]
            0x5280_2474, // mov w20, #0x123
            0x1000_006c, // adr x12, word 10
            0xa903_3154, // stp x20, x12, [x10, #0x30]
            0x1400_0013, // b word 28
            0xb940_0808, // ldr w8, [x0, #0x8]
            0x0b03_0108, // add w8, w8, w3
            0xb900_0808, // str w8, [x0, #0x8]
            0xd65f_03c0, // ret
            0xb400_01a0, // cbz x0, word 27
            0xf940_0009, // ldr x9, [x0]
            0x927d_ad29, // and x9, x9, #0x7ffffffffff8
            0xa940_2d2a, // ldp x10, x11, [x9]
            0x8a0b_002c, // and x12, x1, x11
            0x8b0c_114d, // add x13, x10, x12, lsl #4
            0xa940_3dae, // ldp x14, x15, [x13]
            0xeb01_01df, // cmp x14, x1
            0x5400_0041, // b.ne word 24
            0xd61f_01e0, // br x15
            0x9100_058c, // add x12, x12, #0x1
            0x8a0b_018c, // and x12, x12, x11
            0xb5ff_ff2e, // cbnz x14, word 19
            0xd65f_03c0, // ret
            0xaa13_03e0, // mov x0, x19
            0xaa14_03e1, // mov x1, x20
            0x5280_00a3, // mov w3, #0x5
            0x97ff_ffef, // bl word 14
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_ff61, // b.ne word 28
        ],
    ),
    (
        "keep",
        25,
        &[
            0xaa00_03f3, // mov x19, x0
            0xd280_0028, // mov x8, #0x1
            0xf900_0c08, // str x8, [x0, #0x18]
            0x1400_0016, // b word 25
            0x9100_6009, // add x9, x0, #0x18
            0xf940_012a, // ldr x10, [x9]
            0xb7f8_00ea, // tbnz x10, #0x3f, word 13
            0x9100_094b, // add x11, x10, #0x2
            0xaa0a_03ec, // mov x12, x10
            0xc8ac_7d2b, // cas x12, x11, [x9]
            0xeb0a_019f, // cmp x12, x10
            0xaa0c_03ea, // mov x10, x12
            0x54ff_ff41, // b.ne word 6
            0xd65f_03c0, // ret
            0x9100_6009, // add x9, x0, #0x18
            0xf940_012a, // ldr x10, [x9]
            0xb7f8_010a, // tbnz x10, #0x3f, word 24
            0xf100_094b, // subs x11, x10, #0x2
            0x5400_00c3, // b.lo word 24
            0xaa0a_03ec, // mov x12, x10
            0xc8ac_fd2b, // casl x12, x11, [x9]
            0xeb0a_019f, // cmp x12, x10
            0xaa0c_03ea, // mov x10, x12
            0x54ff_ff21, // b.ne word 16
            0xd65f_03c0, // ret
            0xaa13_03e0, // mov x0, x19
            0x97ff_ffea, // bl word 4
            0xaa13_03e0, // mov x0, x19
            0x97ff_fff2, // bl word 14
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_ff61, // b.ne word 25
        ],
    ),
    (
        "clear",
        0,
        &[
            0xa900_7c1f, // stp xzr, xzr, [x0]
            0xa901_7c1f, // stp xzr, xzr, [x0, #0x10]
            0xa902_7c1f, // stp xzr, xzr, [x0, #0x20]
            0xa903_7c1f, // stp xzr, xzr, [x0, #0x30]
            0xa900_7fff, // stp xzr, xzr, [sp]
            0xa901_7fff, // stp xzr, xzr, [sp, #0x10]
            0xf100_0442, // subs x2, x2, #0x1
            0x54ff_ff21, // b.ne _clear
        ],
    ),
];
