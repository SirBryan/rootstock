//! Floating point switched off and on by CPACR_EL1, and switched on only when it is first used, as
//! kernels do.
//!
//! The instructions are written as numbers, as the compiler has no such registers here.
use core::arch::asm;

use crate::cpu::Frame;
use crate::cpu::{FLAGS, Told, enter, hook, seen, user};

const LINE: u64 = 0x4100_0000;
/// CPACR_EL1.FPEN.
const FPEN: u32 = 20;
/// The exception class of a floating-point instruction that is switched off.
const TRAPPED: u64 = 0x07;

pub(crate) fn run() {
    for fpen in 0..4 {
        set!("cpacr_el1", fpen << FPEN);
        say!("fpen {fpen}");
        tried!("fadd d0, d0, d0" => ".inst 0x1e602800", 0, 0);
        tried!("ldr q0, [x0]" => ".inst 0x3dc00000", LINE, 0);
        tried!("str d0, [x0]" => ".inst 0xfd000000", LINE, 0);
        tried!("dup v1.2d, x0" => ".inst 0x4e080c01", 0, 0);
        tried!("fmov x0, d1" => ".inst 0x9e660020", 0, 0);
        tried!("mrs x0, fpcr" => "mrs x0, s3_3_c4_c4_0", 0, 0);
        tried!("msr fpsr, x0" => "msr s3_3_c4_c4_1, x0", 0, 0);
        tried_el0!("fadd d0, d0, d0" => ".inst 0x1e602800", 0, 0);
        tried_el0!("ldr q0, [x0]" => ".inst 0x3dc00000", LINE, 0);
        tried_el0!("mrs x0, fpcr" => "mrs x0, s3_3_c4_c4_0", 0, 0);
        tried_el0!("msr fpsr, x0" => "msr s3_3_c4_c4_1, x0", 0, 0);
    }
    // An address that faults, with floating point off: the trap comes first.
    set!("cpacr_el1", 0);
    tried!("ldr q0, [x0] at 8" => ".inst 0x3dc00000", LINE + 8, 0);
    set!("cpacr_el1", 3 << FPEN);
    tried!("ldr q0, [x0] at 8" => ".inst 0x3dc00000", LINE + 8, 0);
    lazily();
    set!("cpacr_el1", 0);
}

/// Two programs at EL0 with their own values in v1. The registers change hands at the first use after
/// a switch, when the trap comes.
fn lazily() {
    // v1.d[0] += x1, and out by `svc`: scvtf d0, x1; fadd d1, d1, d0.
    let at = el0_code!(".inst 0x9e620020", ".inst 0x1e602821", "add x2, x2, #1");
    let mut programs = [user(at, 0, 1), user(at, 0, 100)];
    let mut held = [0u64; 2];
    let mut traps = 0;
    for round in 0..20 {
        let own = round % 2;
        set!("cpacr_el1", 0);
        programs[own].elr = at;
        loop {
            enter(&mut programs[own]);
            if programs[own].class() != TRAPPED {
                break;
            }
            traps += 1;
            set!("cpacr_el1", 3 << FPEN);
            // fmov d1, x0.
            // SAFETY: no compiled code uses the register.
            unsafe { asm!(".inst 0x9e670001", in("x0") held[own]) };
        }
        // fmov x0, d1.
        // SAFETY: as above.
        unsafe { asm!(".inst 0x9e660020", out("x0") held[own]) };
    }
    say!(
        "traps {traps}: {:x} {:x}, {} {}",
        held[0],
        held[1],
        programs[0].x[2],
        programs[1].x[2]
    );

    // The same at EL1: the handler switches floating point on, and the instruction runs again.
    fn on(frame: &mut Frame) {
        hook(None);
        say!(
            "the handler: {}",
            Told {
                frame: *frame,
                at: frame.elr
            }
        );
        set!("cpacr_el1", 3 << FPEN);
    }
    set!("cpacr_el1", 0);
    hook(Some(on));
    crate::cpu::forget();
    let x0: u64;
    // SAFETY: as above; the handler keeps all registers.
    unsafe {
        asm!("msr nzcv, {f}", ".inst 0x9e670001", ".inst 0x9e660020", f = in(reg) FLAGS,
            inout("x0") 0x1234_5678_u64 => x0)
    };
    say!("behind it: {x0:x}, {}", seen().is_none());
}
