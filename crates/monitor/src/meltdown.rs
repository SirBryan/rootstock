//! Whether this CPU keeps a program from reading ahead what only the kernel may. The ARM kernel is told that it does (`FEAT_CSV3`,
//! in `el1::identity`), as both are in one set of x86 tables: Intel's cores with the fault called Meltdown make that false.

/// `maker`: EBX, EDX and ECX of CPUID leaf 0. `capabilities`: IA32_ARCH_CAPABILITIES, on a CPU that has it. An Intel CPU without the fault
/// says so there (RDCL_NO), and no CPU of AMD's ever had it. Of any other that says nothing the answer is no.
pub(crate) fn is_ruled_out(maker: [u32; 3], capabilities: Option<u64>) -> bool {
    let amd = [*b"Auth", *b"enti", *b"cAMD"].map(u32::from_le_bytes);
    maker == amd || capabilities.is_some_and(|all| all & 1 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cpu_has_to_say_that_it_is_free_of_the_fault() {
        let maker = |name: &[u8; 12]| {
            let word =
                |n: usize| u32::from_le_bytes([name[n], name[n + 1], name[n + 2], name[n + 3]]);
            [word(0), word(4), word(8)]
        };
        let (amd, intel) = (maker(b"AuthenticAMD"), maker(b"GenuineIntel"));
        assert!(is_ruled_out(amd, None));
        assert!(is_ruled_out(intel, Some(1 | 1 << 5)));
        // Every bit but that one.
        assert!(!is_ruled_out(intel, Some(!1)));
        assert!(!is_ruled_out(intel, None), "Skylake");
    }
}
