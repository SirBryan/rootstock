//! AES-256 and AES-128 in cipher block chaining: the key's schedule in Rust, and the blocks by the CPU's own instructions. The monitor has no
//! vector registers of its own, so what these need is kept meanwhile, and all are in the form that leaves no slow state behind.
pub const BLOCK: usize = 16;
const ROUNDS: usize = 14;

/// What each round adds. The 10 rounds of a short key are the last ones, so that both kinds end the same way.
#[repr(C, align(16))]
pub struct Schedule {
    rounds: [[u8; BLOCK]; ROUNDS + 1],
    /// The first that is used: 0 or [`SHORT`].
    first: usize,
}

/// Rounds that a key of 128 bits has fewer. The assembly below has the number too.
const SHORT: usize = 4;

/// Multiplies by x in AES's field.
const fn twice(a: u8) -> u8 {
    a << 1 ^ if a >> 7 != 0 { 0x1b } else { 0 }
}

const fn times(mut a: u8, mut b: u8) -> u8 {
    let mut sum = 0;
    while b != 0 {
        if b & 1 != 0 {
            sum ^= a;
        }
        a = twice(a);
        b >>= 1;
    }
    sum
}

/// Each byte's inverse in the field, turned about by the standard's sum.
const SUBSTITUTE: [u8; 256] = {
    let mut table = [0; 256];
    // Through all but 0 by a generator, 3, and its inverse, 0xf6.
    let (mut byte, mut inverse) = (1u8, 1u8);
    loop {
        let mut sum = inverse;
        let mut turn = 1;
        while turn < 5 {
            sum ^= inverse.rotate_left(turn);
            turn += 1;
        }
        table[byte as usize] = sum ^ 0x63;
        byte = times(byte, 3);
        inverse = times(inverse, 0xf6);
        if byte == 1 {
            break;
        }
    }
    table[0] = 0x63;
    table
};

impl Schedule {
    pub fn to_encrypt(key: &[u8; 32]) -> Schedule {
        Schedule::of(key.as_chunks().0, 0)
    }

    /// By a key of 128 bits.
    pub fn to_encrypt_short(key: &[u8; 16]) -> Schedule {
        Schedule::of(key.as_chunks().0, SHORT)
    }

    fn of(key: &[[u8; 4]], first: usize) -> Schedule {
        let mut rounds = [[0; BLOCK]; ROUNDS + 1];
        let words = rounds[first..].as_flattened_mut().as_chunks_mut::<4>().0;
        let len = key.len();
        let mut constant = 1;
        for at in 0..words.len() {
            if let Some(word) = key.get(at) {
                words[at] = *word;
                continue;
            }
            let mut last = words[at - 1];
            // Each word that a key begins anew, and the one in the middle of a long key.
            if at % len == 0 || len == 8 && at % len == 4 {
                last = last.map(|byte| SUBSTITUTE[usize::from(byte)]);
            }
            if at % len == 0 {
                last.rotate_left(1);
                last[0] ^= constant;
                constant = twice(constant);
            }
            let before = words[at - len];
            words[at] = core::array::from_fn(|n| before[n] ^ last[n]);
        }
        Schedule { rounds, first }
    }

    /// The same from its end, and all between the ends in the form that `aesdec` wants, which mixes a block's columns before it adds them.
    #[must_use]
    pub fn turned(mut self) -> Schedule {
        let first = self.first;
        self.rounds[first..].reverse();
        for column in self.rounds[first + 1..ROUNDS]
            .as_flattened_mut()
            .as_chunks_mut::<4>()
            .0
        {
            let old = *column;
            for (n, byte) in column.iter_mut().enumerate() {
                *byte = [14, 11, 13, 9]
                    .iter()
                    .enumerate()
                    .fold(0, |sum, (by, factor)| {
                        sum ^ times(old[(n + by) % 4], *factor)
                    });
            }
        }
        self
    }
}

