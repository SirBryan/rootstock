//! A kernel hashes each page of code and libraries that it brings in: SHA-256 by the CPU's own instructions over 16 KiB,
//! which are in the caches already.
use core::arch::{asm, global_asm};

use super::measure;
use crate::mmu::{Granule, climb, fresh, reach};

global_asm!(
    ".arch_extension sha2",
    // Four rounds, and unless it is one of the last four times, the words for the rounds 16 further on.
    ".macro hash_rounds a, b, c, d, more",
    "ldr q5, [x3], #16",
    "add v5.4s, v5.4s, v\\a\\().4s",
    ".if \\more",
    "sha256su0 v\\a\\().4s, v\\b\\().4s",
    ".endif",
    "mov v22.16b, v18.16b",
    "sha256h q18, q19, v5.4s",
    "sha256h2 q19, q22, v5.4s",
    ".if \\more",
    "sha256su1 v\\a\\().4s, v\\c\\().4s, v\\d\\().4s",
    ".endif",
    ".endm",
    // The state at x0, x1 to x2 blocks of 64 bytes.
    // Its loop is within one page.
    ".balign 1024",
    ".globl case_hash",
    "case_hash:",
    "ld1 {{v18.4s, v19.4s}}, [x0]",
    "2:",
    "adr x3, 3f",
    "ld1 {{v0.16b-v3.16b}}, [x1], #64",
    "mov v20.16b, v18.16b",
    "mov v21.16b, v19.16b",
    ".irp n, 0, 1, 2, 3",
    "rev32 v\\n\\().16b, v\\n\\().16b",
    ".endr",
    ".rept 3",
    "hash_rounds 0, 1, 2, 3, 1",
    "hash_rounds 1, 2, 3, 0, 1",
    "hash_rounds 2, 3, 0, 1, 1",
    "hash_rounds 3, 0, 1, 2, 1",
    ".endr",
    "hash_rounds 0, 1, 2, 3, 0",
    "hash_rounds 1, 2, 3, 0, 0",
    "hash_rounds 2, 3, 0, 1, 0",
    "hash_rounds 3, 0, 1, 2, 0",
    "add v18.4s, v18.4s, v20.4s",
    "add v19.4s, v19.4s, v21.4s",
    "subs x2, x2, #1",
    "b.ne 2b",
    "st1 {{v18.4s, v19.4s}}, [x0]",
    "ret",
    ".balign 16",
    "3:",
    ".word 0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5",
    ".word 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174",
    ".word 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da",
    ".word 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967",
    ".word 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85",
    ".word 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070",
    ".word 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3",
    ".word 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2",
);

unsafe extern "C" {
    static case_hash: [u8; 0];
}

/// What a hash begins with.
const FIRST: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];
/// The first word of it behind a block of zeros.
const OF_ZEROS: u32 = 0xda56_98be;
const BLOCKS: u64 = (1 << 14) / 64;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

fn hash(state: &mut [u32; 8], at: u64, blocks: u64) {
    // SAFETY: reads that many blocks, writes the state, and the registers it takes are named or the ABI's to take.
    unsafe {
        asm!("bl {case_hash}", case_hash = sym case_hash, inout("x0") state.as_mut_ptr() => _,
            inout("x1") reach::<u8>(at) => _, inout("x2") blocks => _, clobber_abi("C"))
    };
}

extern "C" fn main() {
    set!("cpacr_el1", 3 << 20);
    let page = fresh(1);
    let mut state = FIRST;
    hash(&mut state, page, 1);
    assert!(state[0] == OF_ZEROS, "a wrong hash: {:x}", state[0]);
    measure("SHA-256 of 16 KiB", 4, || {
        for _ in 0..4 {
            hash(&mut state, page, BLOCKS);
        }
    });
}
