//! What this process may use of its host's CPU.

use std::arch::x86_64::{__cpuid_count, _xgetbv};

use state::Features;

/// What the CPU has beyond the least, as far as the system saves the registers for it.
#[must_use]
pub fn features() -> Features {
    // With it, the CPU has what is asked below.
    if !is_x86_feature_detected!("avx2") {
        return Features::default();
    }
    // A subleaf that the CPU doesn't know is all zeros.
    let [leaf, more] = [0, 1].map(|subleaf| __cpuid_count(7, subleaf));
    // SAFETY: the CPU has the instruction, and the system lets programs use it.
    let registers = unsafe { _xgetbv(0) };
    Features::of([leaf.ebx, leaf.ecx], [more.eax, more.edx], registers as u32)
}
