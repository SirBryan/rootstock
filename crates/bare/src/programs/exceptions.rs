//! Exception entry and return: ESR, FAR, ELR and SPSR of each kind at both levels, the vector taken,
//! and PSTATE behind it. The MMU is off.
//!
//! **Choices.** The machine has no EL3 and no EL2, so `smc` is undefined, and so is a register that
//! does not exist. EL0 has no AArch32. A read of an ID register at EL0 has exception class 0x18, as
//! with FEAT_IDST; without it, it would be an undefined instruction.
use core::arch::asm;

use crate::cpu::{FLAGS, Frame, Told, enter, forget, hook, step_over, tell, user};

/// SCTLR_EL1's bits that the program changes.
const SA: u64 = 1 << 3;
const SA0: u64 = 1 << 4;
const UMA: u64 = 1 << 9;
const DZE: u64 = 1 << 14;
const UCT: u64 = 1 << 15;
const NTWI: u64 = 1 << 16;
const NTWE: u64 = 1 << 18;
const SPAN: u64 = 1 << 23;
const UCI: u64 = 1 << 26;

/// Some memory that nobody uses.
const LINE: u64 = 0x4100_0000;

pub(crate) fn run() {
    el1();
    bad_pc();
    el1_on_el0s_stack();
    el0();
    el0_registers();
    levels_and_masks();
    returns();
    nested();
}

fn el1() {
    tried!("nop");
    tried!("svc #0x1234");
    tried!("smc #0");
    tried!("brk #0xabc");
    tried!("hlt #1");
    tried!("udf #7");
    // Never given to any instruction.
    tried!(".inst 0x00010000");
    // ID registers are not written, and this one's encoding is reserved.
    tried!("msr s3_0_c0_c0_0, x0");
    tried!("mrs x0, s3_0_c0_c7_7");
    // Not even at EL1 without the levels above.
    tried!("mrs x0, vbar_el2");
    tried!("mrs x0, scr_el3");
}

/// Branches to an address that is no instruction's.
fn bad_pc() {
    for pc in [0x4020_0002, 0x4020_0001] {
        tried!("blr x0", pc);
    }
}

/// With SP_EL0 in use the vectors are others.
fn el1_on_el0s_stack() {
    let sctlr = read!("sctlr_el1");
    /// Runs an instruction with the stack pointer `sp`, which is SP_EL0.
    macro_rules! with_sp {
        ($what:literal, $code:literal, $sp:expr) => {{
            forget();
            let at: u64;
            // SAFETY: the stack pointer is EL1's own again behind the block, and the instruction
            // changes `x0` alone.
            unsafe {
                asm!(".arch_extension lse", ".arch_extension rcpc",
                    "msr sp_el0, {sp}", "adr {at}, 2f", "msr nzcv, {flags}", "msr spsel, #0",
                    "2:", $code, "msr spsel, #1",
                    sp = in(reg) $sp, at = out(reg) at, flags = in(reg) FLAGS, out("x0") _)
            };
            tell(concat!($what, ", ", $code), at, 0);
        }};
    }
    with_sp!("sp_el0", "svc #1", LINE);
    with_sp!("sp_el0", "brk #1", LINE);
    with_sp!("a misaligned sp_el0", "ldr x0, [sp]", LINE + 8);
    with_sp!("a misaligned sp_el0", "add x0, sp, #16", LINE + 8);
    // Newer instructions, which a machine may do by other means.
    with_sp!("a misaligned sp_el0", "ldadd x0, x0, [sp]", LINE + 8);
    with_sp!("a misaligned sp_el0", "ldapr x0, [sp]", LINE + 8);
    // The stack pointer in use has no name of its own.
    with_sp!("sp_el0", "mrs x0, sp_el0", LINE);
    with_sp!("sp_el0", "msr sp_el0, x0", LINE);
    set!("sctlr_el1", sctlr & !SA);
    with_sp!("a misaligned sp_el0 and no check", "ldr x0, [sp]", LINE + 8);
    set!("sctlr_el1", sctlr);
    let (own, before, other, after): (u64, u64, u64, u64);
    // SAFETY: SP_EL0 is nobody's, and EL1's own stack pointer is back in use behind the block.
    unsafe {
        asm!("msr sp_el0, {line}", "mov {own}, sp", "msr spsel, #0", "mov {before}, sp",
            "add sp, sp, #32", "mov {other}, sp", "msr spsel, #1", "mov {after}, sp",
            line = in(reg) LINE, own = out(reg) own, before = out(reg) before,
            other = out(reg) other, after = out(reg) after)
    };
    let kept = own == after;
    say!(
        "spsel 0: sp {before:x}, moved to {other:x}; spsel 1: as before {kept}, sp_el0 {:x}",
        read!("sp_el0")
    );
}