/// Encrypts `blocks` blocks, and leaves in `chain` what the next one is to be chained to.
///
/// # Safety
/// The CPU has AES and AVX. All of `from` can be read and all of `to` written, nobody has a reference to `to`, and it is where `from`
/// is or apart from it.
#[cfg(target_arch = "x86_64")]
pub unsafe fn encrypt(
    schedule: &Schedule,
    chain: &mut [u8; BLOCK],
    from: *const u8,
    to: *mut u8,
    blocks: usize,
) {
    let mut kept = [0u8; 32];
    // SAFETY: the caller's, and places here. The register is as it was.
    unsafe {
        core::arch::asm!(
            "vmovups [{kept}], ymm0",
            "vmovdqu xmm0, [{chain}]",
            "test {left}, {left}",
            "jz 3f",
            "2:",
            "vpxor xmm0, xmm0, [{from}]",
            "vpxor xmm0, xmm0, [{first}]",
            "cmp {first}, {keys}",
            "jne 4f",
            ".irp at, 1, 2, 3, 4",
            "vaesenc xmm0, xmm0, [{keys} + 16 * \\at]",
            ".endr",
            "4:",
            ".irp at, 5, 6, 7, 8, 9, 10, 11, 12, 13",
            "vaesenc xmm0, xmm0, [{keys} + 16 * \\at]",
            ".endr",
            "vaesenclast xmm0, xmm0, [{keys} + 16 * 14]",
            "vmovdqu [{to}], xmm0",
            "add {from}, 16",
            "add {to}, 16",
            "dec {left}",
            "jnz 2b",
            "3:",
            "vmovdqu [{chain}], xmm0",
            "vmovups ymm0, [{kept}]",
            kept = in(reg) &raw mut kept, chain = in(reg) chain, keys = in(reg) &raw const schedule.rounds,
            first = in(reg) &raw const schedule.rounds[schedule.first],
            from = inout(reg) from => _, to = inout(reg) to => _, left = inout(reg) blocks => _,
            options(nostack)
        );
    }
}

