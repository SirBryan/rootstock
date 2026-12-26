//! System registers: which bits of each keep what is written. The MMU is off.
//!
//! Told are the bits that every machine without the newest extensions has the same. **Choices:** a bit
//! of an extension the machine lacks may read as zero or as written, so such bits are left out, by the
//! mask in the list. The hypervisor keeps the OS lock (`oslar_el1` and its like) to itself, so nothing
//! is said of that. What the ID registers say is the machine's own and only remarked.

/// Writes zeros, ones and two patterns to a register, tells the bits of `mask` in what it reads after
/// each, and puts back what was there.
macro_rules! keeps {
    ($name:literal, $mask:expr) => {
        keeps!($name, $mask, $name)
    };
    ($name:literal, $mask:expr, $encoding:literal) => {{
        let mask: u64 = $mask;
        let before = read!($encoding);
        let read = [0, u64::MAX, 0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210].map(|value| {
            set!($encoding, value);
            read!($encoding) & mask
        });
        set!($encoding, before);
        say!(
            "{} of {mask:x}: {:x} {:x} {:x} {:x}",
            $name,
            read[0],
            read[1],
            read[2],
            read[3]
        );
    }};
}

pub(crate) fn run() {
    plain();
    pstate();
    translation();
    timers();
    debug();
    keys();
    identity();
    remarks();
}

fn plain() {
    keeps!("tpidr_el0", u64::MAX);
    keeps!("tpidrro_el0", u64::MAX);
    keeps!("tpidr_el1", u64::MAX);
    keeps!("sp_el0", u64::MAX);
    keeps!("elr_el1", u64::MAX);
    keeps!("far_el1", u64::MAX);
    keeps!("contextidr_el1", u64::MAX);
    keeps!("mair_el1", u64::MAX);
    // Its lowest 11 bits are the vectors' own.
    keeps!("vbar_el1", 0xffff_ffff_ffff);
    // Syndromes have more bits with newer extensions.
    keeps!("esr_el1", 0xffff_ffff);
    // Flags, masks, SP, level, IL, SS, PAN, UAO, DIT.
    keeps!("spsr_el1", 0xf1f0_03df);
    keeps!("cntkctl_el1", 0x3ff);
    keeps!("cpacr_el1", 3 << 20);
    keeps!("par_el1", 1);
}

fn pstate() {
    keeps!("nzcv", u64::MAX);
    keeps!("daif", u64::MAX);
    keeps!("pan", u64::MAX, "s3_0_c4_c2_3");
    keeps!("dit", u64::MAX, "s3_3_c4_c2_5");
    set!("cpacr_el1", 3 << 20);
    keeps!("fpcr", 0x07c0_0000, "s3_3_c4_c4_0");
    keeps!("fpsr", 0x0800_009f, "s3_3_c4_c4_1");
    set!("cpacr_el1", 0);
    for (what, value) in [
        ("daifset #15", {
            set!("daif", 0x3c0);
            read!("daif")
        }),
        ("currentel", read!("currentel")),
        ("spsel", read!("spsel")),
    ] {
        say!("{what}: {value:x}");
    }
}

fn translation() {
    // The table's address in 48 bits, a multiple of 16 here, and the ASID, of which every machine has 8.
    keeps!("ttbr0_el1", 0x00ff_ffff_ffff_fff0);
    keeps!("ttbr1_el1", 0x00ff_ffff_ffff_fff0);
    // Sizes, walk attributes, granules, ASID size, physical size, top byte ignored.
    keeps!("tcr_el1", 0x67_ffff_ffbf);
}

fn timers() {
    // Each with its interrupt masked, so that none is raised.
    for name in ["virtual", "physical"] {
        let virt = name == "virtual";
        if virt {
            set!("cntv_ctl_el0", 2);
            keeps!("cntv_cval_el0", u64::MAX);
            keeps!("cntv_ctl_el0", 3);
        } else {
            set!("cntp_ctl_el0", 2);
            keeps!("cntp_cval_el0", u64::MAX);
            keeps!("cntp_ctl_el0", 3);
        }
    }
    say!("cntfrq_el0: {}", read!("cntfrq_el0"));
}