fn el0() {
    tried_el0!("nop");
    tried_el0!("svc #0xffff");
    tried_el0!("hvc #0");
    tried_el0!("smc #0");
    tried_el0!("brk #1");
    tried_el0!("hlt #1");
    tried_el0!("udf #0");
    tried_el0!("eret");
    tried_el0!("br x0", 0x4020_0002);
    tried_el0!("br x0", 0x4020_0001);
    let sctlr = read!("sctlr_el1");
    tried_el0!("ldr x1, [x0]", LINE);
    for sa0 in [SA0, 0] {
        set!("sctlr_el1", sctlr & !SA0 | sa0);
        let at = el0_code!("ldr x0, [sp]");
        let mut frame = user(at, 0, 0);
        frame.sp -= 24;
        enter(&mut frame);
        frame.x[0] = 0;
        crate::cpu::tell_el0("ldr x0, [sp] with sp misaligned", at, &frame);
        if sa0 != 0 {
            let at = el0_code!("ldadd x0, x0, [sp]");
            frame = user(at, 0, 0);
            frame.sp -= 24;
            enter(&mut frame);
            crate::cpu::tell_el0("ldadd x0, x0, [sp] with sp misaligned", at, &frame);
        }
    }
    set!("sctlr_el1", sctlr);
}

/// Registers and instructions that EL1 may allow EL0 or not.
fn el0_registers() {
    let sctlr = read!("sctlr_el1");
    tried_el0!("mrs x0, ttbr0_el1");
    tried_el0!("msr vbar_el1, x0");
    tried_el0!("tlbi vmalle1");
    tried_el0!("ic iallu");
    tried_el0!("dc ivac, x0", LINE);
    tried_el0!("msr daifset, #2");
    tried_el0!("msr s0_0_c4_c1_4, xzr");
    tried_el0!("msr spsel, #0");
    // What the system lets programs read of these is up to it: EL1 gets the exception.
    tried_el0!("mrs x0, midr_el1");
    tried_el0!("mrs x0, id_aa64isar0_el1");
    for allowed in [0, UMA | DZE | UCT | NTWI | NTWE | UCI] {
        let all = UMA | DZE | UCT | NTWI | NTWE | UCI;
        set!("sctlr_el1", sctlr & !all | allowed);
        say!("sctlr_el1 with {allowed:x} of {all:x}");
        tried_el0!("msr daifclr, #0");
        tried_el0!("mrs x0, daif");
        tried_el0!("msr daif, x0", 0x3c0);
        tried_el0!("dc cvau, x0", LINE);
        tried_el0!("dc civac, x0", LINE);
        tried_el0!("ic ivau, x0", LINE);
        tried_el0!("dc zva, x0", LINE);
        // The value is the machine's own, so only whether there is one is told.
        for what in ["ctr_el0", "dczid_el0"] {
            let at = match what {
                "ctr_el0" => el0_code!("mrs x3, ctr_el0"),
                _ => el0_code!("mrs x3, dczid_el0"),
            };
            let mut frame = user(at, 0, 0);
            enter(&mut frame);
            crate::cpu::tell_el0(what, at, &frame);
        }
        if allowed == 0 {
            tried_el0!("wfi");
            // The return to EL0 may count as an event for the first of them.
            let at = el0_code!("wfe", "wfe");
            let mut frame = user(at, 0, 0);
            enter(&mut frame);
            say!("el0 wfe: esr {:08x}", frame.esr);
        }
    }
    set!("sctlr_el1", sctlr);
    let cntkctl = read!("cntkctl_el1");
    for allowed in [0, 3 | 3 << 8] {
        set!("cntkctl_el1", allowed);
        say!("cntkctl_el1 {allowed:x}");
        for (what, at) in [
            ("cntvct_el0", el0_code!("mrs x3, cntvct_el0")),
            ("cntpct_el0", el0_code!("mrs x3, cntpct_el0")),
            ("cntv_ctl_el0", el0_code!("mrs x3, cntv_ctl_el0")),
            ("cntv_cval_el0", el0_code!("mrs x3, cntv_cval_el0")),
        ] {
            let mut frame = user(at, 0, 0);
            enter(&mut frame);
            crate::cpu::tell_el0(what, at, &frame);
        }
    }
    set!("cntkctl_el1", cntkctl);
}