/// The way back.
///
/// # Safety
/// As for [`encrypt`].
#[cfg(target_arch = "x86_64")]
pub unsafe fn decrypt(
    schedule: &Schedule,
    chain: &mut [u8; BLOCK],
    from: *const u8,
    to: *mut u8,
    blocks: usize,
) {
    let mut kept = [0u8; 96];
    // SAFETY: as above, with three registers.
    unsafe {
        core::arch::asm!(
            "vmovups [{kept}], ymm0",
            "vmovups [{kept} + 32], ymm1",
            "vmovups [{kept} + 64], ymm2",
            "vmovdqu xmm2, [{chain}]",
            "test {left}, {left}",
            "jz 3f",
            "2:",
            "vmovdqu xmm1, [{from}]",
            "vpxor xmm0, xmm1, [{first}]",
            "cmp {first}, {keys}",
            "jne 4f",
            ".irp at, 1, 2, 3, 4",
            "vaesdec xmm0, xmm0, [{keys} + 16 * \\at]",
            ".endr",
            "4:",
            ".irp at, 5, 6, 7, 8, 9, 10, 11, 12, 13",
            "vaesdec xmm0, xmm0, [{keys} + 16 * \\at]",
            ".endr",
            "vaesdeclast xmm0, xmm0, [{keys} + 16 * 14]",
            "vpxor xmm0, xmm0, xmm2",
            "vmovdqu [{to}], xmm0",
            // It may have been in the same place.
            "vmovdqa xmm2, xmm1",
            "add {from}, 16",
            "add {to}, 16",
            "dec {left}",
            "jnz 2b",
            "3:",
            "vmovdqu [{chain}], xmm2",
            "vmovups ymm0, [{kept}]",
            "vmovups ymm1, [{kept} + 32]",
            "vmovups ymm2, [{kept} + 64]",
            kept = in(reg) &raw mut kept, chain = in(reg) chain, keys = in(reg) &raw const schedule.rounds,
            first = in(reg) &raw const schedule.rounds[schedule.first],
            from = inout(reg) from => _, to = inout(reg) to => _, left = inout(reg) blocks => _,
            options(nostack)
        );
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    /// NIST SP 800-38A, F.2.5 and F.2.6.
    const KEY: [u8; 32] = bytes(
        0x603d_eb10_15ca_71be_2b73_aef0_857d_7781,
        0x1f35_2c07_3b61_08d7_2d98_10a3_0914_dff4,
    );
    const PLAIN: [u8; 32] = bytes(
        0x6bc1_bee2_2e40_9f96_e93d_7e11_7393_172a,
        0xae2d_8a57_1e03_ac9c_9eb7_6fac_45af_8e51,
    );
    const SECRET: [u8; 32] = bytes(
        0xf58c_4c04_d6e5_f1ba_779e_abfb_5f7b_fbd6,
        0x9cfc_4e96_7edb_808d_679f_777b_c670_2c7d,
    );

    const fn bytes(high: u128, low: u128) -> [u8; 32] {
        // SAFETY: both are 32 bytes, and any bytes are such ones.
        unsafe { core::mem::transmute([high.to_be_bytes(), low.to_be_bytes()]) }
    }

    fn can() -> bool {
        std::is_x86_feature_detected!("aes") && std::is_x86_feature_detected!("avx")
    }

    #[test]
    fn a_key_and_a_text_of_the_standard_give_its_answer_and_come_back() {
        if !can() {
            return;
        }
        let first: [u8; 16] = core::array::from_fn(|n| n as u8);
        let (mut chain, mut to) = (first, [0; 32]);
        // SAFETY: arrays of two blocks, apart.
        unsafe {
            encrypt(
                &Schedule::to_encrypt(&KEY),
                &mut chain,
                PLAIN.as_ptr(),
                to.as_mut_ptr(),
                2,
            )
        };
        assert_eq!(to, SECRET);
        assert_eq!(chain, SECRET[16..]);
        chain = first;
        let at = to.as_mut_ptr();
        // SAFETY: one array, in place.
        unsafe { decrypt(&Schedule::to_encrypt(&KEY).turned(), &mut chain, at, at, 2) };
        assert_eq!(to, PLAIN);
        assert_eq!(chain, SECRET[16..]);
    }

    /// The same document, F.2.1 and F.2.2.
    #[test]
    fn a_short_key_gives_the_standards_answer_too() {
        const KEY: u128 = 0x2b7e_1516_28ae_d2a6_abf7_1588_09cf_4f3c;
        const SECRET: [u8; 32] = bytes(
            0x7649_abac_8119_b246_cee9_8e9b_12e9_197d,
            0x5086_cb9b_5072_19ee_95db_113a_9176_78b2,
        );
        if !can() {
            return;
        }
        let first: [u8; 16] = core::array::from_fn(|n| n as u8);
        let (mut chain, mut to) = (first, [0; 32]);
        let schedule = Schedule::to_encrypt_short(&KEY.to_be_bytes());
        // SAFETY: arrays of two blocks, apart.
        unsafe { encrypt(&schedule, &mut chain, PLAIN.as_ptr(), to.as_mut_ptr(), 2) };
        assert_eq!(to, SECRET);
        chain = first;
        let at = to.as_mut_ptr();
        // SAFETY: one array, in place.
        unsafe { decrypt(&schedule.turned(), &mut chain, at, at, 2) };
        assert_eq!(to, PLAIN);
    }

    #[test]
    fn nothing_leaves_the_chain_as_it_was() {
        if !can() {
            return;
        }
        let mut chain = [7; 16];
        // SAFETY: no bytes.
        unsafe {
            encrypt(
                &Schedule::to_encrypt(&KEY),
                &mut chain,
                core::ptr::null(),
                core::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(chain, [7; 16]);
    }
}