fn debug() {
    // KDE, SS, MDE and TDCC, and those of a debugger in the machine.
    keeps!("mdscr_el1", 1 | 1 << 12 | 1 << 13 | 1 << 15);
    keeps!("dbgbvr0_el1", 0xffff_ffff_ffff);
    // E and PMC. The bits for the bytes compared are ones without AArch32.
    keeps!("dbgbcr0_el1", 1 | 3 << 1);
    keeps!("dbgwvr0_el1", 0xffff_ffff_ffff);
    keeps!("dbgwcr0_el1", 1 | 3 << 1 | 3 << 3 | 0xff << 5);
}

fn keys() {
    keeps!("apiakeylo_el1", u64::MAX, "s3_0_c2_c1_0");
    keeps!("apiakeyhi_el1", u64::MAX, "s3_0_c2_c1_1");
    keeps!("apibkeylo_el1", u64::MAX, "s3_0_c2_c1_2");
    keeps!("apibkeyhi_el1", u64::MAX, "s3_0_c2_c1_3");
    keeps!("apdakeylo_el1", u64::MAX, "s3_0_c2_c2_0");
    keeps!("apdakeyhi_el1", u64::MAX, "s3_0_c2_c2_1");
    keeps!("apdbkeylo_el1", u64::MAX, "s3_0_c2_c2_2");
    keeps!("apdbkeyhi_el1", u64::MAX, "s3_0_c2_c2_3");
    keeps!("apgakeylo_el1", u64::MAX, "s3_0_c2_c3_0");
    keeps!("apgakeyhi_el1", u64::MAX, "s3_0_c2_c3_1");
}

/// Which bits keep a one and which a zero, for those registers whose bits depend on the machine.
fn remarks() {
    macro_rules! remark {
        ($name:literal, $try:expr) => {{
            let before = read!($name);
            let try_bits: u64 = $try;
            set!($name, before | try_bits);
            let ones = read!($name);
            set!($name, before & !try_bits);
            let zeros = read!($name);
            set!($name, before);
            say!(
                concat!("# ", $name, " of {:016x}: ones {:016x} zeros {:016x}"),
                try_bits,
                ones & try_bits,
                zeros & try_bits
            );
        }};
    }
    // Without the bits that would change this program: the MMU, endianness at EL1, WXN, and the
    // checks of alignment and stack.
    remark!("sctlr_el1", !(1 | 1 << 1 | 1 << 3 | 1 << 19 | 1 << 25));
    remark!("tcr_el1", u64::MAX);
    remark!("cpacr_el1", u64::MAX);
    remark!("spsr_el1", u64::MAX);
    remark!("mdscr_el1", u64::MAX);
}

fn identity() {
    macro_rules! remark {
        ($($name:literal)*) => { $(say!("# {} {:016x}", $name, read!($name));)* };
    }
    remark!("midr_el1" "mpidr_el1" "revidr_el1" "ctr_el0" "dczid_el0" "clidr_el1" "sctlr_el1");
    remark!("id_aa64pfr0_el1" "id_aa64pfr1_el1" "id_aa64dfr0_el1" "id_aa64dfr1_el1");
    remark!("id_aa64isar0_el1" "id_aa64isar1_el1" "id_aa64isar2_el1");
    remark!("id_aa64mmfr0_el1" "id_aa64mmfr1_el1" "id_aa64mmfr2_el1");
    // The levels: 64-bit code at EL0 and EL1.
    say!("el0 and el1: {:x}", read!("id_aa64pfr0_el1") & 0x0f);
    say!("bytes of dc zva: {}", 4 << (read!("dczid_el0") & 15));
}