/// PSTATE before an exception and behind it: the masks, PAN as SCTLR_EL1.SPAN says, and DIT.
fn levels_and_masks() {
    let sctlr = read!("sctlr_el1");
    let at = el0_code!("svc #2");
    for span in [SPAN, 0] {
        set!("sctlr_el1", sctlr & !SPAN | span);
        say!("span {}", u8::from(span != 0));
        for spsr in [0, 0xf000_0000, 0x3c0, 0x80, 0x100 | 0x40, 1 << 24] {
            let mut frame = user(at, 0, 0);
            frame.spsr = spsr;
            enter(&mut frame);
            say!("el0 with {spsr:08x}: {}", Told { frame, at });
        }
        for pan in [0, 1u64] {
            forget();
            let at: u64;
            // SAFETY: the MMU is off, so PAN changes no access.
            unsafe {
                asm!("msr s3_0_c4_c2_3, {pan}", "adr {at}, 2f", "msr nzcv, {flags}", "2:", "svc #3",
                    pan = in(reg) pan << 22, at = out(reg) at, flags = in(reg) FLAGS)
            };
            tell("svc at el1", at, 0);
            say!("pan was {pan}, and is {}", read!("s3_0_c4_c2_3") >> 22);
        }
    }
    set!("sctlr_el1", sctlr);
    set!("s3_0_c4_c2_3", 0);
}

/// What `eret` makes of SPSR_EL1.
fn returns() {
    for (what, spsr) in [
        ("el1 on its own stack", 0x3c5u64),
        ("el1 with sp_el0", 0x3c4),
        ("el1 with flags, pan and dit", 0xf140_03c5),
        ("el2", 0x3c9),
        ("el3", 0x3cd),
        ("an el that is none", 0x3c1),
        ("aarch32", 0x1d0),
        ("illegal state from the start", 0x0010_03c5),
        ("reserved bits", 0x000d_03c5),
    ] {
        forget();
        let (at, state, sp): (u64, u64, u64);
        // SAFETY: goes on two instructions further with EL1's own stack pointer, whatever the return
        // did.
        unsafe {
            asm!("adr {at}, 2f", "msr elr_el1, {at}", "msr spsr_el1, {spsr}", "adr x30, 3f", "isb", "eret",
                "2:", "nop",
                "3:", "mrs {state}, nzcv", "mrs {t}, daif", "orr {state}, {state}, {t}",
                "mrs {t}, s3_0_c4_c2_3", "orr {state}, {state}, {t}",
                "mrs {t}, s3_3_c4_c2_5", "orr {state}, {state}, {t}", "mrs {sp}, spsel", "msr spsel, #1",
                at = out(reg) at, spsr = in(reg) spsr, state = out(reg) state, sp = out(reg) sp,
                t = out(reg) _, out("x30") _)
        };
        tell(what, at, 0);
        say!("return to {what}, {spsr:08x}: {state:08x} and spsel {sp}");
        set!("s3_0_c4_c2_3", 0);
        set!("s3_3_c4_c2_5", 0);
    }
}

/// An exception inside a handler, which saves what the second one overwrites.
fn nested() {
    fn inside(frame: &mut Frame) {
        hook(None);
        say!("outer: esr {:08x} spsr {:08x}", frame.esr, frame.spsr);
        tried!("brk #2");
        say!("after: esr {:08x}", read!("esr_el1"));
        step_over(frame);
    }
    hook(Some(inside));
    // SAFETY: the handler keeps all registers.
    unsafe { asm!("svc #9") };
    say!("back");
}
